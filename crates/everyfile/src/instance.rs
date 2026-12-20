//! One running instance (TRD WIN-6): a second `everyfile` hands its request to the running
//! one, which opens a window for it, and exits. They talk over a Unix socket in the
//! user's private runtime folder; without one, every start is its own instance.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use gpui_kit::*;

use crate::explorer::Launch;

fn socket_path() -> Option<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
    dir.is_dir().then(|| dir.join("everyfile.sock"))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

/// The request as lines: `f`, `s`, `q` or `t` (the activation token, CLI-3), a space, and
/// the bytes in hex; `p` (with nothing after the space) asks for the Properties of the
/// `s` items. A kind the running instance does not know is skipped, so a newer second
/// start can talk to an older running one.
fn encode(l: &Launch, token: Option<&str>) -> String {
    // `w` marks a real request; a bare connection (a probe) opens nothing.
    let mut out = String::from("w \n");
    if let Some(t) = token {
        out += &format!("t {}\n", hex(t.as_bytes()));
    }
    for f in &l.folders {
        out += &format!("f {}\n", hex(f.as_os_str().as_bytes()));
    }
    for s in &l.select {
        out += &format!("s {}\n", hex(s.as_os_str().as_bytes()));
    }
    if let Some(q) = &l.query {
        out += &format!("q {}\n", hex(q.as_bytes()));
    }
    if l.properties {
        out += "p \n";
    }
    out
}

fn decode(lines: impl Iterator<Item = String>) -> Option<(Launch, Option<String>)> {
    let mut l = Launch::default();
    let mut token = None;
    let mut real = false;
    for line in lines {
        let Some((kind, data)) = line.split_once(' ') else {
            continue;
        };
        let Some(bytes) = unhex(data.trim()) else {
            continue;
        };
        let path = || PathBuf::from(std::ffi::OsString::from_vec(bytes.clone()));
        match kind {
            "f" => l.folders.push(path()),
            "s" => l.select.push(path()),
            "q" => l.query = Some(String::from_utf8_lossy(&bytes).into_owned()),
            "t" => token = String::from_utf8(bytes).ok().filter(|t| t.len() <= 1024),
            "p" => l.properties = true,
            "w" => real = true,
            _ => {}
        }
    }
    real.then_some((l, token))
}

/// The token this process was started with, which the running instance should use.
fn own_token() -> Option<String> {
    ["XDG_ACTIVATION_TOKEN", "DESKTOP_STARTUP_ID"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|t| !t.is_empty()))
}

/// Hands a request to the running instance, with the activation token to raise its window
/// with. False when no instance took it.
pub fn forward(launch: &Launch, token: Option<&str>) -> bool {
    let Some(path) = socket_path() else {
        return false;
    };
    if let Ok(mut s) = UnixStream::connect(&path)
        && s.write_all(encode(launch, token).as_bytes()).is_ok()
        && s.shutdown(std::net::Shutdown::Write).is_ok()
    {
        // Wait for the reply, so the request is not lost if the instance is quitting.
        let mut reply = String::new();
        return BufReader::new(&s).read_line(&mut reply).is_ok() && reply.trim() == "ok";
    }
    false
}

/// A second start: hands this process's request and token to the running instance. False
/// when there is none, and this process is to become the instance.
pub fn forward_own(launch: &Launch) -> bool {
    forward(launch, own_token().as_deref())
}

/// Becomes the instance: listens for later starts. `None` when there is no runtime folder
/// or the socket cannot be made; this process then runs as a separate instance.
pub fn listen() -> Option<UnixListener> {
    let path = socket_path()?;
    // No instance answered: a socket left by one that crashed is replaced.
    let _ = std::fs::remove_file(&path);
    match UnixListener::bind(&path) {
        Ok(l) => Some(l),
        Err(e) => {
            log::warn!(
                "cannot listen on {}: {e}; running as a separate instance",
                path.display()
            );
            None
        }
    }
}

/// Opens a window for each request that arrives (on the UI thread).
pub fn serve(listener: UnixListener, cx: &mut App) {
    let (tx, rx) = smol::channel::unbounded::<(Launch, Option<String>)>();
    std::thread::Builder::new()
        .name("everyfile-instance".into())
        .spawn(move || {
            for stream in listener.incoming().flatten() {
                let lines: Vec<String> = BufReader::new(&stream)
                    .lines()
                    .map_while(Result::ok)
                    .collect();
                let Some(request) = decode(lines.into_iter()) else {
                    continue;
                };
                if tx.send_blocking(request).is_err() {
                    break;
                }
                let _ = (&stream).write_all(b"ok\n");
            }
        })
        .ok();
    cx.spawn(async move |cx| {
        while let Ok((launch, token)) = rx.recv().await {
            cx.update(|cx| open_with_token(launch, token, cx));
        }
    })
    .detach();
    cx.on_app_quit(|_| {
        if let Some(p) = socket_path() {
            let _ = std::fs::remove_file(p);
        }
        async {}
    })
    .detach();
}

/// Opens a window for a request from another process, raising it with that process's
/// activation token so the compositor gives it focus (CLI-3, CLI-6).
pub fn open_with_token(launch: Launch, token: Option<String>, cx: &mut App) {
    if let Some(t) = token {
        gpui_platform_linux::hand_activation_token(t);
    }
    crate::window::open(launch, cx);
    cx.activate(true);
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;
    use std::path::PathBuf;

    use super::{Launch, decode, encode};

    #[test]
    fn requests_round_trip() {
        let l = Launch {
            folders: vec![
                PathBuf::from("/a b/ç"),
                PathBuf::from(std::ffi::OsString::from_vec(vec![b'/', 0xff])),
            ],
            select: vec![PathBuf::from("/x\ny")],
            query: Some("ext:rs 日本".into()),
            properties: true,
        };
        let text = encode(&l, Some("tok-1"));
        let (back, token) = decode(text.lines().map(str::to_string)).expect("a request");
        assert!(back.properties);
        // Without it, no `p` line: what an instance of an earlier version sends and reads.
        let plain = Launch {
            properties: false,
            ..l.clone()
        };
        assert!(
            !encode(&plain, None)
                .lines()
                .any(|line| line.starts_with('p'))
        );
        let (plain_back, _) = decode(encode(&plain, None).lines().map(str::to_string)).unwrap();
        assert!(!plain_back.properties);
        assert!(
            decode(std::iter::empty()).is_none(),
            "a probe is not a request"
        );
        assert_eq!(token.as_deref(), Some("tok-1"));
        assert_eq!(back.folders, l.folders);
        assert_eq!(back.select, l.select);
        assert_eq!(back.query, l.query);
    }
}
