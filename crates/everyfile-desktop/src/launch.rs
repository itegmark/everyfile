//! Starting applications from their desktop entries (TRD OPN-7) so that they outlive
//! Everyfile and never block it (TRD OPN-3), with the activation token passed on
//! (TRD OPN-6).
//!
//! Everything here blocks for a moment (a fork, or a D-Bus round trip of up to
//! [`DBUS_TIMEOUT`] for `DBusActivatable` entries), so call it from a thread the app owns
//! (TRD 7.5), never from the UI thread.

use std::collections::HashMap;
use std::ffi::OsString;
use std::io;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::dirs::Dirs;
use crate::entry::{AppInfo, dbus_object_path};
use crate::exec::{ExecContext, expand, file_uri, split_exec};
use crate::terminal::{Plan, describe, terminal_command, terminal_run_command};

/// How long a D-Bus activation may take before falling back to `Exec`.
pub const DBUS_TIMEOUT: Duration = Duration::from_secs(20);

/// What the caller adds to a launch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchOptions {
    /// An `XDG_ACTIVATION_TOKEN` (Wayland) or startup ID, passed to the child as both
    /// `XDG_ACTIVATION_TOKEN` and `DESKTOP_STARTUP_ID`, or as `activation-token` and
    /// `desktop-startup-id` platform data over D-Bus. Without one, those variables are
    /// removed from the child's environment so a stale token of Everyfile's is not reused.
    pub activation_token: Option<String>,
    /// The user's terminal setting (TRD CTX-10), used for `Terminal=true` entries.
    pub terminal: String,
}

fn not_found(msg: String) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, msg)
}

/// The processes that launching `app` with `files` starts through `Exec`: field codes
/// expanded without a shell, the program found on PATH, `Path` as working directory (else
/// the home folder), and the whole command wrapped in the terminal for `Terminal=true`.
/// Fails when `TryExec` or the program is missing, the entry has no `Exec`, or no terminal
/// is found.
pub fn plan(
    dirs: &Dirs,
    app: &AppInfo,
    files: &[PathBuf],
    terminal: &str,
) -> io::Result<Vec<Plan>> {
    let exec = app.exec.as_deref().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::Unsupported,
            format!("{} can only be started over D-Bus", app.id),
        )
    })?;
    if let Some(t) = &app.try_exec
        && dirs.find_program(t).is_none()
    {
        return Err(not_found(format!(
            "{}: TryExec {t} is not installed",
            app.id
        )));
    }
    let tokens = split_exec(exec).map_err(|e| {
        io::Error::new(io::ErrorKind::InvalidData, format!("{}: Exec: {e}", app.id))
    })?;
    let ctx = ExecContext {
        name: &app.name,
        icon: app.icon.as_deref(),
        desktop_file: Some(&app.path),
    };
    let cwd = app
        .working_dir
        .as_ref()
        .filter(|p| p.is_absolute() && p.is_dir())
        .or_else(|| Some(&dirs.home).filter(|h| h.is_dir()))
        .cloned();
    let mut plans = Vec::new();
    for argv in expand(&tokens, files, &ctx) {
        let Some((first, rest)) = argv.split_first() else {
            return Err(not_found(format!("{}: Exec names no program", app.id)));
        };
        let program = first
            .to_str()
            .and_then(|p| dirs.find_program(p))
            .ok_or_else(|| {
                not_found(format!(
                    "{}: {} is not installed",
                    app.id,
                    first.to_string_lossy()
                ))
            })?;
        if app.terminal {
            let dir = cwd.clone().unwrap_or_else(|| PathBuf::from("/"));
            let mut inner: Vec<OsString> = vec![program.into_os_string()];
            inner.extend(rest.iter().cloned());
            let p = terminal_run_command(dirs, terminal, &dir, &inner)
                .ok_or_else(|| not_found(format!("{}: no terminal found to run it in", app.id)))?;
            plans.push(p);
        } else {
            plans.push(Plan {
                program,
                args: rest.to_vec(),
                cwd: cwd.clone(),
            });
        }
    }
    Ok(plans)
}

/// Launches `app` with `files` (none for just starting it). A `DBusActivatable` entry is
/// asked over the session bus first (`org.freedesktop.Application.Open`, or `Activate`
/// without files); if that fails and the entry has an `Exec`, it is started from `Exec`.
pub fn launch(
    dirs: &Dirs,
    app: &AppInfo,
    files: &[PathBuf],
    opts: &LaunchOptions,
) -> io::Result<()> {
    let token = opts.activation_token.as_deref().filter(|t| !t.is_empty());
    if app.dbus_activatable {
        match app.dbus_name() {
            Some(name) => match dbus_activate(dirs, name, files, token) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    log::warn!("D-Bus activation of {} failed: {e}", app.id);
                    if app.exec.is_none() {
                        return Err(io::Error::other(format!(
                            "{} could not be started over D-Bus: {e}",
                            app.id
                        )));
                    }
                }
            },
            None => log::warn!("{}: DBusActivatable, but the ID is not a bus name", app.id),
        }
    }
    let plans = plan(dirs, app, files, &opts.terminal)?;
    for p in &plans {
        spawn_detached(p, token)?;
    }
    Ok(())
}

/// Opens a terminal in `dir` (TRD CTX-10); see [`terminal_command`].
pub fn open_terminal(
    dirs: &Dirs,
    configured: &str,
    dir: &Path,
    activation_token: Option<&str>,
) -> io::Result<()> {
    let p = terminal_command(dirs, configured, dir)
        .ok_or_else(|| not_found("no terminal found; set one in Settings".into()))?;
    spawn_detached(&p, activation_token)
}

/// Starts a process detached from Everyfile (TRD OPN-3): in a new session (`setsid`), with
/// standard input, output and error on `/dev/null`, and waited for on a small thread so it
/// never stays a zombie. Returns once the program has been executed, so a missing program is
/// an error here.
pub fn spawn_detached(plan: &Plan, activation_token: Option<&str>) -> io::Result<()> {
    spawn(plan, activation_token, Stdio::null()).map(|_| ())
}

/// Starts one of Everyfile's own processes (its background service, or a window for a
/// request that service received) the way [`spawn_detached`] starts apps, and returns the
/// new process's ID. With `keep_stderr` the process writes its log lines where this one
/// does. Do not keep it for a process that outlives this one's window: whoever started
/// the app with its output in a pipe would wait for that pipe to close.
pub fn spawn_service(
    plan: &Plan,
    activation_token: Option<&str>,
    keep_stderr: bool,
) -> io::Result<u32> {
    let stderr = if keep_stderr {
        Stdio::inherit()
    } else {
        Stdio::null()
    };
    spawn(plan, activation_token, stderr)
}

fn spawn(plan: &Plan, activation_token: Option<&str>, stderr: Stdio) -> io::Result<u32> {
    let mut cmd = Command::new(&plan.program);
    cmd.args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr);
    if let Some(dir) = &plan.cwd {
        cmd.current_dir(dir);
    }
    match activation_token.filter(|t| !t.is_empty()) {
        Some(t) => {
            cmd.env("XDG_ACTIVATION_TOKEN", t)
                .env("DESKTOP_STARTUP_ID", t);
        }
        None => {
            cmd.env_remove("XDG_ACTIVATION_TOKEN")
                .env_remove("DESKTOP_STARTUP_ID");
        }
    }
    // SAFETY: setsid is a single system call, safe between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            rustix::process::setsid()
                .map(|_| ())
                .map_err(io::Error::from)
        });
    }
    let mut child = cmd.spawn()?;
    let pid = child.id();
    log::info!("started {}", describe(&plan.program, &plan.args));
    std::thread::Builder::new()
        .name("everyfile-reap".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(pid)
}

/// Calls `org.freedesktop.Application` on the session bus, which starts the app if needed.
fn dbus_activate(
    dirs: &Dirs,
    name: &str,
    files: &[PathBuf],
    token: Option<&str>,
) -> zbus::Result<()> {
    use zbus::blocking::connection::Builder;
    use zbus::zvariant::Value;
    let builder = match &dirs.session_bus {
        Some(a) => Builder::address(a.as_str())?,
        None => Builder::session()?,
    };
    let conn = builder.method_timeout(DBUS_TIMEOUT).build()?;
    let path = dbus_object_path(name);
    let mut platform: HashMap<&str, Value> = HashMap::new();
    if let Some(t) = token {
        platform.insert("activation-token", Value::from(t));
        platform.insert("desktop-startup-id", Value::from(t));
    }
    let iface = Some("org.freedesktop.Application");
    if files.is_empty() {
        conn.call_method(Some(name), path.as_str(), iface, "Activate", &(platform,))?;
    } else {
        let uris: Vec<String> = files.iter().map(|f| file_uri(f)).collect();
        conn.call_method(Some(name), path.as_str(), iface, "Open", &(uris, platform))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::time::Instant;

    fn entry(text: &str, path: &Path) -> AppInfo {
        AppInfo::parse(text, "t.desktop", path, None).unwrap()
    }

    fn wait_for(path: &Path) -> String {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(10) {
            if let Ok(s) = std::fs::read_to_string(path)
                && s.ends_with('\n')
            {
                return s;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("marker {} never written", path.display());
    }

    fn os(v: &[&str]) -> Vec<OsString> {
        v.iter().map(OsString::from).collect()
    }

    #[test]
    fn plans_follow_exec_path_and_tryexec() {
        let t = tempfile::tempdir().unwrap();
        let mut d = Dirs::under(t.path());
        std::fs::create_dir_all(&d.home).unwrap();
        let a = entry(
            "[Desktop Entry]\nType=Application\nName=A\nExec=sh -c \"echo %%\" %f\n",
            Path::new("/x/t.desktop"),
        );
        let p = plan(&d, &a, &[PathBuf::from("/f1"), PathBuf::from("/f2")], "").unwrap();
        assert_eq!(p.len(), 2);
        assert_eq!(p[0].program, d.find_program("sh").unwrap());
        assert_eq!(p[0].args, os(&["-c", "echo %", "/f1"]));
        assert_eq!(p[1].args, os(&["-c", "echo %", "/f2"]));
        assert_eq!(p[0].cwd.as_deref(), Some(d.home.as_path()));

        let a = entry(
            &format!(
                "[Desktop Entry]\nType=Application\nName=A\nExec=/bin/true\nPath={}\n",
                t.path().display()
            ),
            Path::new("/x/t.desktop"),
        );
        assert_eq!(
            plan(&d, &a, &[], "").unwrap()[0].cwd.as_deref(),
            Some(t.path())
        );

        let a = entry(
            "[Desktop Entry]\nType=Application\nName=A\nExec=/bin/true\nTryExec=no-such-thing-ew\n",
            Path::new("/x"),
        );
        assert_eq!(
            plan(&d, &a, &[], "").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let a = entry(
            "[Desktop Entry]\nType=Application\nName=A\nExec=no-such-thing-ew\n",
            Path::new("/x"),
        );
        assert_eq!(
            plan(&d, &a, &[], "").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        let a = entry(
            "[Desktop Entry]\nType=Application\nName=A\nDBusActivatable=true\n",
            Path::new("/x"),
        );
        assert_eq!(
            plan(&d, &a, &[], "").unwrap_err().kind(),
            io::ErrorKind::Unsupported
        );

        // Terminal=true runs the command inside the terminal.
        let bin = t.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let term = bin.join("xterm");
        std::fs::write(&term, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&term, std::fs::Permissions::from_mode(0o755)).unwrap();
        d.path = vec![bin.clone()];
        let a = entry(
            "[Desktop Entry]\nType=Application\nName=A\nExec=/bin/true %F\nTerminal=true\n",
            Path::new("/x"),
        );
        let p = plan(&d, &a, &[PathBuf::from("/f")], "").unwrap();
        assert_eq!(p[0].program, term);
        assert_eq!(p[0].args, os(&["-e", "/bin/true", "/f"]));
        d.path = vec![PathBuf::from("/nonexistent-bin")];
        assert_eq!(
            plan(&d, &a, &[], "").unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn launches_detached_with_token_and_cwd() {
        let t = tempfile::tempdir().unwrap();
        let d = Dirs::under(t.path());
        let marker = t.path().join("marker");
        let work = t.path().join("work dir");
        std::fs::create_dir_all(&work).unwrap();
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=A\nPath={}\n\
             Exec=/bin/sh -c \"echo \\\\\"\\\\$XDG_ACTIVATION_TOKEN|\\\\$DESKTOP_STARTUP_ID|\\\\$(pwd)|\\\\$(cut -d' ' -f6 /proc/\\\\$\\\\$/stat)|\\\\$\\\\$|\\\\$1\\\\\" > {}.tmp && mv {}.tmp {}\" sh %f\n",
            work.display(),
            marker.display(),
            marker.display(),
            marker.display()
        );
        let a = entry(&text, Path::new("/x"));
        let opts = LaunchOptions {
            activation_token: Some("tok123".into()),
            terminal: String::new(),
        };
        let start = Instant::now();
        launch(&d, &a, &[PathBuf::from("/some file")], &opts).unwrap();
        assert!(start.elapsed() < Duration::from_secs(5));
        let out = wait_for(&marker);
        let parts: Vec<&str> = out.trim_end().split('|').collect();
        assert_eq!(parts.len(), 6, "{out:?}");
        assert_eq!(parts[0], "tok123");
        assert_eq!(parts[1], "tok123");
        assert_eq!(parts[2], work.to_str().unwrap());
        // setsid makes the shell the leader of a new session.
        assert_eq!(parts[3], parts[4], "child should lead its own session");
        assert_eq!(parts[5], "/some file");
    }

    #[test]
    fn dbus_failure_falls_back_to_exec() {
        let t = tempfile::tempdir().unwrap();
        let d = Dirs::under(t.path());
        let marker = t.path().join("marker");
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=A\nDBusActivatable=true\n\
             Exec=/bin/sh -c \"echo fallback > {}\"\n",
            marker.display()
        );
        let a =
            AppInfo::parse(&text, "org.example.Nothing.desktop", Path::new("/x"), None).unwrap();
        launch(&d, &a, &[], &LaunchOptions::default()).unwrap();
        assert_eq!(wait_for(&marker), "fallback\n");
        // Without Exec the failure is reported.
        let a = AppInfo::parse(
            "[Desktop Entry]\nType=Application\nName=A\nDBusActivatable=true\n",
            "org.example.Nothing.desktop",
            Path::new("/x"),
            None,
        )
        .unwrap();
        assert!(launch(&d, &a, &[], &LaunchOptions::default()).is_err());
    }

    #[test]
    fn missing_program_is_an_error_not_a_panic() {
        let p = Plan {
            program: PathBuf::from("/nonexistent/program"),
            args: vec![],
            cwd: None,
        };
        assert!(spawn_detached(&p, None).is_err());
    }
}
