//! `everyfile-watchd`: the privileged change watcher (TRD 7.6, SEC-3, SEC-5).
//! Meant to run as the systemd service in `everyfile-watchd.service`.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use everyfile_watchd::protocol::DEFAULT_SOCKET;
use everyfile_watchd::service::{Fanotify, Limits, Server, bind};

const USAGE: &str = "\
usage: everyfile-watchd [options]

Tells Everyfile which of its registered folders changed, using fanotify file
system marks. Needs CAP_SYS_ADMIN; run it as the everyfile-watchd systemd service.
It never sends file names or paths to its clients.

options:
  --socket PATH                 listening socket [default: /run/everyfile-watchd/watchd.sock]
  --max-clients N               connections in total [64]
  --max-clients-per-user N      connections per user [8]
  --max-registrations N         folders per connection [1000000]
  --max-total-registrations N   folders over all connections [4000000]
  --max-queue N                 changed folders queued per client before \"lost\" [65536]
  --coalesce-ms N               gather changes this long before sending [50]
  -h, --help                    show this help
  -V, --version                 show the version
";

/// CAP_SYS_ADMIN is bit 21 of the effective capability set.
fn has_cap_sys_admin() -> Option<bool> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let hex = status
        .lines()
        .find_map(|l| l.strip_prefix("CapEff:"))?
        .trim();
    let caps = u64::from_str_radix(hex, 16).ok()?;
    Some(caps & (1 << 21) != 0)
}

fn parse() -> Result<Option<(PathBuf, Limits)>, String> {
    let mut socket = PathBuf::from(DEFAULT_SOCKET);
    let mut limits = Limits::default();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        let mut num = |name: &str| -> Result<usize, String> {
            let v = args.next().ok_or(format!("{name} needs a value"))?;
            v.parse::<usize>()
                .ok()
                .filter(|&n| n > 0)
                .ok_or(format!("{name}: not a positive number: {v}"))
        };
        match a.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                return Ok(None);
            }
            "-V" | "--version" => {
                println!("everyfile-watchd {}", env!("CARGO_PKG_VERSION"));
                return Ok(None);
            }
            "--socket" => {
                socket = PathBuf::from(args.next().ok_or("--socket needs a value")?);
            }
            "--max-clients" => limits.max_clients = num(&a)?,
            "--max-clients-per-user" => limits.max_clients_per_uid = num(&a)?,
            "--max-registrations" => limits.max_registrations = num(&a)?,
            "--max-total-registrations" => limits.max_total_registrations = num(&a)?,
            "--max-queue" => limits.max_queue = num(&a)?,
            "--coalesce-ms" => limits.coalesce = Duration::from_millis(num(&a)? as u64),
            _ => return Err(format!("unknown argument: {a}\n\n{USAGE}")),
        }
    }
    Ok(Some((socket, limits)))
}

fn main() -> ExitCode {
    let (socket, limits) = match parse() {
        Ok(Some(x)) => x,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("everyfile-watchd: {e}");
            return ExitCode::from(2);
        }
    };
    if has_cap_sys_admin() == Some(false) {
        eprintln!("everyfile-watchd: needs CAP_SYS_ADMIN for fanotify file system marks");
        return ExitCode::FAILURE;
    }
    let source = match Fanotify::new() {
        Ok(s) => s,
        Err(e) => {
            eprintln!("everyfile-watchd: fanotify_init failed (Linux 5.9 or later needed): {e}");
            return ExitCode::FAILURE;
        }
    };
    let listener = match bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            eprintln!(
                "everyfile-watchd: cannot listen on {}: {e}",
                socket.display()
            );
            return ExitCode::FAILURE;
        }
    };
    eprintln!("everyfile-watchd: listening on {}", socket.display());
    let mut server = Server::new(listener, source, limits);
    // Stopped by SIGTERM (default action); systemd removes the runtime directory.
    let never = AtomicBool::new(false);
    match server.run(&never) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("everyfile-watchd: {e}");
            ExitCode::FAILURE
        }
    }
}
