//! Everyfile: a file explorer for Linux with instant whole-disk search.

extern crate gpui_kit as gpui;

mod actions;
mod apps;
mod assets;
mod clipboard;
mod devices;
mod dialogs;
mod explorer;
mod fm1;
mod format;
mod instance;
mod jobs;
mod launch;
mod live;
mod model;
mod ops_ui;
mod props;
mod services;
#[cfg(feature = "screenshot")]
mod shot;
mod theme;
mod view_chrome;
mod view_list;
mod view_nav;
mod window;

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use gpui_kit::*;

use crate::explorer::Launch;

const HELP: &str = "\
Everyfile: a file explorer for Linux with instant whole-disk search

Usage: everyfile [OPTIONS] [PATH|QUERY...]

  PATH...            open each folder in a tab; a file opens its folder, selected
  QUERY...           words that are not paths are searched for everywhere
  --search QUERY     search everywhere for QUERY
  --folder PATH      open PATH as a folder
  --select PATH      open PATH's folder with PATH selected, also when PATH is a folder
  --properties PATH  the same, and show PATH's properties
  --rescan           ignore the saved index and build a new one
  --new-instance     do not hand the request to a running Everyfile
  --new-window       open a window (as every start does)
  --dbus-service     no window: answer \"Show in folder\" from other apps
                     (org.freedesktop.FileManager1) while Everyfile is the default
                     file manager. Settings starts this at login.
  --version          print the version
  -h, --help         show this help

Settings: ~/.config/everyfile/settings.toml (… → Settings).
Indexed folders: ~/.config/everyfile/config.toml (see `ew config`).";

/// Writes `log` records to standard error.
struct StderrLog;

impl log::Log for StderrLog {
    fn enabled(&self, m: &log::Metadata) -> bool {
        m.level() <= log::Level::Warn || std::env::var_os("EVERYFILE_DEBUG").is_some()
    }
    fn log(&self, r: &log::Record) {
        if self.enabled(r.metadata()) {
            // Not `eprintln!`, which panics when standard error is gone (the terminal the
            // app was started from was closed).
            use std::io::Write;
            let _ = writeln!(
                std::io::stderr(),
                "everyfile: {}: {}",
                r.level().as_str().to_lowercase(),
                r.args()
            );
        }
    }
    fn flush(&self) {}
}

/// Command-line arguments (TRD CLI-2).
struct Args {
    launch: Launch,
    use_cache: bool,
    new_instance: bool,
    dbus_service: bool,
}

fn parse_args() -> Result<Args, i32> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| everyfile_fs::places::home());
    parse(std::env::args_os().skip(1), &cwd)
}

/// Parses the arguments after the program's name; relative paths are taken from `cwd`.
/// `Err` is the exit code after a message (or `--help`, `--version`) was printed.
fn parse(mut args: impl Iterator<Item = OsString>, cwd: &Path) -> Result<Args, i32> {
    let mut launch = Launch::default();
    let mut use_cache = true;
    let mut new_instance = false;
    let mut dbus_service = false;
    let mut words = Vec::new();
    let absolute = |p: OsString| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { cwd.join(p) }
    };
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--rescan") => use_cache = false,
            Some("--new-instance") => new_instance = true,
            Some("--new-window") => {}
            Some("--dbus-service") => dbus_service = true,
            Some("--version") => {
                println!("everyfile {}", env!("CARGO_PKG_VERSION"));
                return Err(0);
            }
            Some("-h" | "--help") => {
                println!("{HELP}");
                return Err(0);
            }
            Some("--search") => match args.next() {
                Some(q) => launch.query = Some(q.to_string_lossy().into_owned()),
                None => {
                    eprintln!("everyfile: --search needs a query");
                    return Err(2);
                }
            },
            // What the path is comes from the flag, not from what is on disk: this is how
            // the background service passes on another app's request (CLI-6).
            Some(flag @ ("--folder" | "--select" | "--properties")) => match args.next() {
                Some(p) => {
                    let p = absolute(p);
                    match flag {
                        "--folder" => launch.folders.push(p),
                        "--select" => launch.select.push(p),
                        _ => {
                            launch.select.push(p);
                            launch.properties = true;
                        }
                    }
                }
                None => {
                    eprintln!("everyfile: {flag} needs a path");
                    return Err(2);
                }
            },
            Some(s) if s.starts_with("--") => {
                eprintln!("everyfile: unknown option {s}; see --help");
                return Err(2);
            }
            // Desktop entries pass file:// URIs (%U).
            Some(u) if u.starts_with("file://") => {
                if let Some(p) = everyfile_fs::address::uri_to_path(u) {
                    match std::fs::metadata(&p) {
                        Ok(m) if m.is_dir() => launch.folders.push(p),
                        Ok(_) => launch.select.push(p),
                        Err(_) => eprintln!("everyfile: {} does not exist", p.display()),
                    }
                }
            }
            _ => {
                let p = absolute(arg.clone());
                match std::fs::metadata(&p) {
                    Ok(m) if m.is_dir() => launch.folders.push(p),
                    Ok(_) => launch.select.push(p),
                    Err(_) => words.push(arg.to_string_lossy().into_owned()),
                }
            }
        }
    }
    if !words.is_empty() && launch.query.is_none() {
        launch.query = Some(words.join(" "));
    }
    Ok(Args {
        launch,
        use_cache,
        new_instance,
        dbus_service,
    })
}

/// Whether the environment names a display server, by the toolkit's own rule (a set but
/// empty variable names none). `GPUI_HEADLESS` asks for no display on purpose.
fn names_a_display() -> bool {
    std::env::var_os("GPUI_HEADLESS").is_some()
        || ["WAYLAND_DISPLAY", "DISPLAY"]
            .iter()
            .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
}

fn main() {
    let _ = log::set_logger(&StderrLog).map(|()| log::set_max_level(log::LevelFilter::Debug));
    everyfile_core::config::adopt_earlier_name();
    let Args {
        launch,
        use_cache,
        new_instance,
        dbus_service,
    } = match parse_args() {
        Ok(v) => v,
        Err(code) => std::process::exit(code),
    };

    if dbus_service {
        // The background service of CLI-6: no window, and the toolkit is never started.
        std::process::exit(fm1::hold());
    }

    #[cfg(feature = "screenshot")]
    if let Some(out) = std::env::var_os("EVERYFILE_SCREENSHOT") {
        shot::run(PathBuf::from(out), launch);
        return;
    }

    // A second start opens a window in the running instance (TRD WIN-6). That needs no
    // display here: the request may come from a session that has none.
    if !new_instance && instance::forward_own(&launch) {
        return;
    }
    // Without a display the toolkit would start headless and open a window nobody can see
    // or close, and this process would stay behind for good.
    if !names_a_display() {
        eprintln!(
            "everyfile: no display to open a window on: neither WAYLAND_DISPLAY nor DISPLAY is set"
        );
        std::process::exit(1);
    }
    let listener = if new_instance {
        None
    } else {
        instance::listen()
    };

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(move |cx| {
            window::init_app(use_cache, cx);
            if let Some(l) = listener {
                instance::serve(l, cx);
            }
            // A separate instance leaves the "Show in folder" service to the main one.
            if !new_instance {
                fm1::keep_serving();
            }
            window::open(launch, cx);
        });
}

#[cfg(test)]
mod tests {
    // Named one by one: a glob would also bring in the toolkit's own `test` attribute.
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    use super::{Args, parse};

    fn parsed(args: &[&str], cwd: &Path) -> Args {
        match parse(args.iter().map(OsString::from), cwd) {
            Ok(a) => a,
            Err(code) => panic!("exit code {code} for {args:?}"),
        }
    }

    #[test]
    fn paths_are_sorted_by_what_they_are() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("dir")).unwrap();
        std::fs::write(t.path().join("file.txt"), b"x").unwrap();
        let a = parsed(&["dir", "file.txt", "two", "words"], t.path());
        assert_eq!(a.launch.folders, [t.path().join("dir")]);
        assert_eq!(a.launch.select, [t.path().join("file.txt")]);
        assert_eq!(a.launch.query.as_deref(), Some("two words"));
        assert!(!a.launch.properties && a.use_cache && !a.new_instance && !a.dbus_service);
    }

    #[test]
    fn flags_say_what_a_path_is() {
        let t = tempfile::tempdir().unwrap();
        std::fs::create_dir(t.path().join("dir")).unwrap();
        // A folder to select in its parent, a folder that is gone, a relative path.
        let a = parsed(
            &[
                "--select",
                "dir",
                "--folder",
                "/gone/folder",
                "--select",
                "/a/-b",
            ],
            t.path(),
        );
        assert_eq!(
            a.launch.select,
            [t.path().join("dir"), PathBuf::from("/a/-b")]
        );
        assert_eq!(a.launch.folders, [PathBuf::from("/gone/folder")]);
        assert_eq!(a.launch.query, None);
        assert!(!a.launch.properties);

        let a = parsed(&["--properties", "/etc/hosts"], t.path());
        assert_eq!(a.launch.select, [PathBuf::from("/etc/hosts")]);
        assert!(a.launch.properties);

        assert!(parsed(&["--dbus-service"], t.path()).dbus_service);
        for incomplete in ["--select", "--folder", "--properties", "--search"] {
            assert_eq!(
                parse([OsString::from(incomplete)].into_iter(), t.path()).err(),
                Some(2)
            );
        }
        assert_eq!(
            parse([OsString::from("--no-such-flag")].into_iter(), t.path()).err(),
            Some(2)
        );
    }
}
