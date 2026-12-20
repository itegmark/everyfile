//! "Show in folder" from other programs: `org.freedesktop.FileManager1` (TRD CLI-6).
//!
//! The bus name is held by a background service, `everyfile --dbus-service`: a process
//! with no window and no toolkit. It is started at login by the entry Settings installs,
//! by the bus on demand, and by the app when it finds none running. It takes the name also
//! from a desktop's own file manager that allows replacement (COSMIC's helper does), and
//! hands each request to the running Everyfile over the single-instance socket, or starts
//! Everyfile for it. The app's windows never hold the name themselves, so every request
//! arrives the way a second start from the command line does.
//!
//! All of this happens only while Everyfile is the default file manager (Settings, CLI-4).

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use everyfile_desktop::filemanager::DBUS_SERVICE_FLAG;
use everyfile_desktop::{Dirs, OverrideWarning, Plan};
use everyfile_system::filemanager1::{self, Connection, FmRequest, HoldEnd};
use everyfile_system::scope;

use crate::explorer::Launch;

/// Everyfile's application ID, for the names of the scopes its processes get.
const APP: &str = "io.github.itegmark.Everyfile";

/// How long to wait for the background service to take or leave its place on the bus, so
/// that what Settings shows next is true.
const SETTLE: Duration = Duration::from_secs(3);

/// The executable to start: this one. After a package upgrade replaced the file, the
/// kernel reports the old path with " (deleted)"; the new file is at the path without it.
fn binary() -> PathBuf {
    match std::env::current_exe() {
        Ok(p) => match p.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
            Some(s) => PathBuf::from(s),
            None => p,
        },
        Err(_) => PathBuf::from("everyfile"),
    }
}

/// What a request asks a window for.
fn launch_of(req: &FmRequest) -> Launch {
    match req {
        FmRequest::ShowFolders { paths, .. } => Launch {
            folders: paths.clone(),
            ..Default::default()
        },
        // Items open their folder with them selected.
        FmRequest::ShowItems { paths, .. } => Launch {
            select: paths.clone(),
            ..Default::default()
        },
        FmRequest::ShowItemProperties { paths, .. } => Launch {
            select: paths.clone(),
            properties: true,
            ..Default::default()
        },
    }
}

/// The command line that asks a new Everyfile for `launch` (TRD CLI-2). The flags say what
/// each path is, so nothing is guessed from what exists on disk at that moment.
fn launch_args(launch: &Launch) -> Vec<OsString> {
    let mut args = Vec::new();
    for f in &launch.folders {
        args.push("--folder".into());
        args.push(f.clone().into_os_string());
    }
    let flag = if launch.properties {
        "--properties"
    } else {
        "--select"
    };
    for s in &launch.select {
        args.push(flag.into());
        args.push(s.clone().into_os_string());
    }
    if let Some(q) = &launch.query {
        args.push("--search".into());
        args.push(q.into());
    }
    args
}

/// Gives a process this one started a systemd scope of its own, so neither ends with the
/// other's unit. Where systemd is not on the bus this fails, which is fine.
fn own_scope(conn: &Connection, pid: u32, app_id: &str, description: &str) {
    let unit = scope::app_scope_name(app_id, pid);
    if let Err(e) = scope::move_to_scope(conn, pid, &unit, description) {
        log::info!("no scope of its own for process {pid}: {e}");
    }
}

/// Opens one request in Everyfile: in the running instance, else in a new one.
fn deliver(req: &FmRequest, conn: &Connection) {
    let launch = launch_of(req);
    let token = Some(req.startup_id()).filter(|t| !t.is_empty());
    if crate::instance::forward(&launch, token) {
        return;
    }
    let plan = Plan {
        program: binary(),
        args: launch_args(&launch),
        cwd: None,
    };
    // The window's log lines go where the service's go (the journal, when the session
    // started it).
    match everyfile_desktop::spawn_service(&plan, token, true) {
        Ok(pid) => own_scope(conn, pid, APP, "Everyfile"),
        Err(e) => log::warn!("cannot start Everyfile for a \"Show in folder\" request: {e}"),
    }
}

/// A line on standard error; a closed standard error is not a reason to stop.
fn say(message: &str) {
    let _ = writeln!(io::stderr(), "everyfile: {message}");
}

/// `everyfile --dbus-service`: the background service. Returns the process's exit code
/// when the session's bus goes away, when the app asks it to end (Settings, "Stop being
/// the default"), or at once when it is not wanted.
pub fn hold() -> i32 {
    if !everyfile_desktop::is_default_file_manager(&Dirs::from_env()) {
        say(
            "not the default file manager, so not answering \"Show in folder\" \
             (Settings has the button)",
        );
        return 0;
    }
    let conn = match filemanager1::session_bus() {
        Ok(c) => c,
        Err(e) => {
            say(&format!("cannot reach the session bus: {e}"));
            return 1;
        }
    };
    // Requests are opened on a thread of their own: the running Everyfile may take a
    // moment to answer, and the bus's thread must not wait for it.
    let (tx, rx) = std::sync::mpsc::channel::<FmRequest>();
    let worker = conn.clone();
    let started = std::thread::Builder::new()
        .name("everyfile-show".into())
        .spawn(move || {
            for req in rx {
                deliver(&req, &worker);
            }
        });
    if let Err(e) = started {
        say(&format!("cannot start a thread: {e}"));
        return 1;
    }
    let end = filemanager1::hold(conn, &filemanager1::own_program(), move |r| {
        let _ = tx.send(r);
    });
    match end {
        Ok(HoldEnd::Quit) => {
            // Let the reply to the one who asked leave first.
            std::thread::sleep(Duration::from_millis(50));
            0
        }
        Ok(HoldEnd::BusGone | HoldEnd::AnotherServes) => 0,
        Err(e) => {
            say(&format!("cannot serve org.freedesktop.FileManager1: {e}"));
            1
        }
    }
}

/// Whether a background service of this program holds the name or waits for it.
fn serves(conn: &Connection) -> bool {
    let me = filemanager1::own_program();
    filemanager1::claimants_on(conn)
        .iter()
        .any(|o| o.program == me)
}

/// Waits until `serves` is `wanted`, for at most [`SETTLE`].
fn settle(conn: &Connection, wanted: bool) {
    let until = Instant::now() + SETTLE;
    while serves(conn) != wanted && Instant::now() < until {
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// Starts the background service unless one runs, and waits until it is on the bus.
fn start_service(conn: &Connection) {
    if serves(conn) {
        return;
    }
    let plan = Plan {
        program: binary(),
        args: vec![DBUS_SERVICE_FLAG.into()],
        cwd: None,
    };
    // The service outlives this app's windows, so it gets none of this process's streams.
    match everyfile_desktop::spawn_service(&plan, None, false) {
        Ok(pid) => {
            own_scope(
                conn,
                pid,
                &format!("{APP}.FileManager1"),
                "Everyfile (Show in folder)",
            );
            settle(conn, true);
        }
        Err(e) => log::warn!("cannot start the \"Show in folder\" service: {e}"),
    }
}

/// At the app's start: while Everyfile is the default file manager, its background
/// service runs and has its login entry. A default set by a version that had neither is
/// completed here. Returns at once; the work is on a thread (ROB-1).
pub fn keep_serving() {
    let started = std::thread::Builder::new()
        .name("everyfile-fm1".into())
        .spawn(|| {
            let dirs = Dirs::from_env();
            if !everyfile_desktop::is_default_file_manager(&dirs) {
                return;
            }
            match everyfile_desktop::ensure_login_entry(&dirs, &binary()) {
                Ok(true) => log::info!("added the login entry of the \"Show in folder\" service"),
                Ok(false) => {}
                Err(e) => log::warn!(
                    "cannot write the login entry of the \"Show in folder\" service: {e}"
                ),
            }
            match filemanager1::session_bus() {
                Ok(conn) => start_service(&conn),
                Err(e) => log::info!("no session bus, so no \"Show in folder\" service: {e}"),
            }
        });
    if let Err(e) = started {
        log::warn!("cannot start a thread for the \"Show in folder\" service: {e}");
    }
}

/// The Settings button (CLI-4): makes Everyfile the default file manager and starts
/// answering "Show in folder", or undoes both. It writes files and talks to the bus, so it
/// is called on a thread, never on the UI thread.
pub fn set_default(on: bool) -> io::Result<Option<OverrideWarning>> {
    let dirs = Dirs::from_env();
    let warning = if on {
        everyfile_desktop::make_default_file_manager(&dirs, &binary())?
    } else {
        everyfile_desktop::undo_default_file_manager(&dirs)?;
        None
    };
    match filemanager1::session_bus() {
        Ok(conn) => {
            // The bus reads its service files when it starts; one has just changed.
            if let Err(e) = filemanager1::reload_service_files(&conn) {
                log::info!("the session bus did not reload its service files: {e}");
            }
            if !on {
                filemanager1::ask_to_quit(&conn, &filemanager1::own_program());
                settle(&conn, false);
            } else if everyfile_desktop::is_default_file_manager(&dirs) {
                start_service(&conn);
            }
        }
        Err(e) => log::info!("no session bus, so no \"Show in folder\" service: {e}"),
    }
    Ok(warning)
}

/// Who answers "Show in folder" in this session, for the Settings page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answers {
    Everyfile,
    /// Another program, by the file name of its executable.
    Other(String),
    Nobody,
    /// The session bus was not asked or did not answer.
    Unknown,
}

/// Asks the session bus who holds the name. A bus round trip: not for the UI thread.
pub fn who_answers() -> Answers {
    // Off-screen renders show the demo home and must not depend on the real session; the
    // render names the answer to show (TEST-6).
    #[cfg(feature = "screenshot")]
    if crate::shot::active() {
        return match std::env::var("EVERYFILE_SCREENSHOT_ANSWERS").as_deref() {
            Ok("everyfile") => Answers::Everyfile,
            Ok("other") => Answers::Other("cosmic-files-applet".into()),
            Ok("nobody") => Answers::Nobody,
            _ => Answers::Unknown,
        };
    }
    let Ok(conn) = filemanager1::session_bus() else {
        return Answers::Unknown;
    };
    match filemanager1::owner_on(&conn) {
        Some(o) if o.program == filemanager1::own_program() => Answers::Everyfile,
        Some(o) if o.program.is_empty() => Answers::Other("another program".into()),
        Some(o) => Answers::Other(o.program),
        None => Answers::Nobody,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: Vec<OsString>) -> Vec<String> {
        args.into_iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn requests_become_command_lines() {
        let paths = vec![PathBuf::from("/srv/a b"), PathBuf::from("/srv/-x")];
        let folders = FmRequest::ShowFolders {
            paths: paths.clone(),
            startup_id: "t".into(),
        };
        assert_eq!(
            strings(launch_args(&launch_of(&folders))),
            ["--folder", "/srv/a b", "--folder", "/srv/-x"]
        );
        let items = FmRequest::ShowItems {
            paths: paths.clone(),
            startup_id: String::new(),
        };
        assert_eq!(
            strings(launch_args(&launch_of(&items))),
            ["--select", "/srv/a b", "--select", "/srv/-x"]
        );
        let properties = FmRequest::ShowItemProperties {
            paths,
            startup_id: String::new(),
        };
        let launch = launch_of(&properties);
        assert!(launch.properties);
        assert_eq!(
            strings(launch_args(&launch)),
            ["--properties", "/srv/a b", "--properties", "/srv/-x"]
        );
    }
}
