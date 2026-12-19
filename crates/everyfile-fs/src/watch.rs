//! Watching the folders that are on screen (TRD 7.4, LST-7, NAV-9).
//!
//! One inotify instance for the whole app. Each folder shown in a tab or expanded in the
//! tree holds a counted watch; the watch is removed when nothing shows the folder. Events are
//! coalesced for 75 ms and reported as the set of folders that changed, so a burst of
//! writes costs one re-read. An overflow reports every watched folder.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};

/// Why a folder could not be watched.
#[derive(Debug)]
pub enum WatchError {
    /// The per-user watch limit is reached (`fs.inotify.max_user_watches`).
    LimitReached,
    Other(io::Error),
}

#[derive(Default)]
struct State {
    by_path: HashMap<PathBuf, (i32, usize)>,
    by_wd: HashMap<i32, PathBuf>,
}

#[derive(Clone)]
pub struct Watcher {
    fd: Arc<OwnedFd>,
    state: Arc<Mutex<State>>,
}

const COALESCE_MS: i64 = 75;

impl Watcher {
    /// Starts the watcher thread. `on_change` runs on that thread with each batch of
    /// changed folders.
    pub fn start(on_change: impl Fn(Vec<PathBuf>) + Send + 'static) -> io::Result<Watcher> {
        let fd = Arc::new(inotify::init(CreateFlags::CLOEXEC)?);
        let state: Arc<Mutex<State>> = Arc::default();
        let w = Watcher {
            fd: fd.clone(),
            state: state.clone(),
        };
        std::thread::Builder::new()
            .name("everyfile-watch".into())
            .spawn(move || run(&fd, &state, on_change))?;
        Ok(w)
    }

    /// Adds one reference to a watch on `dir`.
    pub fn watch(&self, dir: &Path) -> Result<(), WatchError> {
        let mut st = self.state.lock().unwrap();
        if let Some((_, refs)) = st.by_path.get_mut(dir) {
            *refs += 1;
            return Ok(());
        }
        let wd = inotify::add_watch(
            self.fd.as_fd(),
            dir,
            WatchFlags::CREATE
                | WatchFlags::DELETE
                | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO
                | WatchFlags::CLOSE_WRITE
                | WatchFlags::ATTRIB
                | WatchFlags::DELETE_SELF
                | WatchFlags::MOVE_SELF
                | WatchFlags::ONLYDIR
                | WatchFlags::DONT_FOLLOW,
        )
        .map_err(|e| {
            if e == rustix::io::Errno::NOSPC {
                WatchError::LimitReached
            } else {
                WatchError::Other(e.into())
            }
        })?;
        // Two paths can name one folder (a link); inotify then returns the same wd.
        st.by_wd.insert(wd, dir.to_path_buf());
        st.by_path.insert(dir.to_path_buf(), (wd, 1));
        Ok(())
    }

    /// Drops one reference; the watch goes when the last one does.
    pub fn unwatch(&self, dir: &Path) {
        let mut st = self.state.lock().unwrap();
        let Some((wd, refs)) = st.by_path.get_mut(dir) else {
            return;
        };
        *refs -= 1;
        if *refs == 0 {
            let wd = *wd;
            st.by_path.remove(dir);
            if !st.by_path.values().any(|(w, _)| *w == wd) {
                st.by_wd.remove(&wd);
                let _ = inotify::remove_watch(self.fd.as_fd(), wd);
            }
        }
    }

    pub fn watched(&self) -> usize {
        self.state.lock().unwrap().by_path.len()
    }
}

fn run(fd: &OwnedFd, state: &Mutex<State>, on_change: impl Fn(Vec<PathBuf>)) {
    let mut buf = vec![std::mem::MaybeUninit::<u8>::uninit(); 64 * 1024];
    loop {
        let mut changed: HashSet<PathBuf> = HashSet::new();
        // Wait for the first event, then gather the rest of the burst.
        if wait(fd, None).is_err() {
            return;
        }
        loop {
            if read_events(fd, &mut buf, state, &mut changed).is_err() {
                return;
            }
            match wait(fd, Some(COALESCE_MS)) {
                Ok(true) => continue,
                Ok(false) => break,
                Err(_) => return,
            }
        }
        if !changed.is_empty() {
            on_change(changed.into_iter().collect());
        }
    }
}

/// Waits until the descriptor is readable; `Ok(false)` on timeout.
fn wait(fd: &OwnedFd, timeout_ms: Option<i64>) -> io::Result<bool> {
    let mut fds = [PollFd::new(fd, PollFlags::IN)];
    let ts = timeout_ms.map(|ms| Timespec {
        tv_sec: ms / 1000,
        tv_nsec: (ms % 1000) * 1_000_000,
    });
    loop {
        match poll(&mut fds, ts.as_ref()) {
            Ok(n) => return Ok(n > 0),
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

fn read_events(
    fd: &OwnedFd,
    buf: &mut [std::mem::MaybeUninit<u8>],
    state: &Mutex<State>,
    changed: &mut HashSet<PathBuf>,
) -> io::Result<()> {
    let mut reader = inotify::Reader::new(fd.as_fd(), buf);
    loop {
        match reader.next() {
            Ok(ev) => {
                let st = state.lock().unwrap();
                if ev.events().contains(ReadFlags::QUEUE_OVERFLOW) {
                    changed.extend(st.by_path.keys().cloned());
                } else if let Some(dir) = st.by_wd.get(&ev.wd()) {
                    changed.insert(dir.clone());
                    // Every path that shares this watch changed too.
                    for (p, (w, _)) in &st.by_path {
                        if *w == ev.wd() {
                            changed.insert(p.clone());
                        }
                    }
                }
                if reader.is_buffer_empty() {
                    return Ok(());
                }
            }
            Err(rustix::io::Errno::AGAIN) => return Ok(()),
            Err(rustix::io::Errno::INTR) => continue,
            Err(e) => return Err(e.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn reports_changes_in_watched_folders_only() {
        let root = std::env::temp_dir().join(format!("ew-fs-watch-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("seen")).unwrap();
        std::fs::create_dir_all(root.join("unseen")).unwrap();
        let (tx, rx) = mpsc::channel();
        let w = Watcher::start(move |dirs| {
            let _ = tx.send(dirs);
        })
        .unwrap();
        w.watch(&root.join("seen")).unwrap();
        w.watch(&root.join("seen")).unwrap();
        std::fs::write(root.join("unseen/x"), b"1").unwrap();
        std::fs::write(root.join("seen/a"), b"1").unwrap();
        std::fs::write(root.join("seen/b"), b"1").unwrap();
        let got = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(got, vec![root.join("seen")], "one batch for a burst");
        // Two references: one unwatch keeps it.
        w.unwatch(&root.join("seen"));
        std::fs::remove_file(root.join("seen/a")).unwrap();
        assert!(rx.recv_timeout(Duration::from_secs(5)).is_ok());
        w.unwatch(&root.join("seen"));
        assert_eq!(w.watched(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }
}
