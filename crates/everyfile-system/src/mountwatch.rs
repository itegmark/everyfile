//! Wakes the app when the mount table changes (TRD DEV-2), with no timer.
//!
//! The kernel marks an open `/proc/self/mountinfo` with `POLLPRI | POLLERR` whenever a mount
//! is added, removed or changed in the process's mount namespace, and clears the mark on the
//! next `poll`. A thread waits in `poll` on that file and on an eventfd; dropping the
//! [`MountWatcher`] writes to the eventfd, which ends the thread.
//!
//! The callback only says "something changed". The app then re-reads the table with
//! `everyfile_fs::devices::volumes()`, which reads `/proc` and never blocks.

use std::fs::File;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;

use rustix::event::{EventfdFlags, PollFd, PollFlags, eventfd, poll};

/// A running mount-table watch. Dropping it stops the thread and waits for it to end.
pub struct MountWatcher {
    stop: OwnedFd,
    thread: Option<JoinHandle<()>>,
}

impl MountWatcher {
    /// Watches this process's mount table. `on_change` runs on the watcher's own thread,
    /// once per change burst seen by one `poll`; it should only send a message (for
    /// example into the app's channel) and return.
    pub fn start(on_change: impl Fn() + Send + 'static) -> io::Result<MountWatcher> {
        Self::start_for(Path::new("/proc/self/mountinfo"), on_change)
    }

    /// Watches a given mountinfo file, such as `/proc/<pid>/mountinfo` of a process in
    /// another mount namespace. Used by tests; the app uses [`MountWatcher::start`].
    pub fn start_for(
        mountinfo: &Path,
        on_change: impl Fn() + Send + 'static,
    ) -> io::Result<MountWatcher> {
        let file = File::open(mountinfo)?;
        let stop = eventfd(0, EventfdFlags::CLOEXEC | EventfdFlags::NONBLOCK)?;
        let stop_thread = stop.try_clone()?;
        let path = mountinfo.to_path_buf();
        let thread = std::thread::Builder::new()
            .name("mount-watch".into())
            .spawn(move || run(file, stop_thread, path, on_change))?;
        Ok(MountWatcher {
            stop,
            thread: Some(thread),
        })
    }
}

fn run(file: File, stop: OwnedFd, path: PathBuf, on_change: impl Fn()) {
    loop {
        let mut fds = [
            PollFd::new(&file, PollFlags::PRI | PollFlags::ERR),
            PollFd::new(&stop, PollFlags::IN),
        ];
        match poll(&mut fds, None) {
            Ok(_) => {}
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => {
                log::warn!("mount watch on {} stopped: {e}", path.display());
                return;
            }
        }
        if !fds[1].revents().is_empty() {
            return;
        }
        let ev = fds[0].revents();
        if ev.contains(PollFlags::NVAL) {
            log::warn!("mount watch on {}: file closed", path.display());
            return;
        }
        if ev.intersects(PollFlags::PRI | PollFlags::ERR) {
            on_change();
        } else if ev.contains(PollFlags::HUP) {
            // The process behind /proc/<pid> is gone; nothing more will change.
            return;
        }
    }
}

impl Drop for MountWatcher {
    fn drop(&mut self) {
        if let Err(e) = rustix::io::write(self.stop.as_fd(), &1u64.to_ne_bytes()) {
            log::warn!("could not stop the mount watch: {e}");
            return; // Never join a thread that was not told to stop.
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    #[test]
    fn starts_and_stops_quietly() {
        let (tx, rx) = mpsc::channel();
        let w = MountWatcher::start(move || {
            let _ = tx.send(());
        })
        .unwrap();
        let t = Instant::now();
        drop(w);
        assert!(t.elapsed() < Duration::from_secs(1));
        // No change was made, so no spurious wake-up at start.
        assert!(rx.try_recv().is_err());
    }

    #[test]
    fn missing_file_is_an_error() {
        assert!(MountWatcher::start_for(Path::new("/nonexistent/mountinfo"), || {}).is_err());
    }

    /// Mounts a tmpfs inside a throwaway user and mount namespace (`unshare -Urm`) and
    /// watches that process's table. Nothing on the real system is mounted. Skipped where
    /// unprivileged user namespaces are not allowed.
    #[test]
    fn sees_a_mount_in_a_private_namespace() {
        let child = Command::new("unshare")
            .args([
                "-Urm",
                "sh",
                "-c",
                "read _ && mount -t tmpfs none /mnt && read _",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        let Ok(mut child) = child else {
            eprintln!("skipped: unshare not available");
            return;
        };
        // Wait until the child is in its own mount namespace before watching it.
        let ours = std::fs::read_link("/proc/self/ns/mnt").ok();
        let theirs = format!("/proc/{}/ns/mnt", child.id());
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && std::fs::read_link(&theirs).ok() == ours {
            std::thread::sleep(Duration::from_millis(20));
        }
        if std::fs::read_link(&theirs).ok() == ours || matches!(child.try_wait(), Ok(Some(_))) {
            let _ = child.kill();
            let _ = child.wait();
            eprintln!("skipped: unprivileged user namespaces are not allowed here");
            return;
        }
        let mountinfo = PathBuf::from(format!("/proc/{}/mountinfo", child.id()));
        let (tx, rx) = mpsc::channel();
        let w = MountWatcher::start_for(&mountinfo, move || {
            let _ = tx.send(());
        })
        .unwrap();
        {
            use std::io::Write;
            let stdin = child.stdin.as_mut().unwrap();
            let _ = stdin.write_all(b"go\n");
        }
        let got = rx.recv_timeout(Duration::from_secs(5));
        let still_running = matches!(child.try_wait(), Ok(None));
        drop(w);
        drop(child.stdin.take());
        let _ = child.kill();
        let _ = child.wait();
        if !still_running && got.is_err() {
            eprintln!("skipped: mount in the private namespace failed");
            return;
        }
        assert!(got.is_ok(), "no change reported within 5 s");
    }
}
