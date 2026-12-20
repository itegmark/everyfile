//! The background service, `everyfile --dbus-service`, end to end: the real binary on a
//! private bus, with a scratch home and runtime folder (TRD CLI-6, TEST-8). No window is
//! opened and the process has no display to open one on: the test plays the running
//! Everyfile on the single-instance socket and reads what arrives there.

#[path = "../../everyfile-system/tests/common/mod.rs"]
mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use everyfile_desktop::Dirs;
use everyfile_system::filemanager1::{
    BUS_NAME, Connection, OBJECT_PATH, ask_to_quit, bus_at, claimants_on, owner_on,
};

const BINARY: &str = env!("CARGO_BIN_EXE_everyfile");
const WAIT: Duration = Duration::from_secs(20);

/// A scratch session: a private bus and the folders a session has.
struct Session {
    bus: common::PrivateBus,
    root: tempfile::TempDir,
}

impl Session {
    fn new() -> Option<Session> {
        let bus = common::private_bus()?;
        let root = tempfile::tempdir().unwrap();
        for d in [
            "home", "config", "data", "etc-xdg", "share", "state", "cache",
        ] {
            std::fs::create_dir_all(root.path().join(d)).unwrap();
        }
        let run = root.path().join("run");
        std::fs::create_dir(&run).unwrap();
        std::fs::set_permissions(&run, std::fs::Permissions::from_mode(0o700)).unwrap();
        Some(Session { bus, root })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn dirs(&self) -> Dirs {
        Dirs {
            home: self.path("home"),
            config_home: self.path("config"),
            config_dirs: vec![self.path("etc-xdg")],
            data_home: self.path("data"),
            data_dirs: vec![self.path("share")],
            desktops: Vec::new(),
            locale: None,
            path: vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            session_bus: Some(self.bus.address.clone()),
        }
    }

    /// What the Settings button writes: Everyfile is the default file manager here.
    fn make_default(&self) {
        let apps = self.path("data/applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("io.github.itegmark.Everyfile.desktop"),
            "[Desktop Entry]\nType=Application\nName=Everyfile\nExec=everyfile %U\nMimeType=inode/directory;\n",
        )
        .unwrap();
        let warning =
            everyfile_desktop::make_default_file_manager(&self.dirs(), Path::new(BINARY)).unwrap();
        assert_eq!(warning, None);
        assert!(everyfile_desktop::is_default_file_manager(&self.dirs()));
    }

    /// `everyfile ARGS` in this session: nothing of the real one is in its environment,
    /// and no display.
    fn everyfile(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new(BINARY);
        cmd.args(args)
            .env_clear()
            .env("HOME", self.path("home"))
            .env("XDG_CONFIG_HOME", self.path("config"))
            .env("XDG_CONFIG_DIRS", self.path("etc-xdg"))
            .env("XDG_DATA_HOME", self.path("data"))
            .env("XDG_DATA_DIRS", self.path("share"))
            .env("XDG_STATE_HOME", self.path("state"))
            .env("XDG_CACHE_HOME", self.path("cache"))
            .env("XDG_RUNTIME_DIR", self.path("run"))
            .env("DBUS_SESSION_BUS_ADDRESS", &self.bus.address)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        cmd
    }

    fn service(&self) -> Service {
        Service(self.everyfile(&["--dbus-service"]).spawn().unwrap())
    }

    fn connect(&self) -> Connection {
        bus_at(&self.bus.address).unwrap()
    }
}

/// A started background service; killed if a failed check leaves it running.
struct Service(Child);

impl Service {
    fn pid(&self) -> u32 {
        self.0.id()
    }

    /// Waits for it to end by itself and gives its exit code and what it wrote.
    fn ended(mut self) -> (Option<i32>, String) {
        let until = Instant::now() + WAIT;
        let status = loop {
            match self.0.try_wait().unwrap() {
                Some(s) => break s,
                None if Instant::now() > until => panic!("the service did not end"),
                None => std::thread::sleep(Duration::from_millis(20)),
            }
        };
        let mut said = String::new();
        if let Some(mut e) = self.0.stderr.take() {
            let _ = e.read_to_string(&mut said);
        }
        (status.code(), said)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + WAIT;
    while Instant::now() < until {
        if f() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    false
}

/// The desktop's own helper: it asks for the name with zbus's default flags, as COSMIC's
/// `cosmic-files-applet` does (7: allow replacement, replace, do not queue). Gives the
/// bus's reply code: 1 is "primary owner", 3 is "exists".
fn desktops_helper(conn: &Connection) -> u32 {
    conn.call_method(
        Some("org.freedesktop.DBus"),
        "/org/freedesktop/DBus",
        Some("org.freedesktop.DBus"),
        "RequestName",
        &(BUS_NAME, 7u32),
    )
    .unwrap()
    .body()
    .deserialize()
    .unwrap()
}

fn call(conn: &Connection, method: &str, uris: &[&str], startup_id: &str) {
    conn.call_method(
        Some(BUS_NAME),
        OBJECT_PATH,
        Some("org.freedesktop.FileManager1"),
        method,
        &(uris, startup_id),
    )
    .unwrap();
}

/// The running Everyfile, played by the test: it listens on the single-instance socket,
/// reports each request's lines, and answers "ok" or hangs up without a word, as told.
struct Instance {
    requests: mpsc::Receiver<Vec<String>>,
    answer: mpsc::Sender<bool>,
}

impl Instance {
    fn listen(session: &Session) -> Instance {
        let listener = UnixListener::bind(session.path("run/everyfile.sock")).unwrap();
        let (tx, requests) = mpsc::channel();
        let (answer, told) = mpsc::channel::<bool>();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let lines: Vec<String> = BufReader::new(&stream)
                    .lines()
                    .map_while(Result::ok)
                    .collect();
                if tx.send(lines).is_err() {
                    break;
                }
                match told.recv() {
                    Ok(true) => {
                        let _ = (&stream).write_all(b"ok\n");
                    }
                    Ok(false) => {}
                    Err(_) => break,
                }
            }
        });
        Instance { requests, answer }
    }

    /// The next request, decoded: (kind, text) for each line.
    fn next(&self) -> Vec<(String, String)> {
        let lines = self.requests.recv_timeout(WAIT).expect("a request");
        lines
            .iter()
            .map(|line| {
                let (kind, hex) = line.split_once(' ').expect("kind, space, hex");
                let bytes: Vec<u8> = (0..hex.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
                    .collect();
                (kind.to_string(), String::from_utf8(bytes).unwrap())
            })
            .collect()
    }

    fn accept(&self) {
        self.answer.send(true).unwrap();
    }

    fn hang_up(&self) {
        self.answer.send(false).unwrap();
    }
}

fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
    v.iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect()
}

#[test]
fn takes_the_name_and_hands_requests_to_the_running_everyfile() {
    let Some(session) = Session::new() else {
        return;
    };
    session.make_default();
    // The desktop's helper has had the name since login.
    let desktop = session.connect();
    assert_eq!(desktops_helper(&desktop), 1);
    let instance = Instance::listen(&session);

    let service = session.service();
    assert!(eventually(|| {
        owner_on(&desktop).is_some_and(|o| o.pid == service.pid())
    }));
    assert_eq!(owner_on(&desktop).unwrap().program, "everyfile");
    // The helper is restarted by its session: it does not get the name back.
    assert_eq!(desktops_helper(&desktop), 3);

    // "Show in folder" from another app, as Electron sends it, with and without escapes.
    call(
        &desktop,
        "ShowItems",
        &["file:///srv/demo/a%20b.txt", "file:///srv/demo/c d.txt"],
        "token-7",
    );
    assert_eq!(
        instance.next(),
        pairs(&[
            ("w", ""),
            ("t", "token-7"),
            ("s", "/srv/demo/a b.txt"),
            ("s", "/srv/demo/c d.txt")
        ])
    );
    instance.accept();

    call(&desktop, "ShowFolders", &["file:///srv/demo"], "");
    assert_eq!(instance.next(), pairs(&[("w", ""), ("f", "/srv/demo")]));
    instance.accept();

    call(&desktop, "ShowItemProperties", &["file:///srv/demo/x"], "");
    assert_eq!(
        instance.next(),
        pairs(&[("w", ""), ("s", "/srv/demo/x"), ("p", "")])
    );
    instance.accept();

    // A second one (the login entry and the app both started one) steps aside.
    let (code, _) = session.service().ended();
    assert_eq!(code, Some(0));
    assert_eq!(owner_on(&desktop).unwrap().pid, service.pid());
    assert!(eventually(|| claimants_on(&desktop).len() == 1));

    // Settings, "Stop being the default": it is asked to end and frees the name.
    assert_eq!(ask_to_quit(&desktop, "everyfile"), 1);
    let (code, said) = service.ended();
    assert_eq!(code, Some(0), "{said}");
    assert!(eventually(|| owner_on(&desktop).is_none()));
}

#[test]
fn starts_everyfile_when_none_takes_the_request() {
    let Some(session) = Session::new() else {
        return;
    };
    session.make_default();
    let caller = session.connect();
    let instance = Instance::listen(&session);
    let service = session.service();
    assert!(eventually(|| {
        owner_on(&caller).is_some_and(|o| o.pid == service.pid())
    }));

    call(
        &caller,
        "ShowItems",
        &["file:///srv/demo/report 1.pdf"],
        "token-9",
    );
    // The service tries the running instance first; it is quitting and hangs up.
    let expected = pairs(&[("w", ""), ("t", "token-9"), ("s", "/srv/demo/report 1.pdf")]);
    assert_eq!(instance.next(), expected);
    instance.hang_up();
    // So it starts `everyfile --select …` with the caller's token. That new process has
    // the same request and offers it to the instance in its turn: what arrives now was
    // rebuilt from its command line and its environment.
    assert_eq!(instance.next(), expected);
    instance.accept();

    assert_eq!(ask_to_quit(&caller, "everyfile"), 1);
    assert_eq!(service.ended().0, Some(0));
}

#[test]
fn a_start_without_a_display_does_not_stay_behind() {
    let Some(session) = Session::new() else {
        return;
    };
    // What the service starts when no instance takes a request, in a session that has no
    // display: the toolkit would open a window nobody can see or close. The process says
    // so and ends, and leaves no instance socket for later starts to wait on.
    let (code, said) = Service(
        session
            .everyfile(&["--select", "/srv/demo/x"])
            .spawn()
            .unwrap(),
    )
    .ended();
    assert_eq!(code, Some(1), "{said}");
    assert!(said.contains("no display"), "{said}");
    assert!(!session.path("run/everyfile.sock").exists());
}

#[test]
fn does_not_serve_unless_everyfile_is_the_default_file_manager() {
    let Some(session) = Session::new() else {
        return;
    };
    // No default was set in this session. Started all the same (a login entry left
    // behind, or by hand), the service says why it leaves and never asks for the name.
    let probe = session.connect();
    let (code, said) = session.service().ended();
    assert_eq!(code, Some(0));
    assert!(said.contains("not the default file manager"), "{said}");
    assert!(owner_on(&probe).is_none());
}

#[test]
fn ends_with_the_session() {
    let Some(session) = Session::new() else {
        return;
    };
    session.make_default();
    let probe = session.connect();
    let service = session.service();
    assert!(eventually(|| {
        owner_on(&probe).is_some_and(|o| o.pid == service.pid())
    }));
    drop(probe);
    // Logging out ends the session's bus.
    let Session { bus, root: _root } = session;
    drop(bus);
    assert_eq!(service.ended().0, Some(0));
}
