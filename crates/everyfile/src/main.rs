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

use std::path::PathBuf;

use gpui_kit::*;

use crate::explorer::Launch;

const HELP: &str = "\
Everyfile: a file explorer for Linux with instant whole-disk search

Usage: everyfile [OPTIONS] [PATH|QUERY...]

  PATH...          open each folder in a tab; a file opens its folder, selected
  QUERY...         words that are not paths are searched for everywhere
  --search QUERY   search everywhere for QUERY
  --rescan         ignore the saved index and build a new one
  --new-instance   do not hand the request to a running Everyfile
  --new-window     open a window (as every start does)
  --dbus-service   start without a window and serve org.freedesktop.FileManager1
  --version        print the version
  -h, --help       show this help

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
            eprintln!(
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
    let mut launch = Launch::default();
    let mut use_cache = true;
    let mut new_instance = false;
    let mut dbus_service = false;
    let mut words = Vec::new();
    let mut args = std::env::args_os().skip(1);
    let cwd = std::env::current_dir().unwrap_or_else(|_| everyfile_fs::places::home());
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
                let p = PathBuf::from(&arg);
                let p = if p.is_absolute() { p } else { cwd.join(p) };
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

    #[cfg(feature = "screenshot")]
    if let Some(out) = std::env::var_os("EVERYFILE_SCREENSHOT") {
        shot::run(PathBuf::from(out), launch);
        return;
    }

    // A second start opens a window in the running instance (TRD WIN-6).
    let listener = if new_instance {
        None
    } else if dbus_service {
        // Started by D-Bus: a running instance would own the name already, so this is the
        // first; it opens windows only for requests.
        match instance::listen_only() {
            instance::Start::Forwarded => return,
            instance::Start::Primary(l) => l,
        }
    } else {
        match instance::forward_or_listen(&launch) {
            instance::Start::Forwarded => return,
            instance::Start::Primary(l) => l,
        }
    };

    gpui_kit::application()
        .with_assets(assets::AppAssets)
        .run(move |cx| {
            window::init_app(use_cache, cx);
            if let Some(l) = listener {
                instance::serve(l, cx);
            }
            fm1::start(dbus_service, cx);
            if !dbus_service {
                window::open(launch, cx);
            }
        });
}
