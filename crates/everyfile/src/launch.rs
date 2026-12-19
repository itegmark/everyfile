//! Starting a program the user chose to run (OPN-4); applications and the terminal start
//! through `everyfile-desktop` (see `apps.rs`).
//! Children are reaped on a thread so none is left a zombie.

use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

fn spawn(mut cmd: Command) -> io::Result<()> {
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = cmd.spawn()?;
    std::thread::Builder::new()
        .name("everyfile-reap".into())
        .spawn(move || {
            let _ = child.wait();
        })?;
    Ok(())
}

/// Runs a program the user confirmed (TRD OPN-4).
pub fn run(path: &Path) -> io::Result<()> {
    let mut cmd = Command::new(path);
    if let Some(dir) = path.parent() {
        cmd.current_dir(dir);
    }
    spawn(cmd)
}
