//! A private D-Bus daemon for tests, so no test touches the real system or session bus
//! with a mutating call. Its configuration has no service directories, so nothing is ever
//! activated on it.

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

pub struct PrivateBus {
    child: Child,
    _dir: tempfile::TempDir,
    pub address: String,
}

/// Starts `dbus-daemon` on a socket in a temporary folder. `None` (with a printed message)
/// when dbus-daemon is not installed or does not start; the caller then skips the test.
pub fn private_bus() -> Option<PrivateBus> {
    let dir = tempfile::tempdir().ok()?;
    let socket = dir.path().join("bus");
    let config = dir.path().join("bus.conf");
    let text = format!(
        r#"<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <type>session</type>
  <listen>unix:path={}</listen>
  <auth>EXTERNAL</auth>
  <policy context="default">
    <allow send_destination="*" eavesdrop="true"/>
    <allow eavesdrop="true"/>
    <allow own="*"/>
  </policy>
</busconfig>
"#,
        socket.display()
    );
    std::fs::write(&config, text).ok()?;
    let child = Command::new("dbus-daemon")
        .arg("--config-file")
        .arg(&config)
        .args(["--nofork", "--print-address"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut child = match child {
        Ok(c) => c,
        Err(e) => {
            eprintln!("skipped: dbus-daemon not available ({e})");
            return None;
        }
    };
    let mut line = String::new();
    let stdout = child.stdout.take()?;
    let read = BufReader::new(stdout).read_line(&mut line);
    let address = line.trim().to_string();
    if read.is_err() || address.is_empty() {
        eprintln!("skipped: dbus-daemon did not start");
        let _ = child.kill();
        let _ = child.wait();
        return None;
    }
    Some(PrivateBus {
        child,
        _dir: dir,
        address,
    })
}

impl Drop for PrivateBus {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
