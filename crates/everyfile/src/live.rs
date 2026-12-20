//! The live index (TRD ENG-5, IDX-5): directories known to have changed are re-read and
//! applied to the snapshot in batches, on a thread of their own, instead of rescanning the
//! disk. Changes come from the app's own operations, from the folders open in its windows,
//! and, when `everyfile-watchd` is installed, from the whole indexed tree. Without the
//! service, changes made by other programs elsewhere still wait for the next rescan.
//!
//! Every update is made on the snapshot the hub last handed over (a load or a scan) and is
//! tagged with that snapshot's generation; the hub drops updates made on an older one. While
//! a scan runs, the directories changed meanwhile are kept and read again on its result, so
//! nothing the scan walked past early is lost.

use std::collections::HashSet;
use std::io;
use std::os::unix::ffi::OsStrExt as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use everyfile_core::scan::ScanOptions;
use everyfile_core::update::{read_dir, read_subtree};
use everyfile_core::{Change, DirListing, Snapshot, UpdateOptions, UpdateReport, store};
use everyfile_watchd::{ConnectError, DEFAULT_SOCKET, WatchEvent, Watcher, WatcherOptions};

/// Changes closer together than this are applied as one batch.
const BATCH: Duration = Duration::from_millis(400);
/// After a batch, the next waits at least this many times as long as it took, so a folder
/// that changes all the time cannot keep a core busy; at most `MAX_PAUSE`.
const PAUSE_FACTOR: u32 = 10;
const MAX_PAUSE: Duration = Duration::from_secs(5);
/// The live index is saved at most this often (and not while a scan runs).
const SAVE_EVERY: Duration = Duration::from_secs(60);
/// New folders read in one batch at most; deeper ones wait for the next batch.
const MAX_NEW_DIRS: usize = 50_000;

pub enum ToLive {
    /// A snapshot from a load or a scan; updates are made on it from now on.
    Base {
        snap: Snapshot,
        generation: u64,
    },
    ScanStarted,
    ScanEnded,
    /// Directories whose contents may have changed.
    Dirty(Vec<PathBuf>),
    /// From the service's client: changes were lost.
    Lost,
}

pub enum FromLive {
    Updated {
        snap: Snapshot,
        generation: u64,
        report: UpdateReport,
    },
    /// Changes were lost; only a rescan brings the index back in step.
    Lost,
    /// Whether the change service is connected (the whole index is then kept current).
    Watching(bool),
}

pub struct Live {
    tx: mpsc::Sender<ToLive>,
}

impl Live {
    /// Starts the live-index thread. `out` gets its results; `path` and `key` are where
    /// and how the index is saved.
    pub fn start(
        opts: ScanOptions,
        path: PathBuf,
        key: Vec<u8>,
        out: impl Fn(FromLive) + Send + 'static,
    ) -> Live {
        let (tx, rx) = mpsc::channel();
        let back = tx.clone();
        std::thread::Builder::new()
            .name("everyfile-live".into())
            .spawn(move || {
                let mut worker = Worker {
                    opts,
                    path,
                    key,
                    out: Box::new(out),
                    back,
                    base: None,
                    dirty: HashSet::new(),
                    since_scan: HashSet::new(),
                    first_dirty: None,
                    pause_until: Instant::now(),
                    scanning: false,
                    unsaved: false,
                    last_save: Instant::now(),
                    watcher: None,
                    told_missing: false,
                };
                worker.run(rx);
            })
            .expect("could not start the live index thread");
        Live { tx }
    }

    pub fn send(&self, msg: ToLive) {
        let _ = self.tx.send(msg);
    }
}

struct Worker {
    opts: ScanOptions,
    path: PathBuf,
    key: Vec<u8>,
    out: Box<dyn Fn(FromLive) + Send>,
    back: mpsc::Sender<ToLive>,
    base: Option<(Snapshot, u64)>,
    dirty: HashSet<PathBuf>,
    /// Directories changed since the running scan started.
    since_scan: HashSet<PathBuf>,
    first_dirty: Option<Instant>,
    /// No batch before this (see `PAUSE_FACTOR`).
    pause_until: Instant,
    scanning: bool,
    unsaved: bool,
    last_save: Instant,
    watcher: Option<Watcher>,
    told_missing: bool,
}

impl Worker {
    fn run(&mut self, rx: mpsc::Receiver<ToLive>) {
        loop {
            let wait = match self.first_dirty {
                Some(_) => self.due().saturating_duration_since(Instant::now()),
                None => SAVE_EVERY,
            };
            match rx.recv_timeout(wait) {
                Ok(m) => self.handle(m),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            while let Ok(m) = rx.try_recv() {
                self.handle(m);
            }
            if self.first_dirty.is_some() && Instant::now() >= self.due() {
                let started = Instant::now();
                self.apply_dirty();
                self.pause_until =
                    Instant::now() + (started.elapsed() * PAUSE_FACTOR).min(MAX_PAUSE);
            }
            if self.unsaved && !self.scanning && self.last_save.elapsed() >= SAVE_EVERY {
                self.save();
            }
        }
    }

    /// When the waiting changes are applied.
    fn due(&self) -> Instant {
        self.first_dirty
            .map_or(self.pause_until, |t| (t + BATCH).max(self.pause_until))
    }

    fn handle(&mut self, msg: ToLive) {
        match msg {
            ToLive::Base { snap, generation } => {
                self.base = Some((snap, generation));
                self.unsaved = false;
                // Whatever changed during the scan is read again on its result.
                let again: Vec<PathBuf> = self.since_scan.drain().collect();
                self.mark(again);
                self.watch_all();
            }
            ToLive::ScanStarted => {
                self.scanning = true;
                self.since_scan.clear();
            }
            ToLive::ScanEnded => {
                self.scanning = false;
                self.last_save = Instant::now();
            }
            ToLive::Dirty(dirs) => self.mark(dirs),
            ToLive::Lost => (self.out)(FromLive::Lost),
        }
    }

    fn mark(&mut self, dirs: Vec<PathBuf>) {
        if dirs.is_empty() {
            return;
        }
        if self.scanning {
            self.since_scan.extend(dirs.iter().cloned());
        }
        self.dirty.extend(dirs);
        self.first_dirty.get_or_insert_with(Instant::now);
    }

    /// Connects to the change service if it runs, and registers every indexed directory
    /// (those already registered are skipped).
    fn watch_all(&mut self) {
        // A screenshot never talks to the system's change service: the picture must not
        // depend on what runs on the machine that takes it (TRD TEST-6).
        #[cfg(feature = "screenshot")]
        if crate::shot::active() {
            return;
        }
        if self.watcher.is_none() {
            let back = self.back.clone();
            match Watcher::start(DEFAULT_SOCKET, WatcherOptions::default(), move |ev| {
                let msg = match ev {
                    WatchEvent::Changed(p) => ToLive::Dirty(vec![p]),
                    WatchEvent::Lost => ToLive::Lost,
                    WatchEvent::NotWatched(p, why) => {
                        log::info!("not watched by the service: {}: {why}", p.display());
                        return;
                    }
                    WatchEvent::Connected | WatchEvent::Disconnected => return,
                };
                let _ = back.send(msg);
            }) {
                Ok(w) => {
                    self.watcher = Some(w);
                    (self.out)(FromLive::Watching(true));
                }
                Err(ConnectError::NotInstalled(_)) => {
                    if !self.told_missing {
                        self.told_missing = true;
                        log::info!(
                            "everyfile-watchd is not running: changes made by other programs \
                             appear at the next rescan"
                        );
                    }
                    return;
                }
                Err(e) => {
                    log::warn!("cannot connect to everyfile-watchd: {e}");
                    return;
                }
            }
        }
        let (Some(w), Some((snap, _))) = (&self.watcher, &self.base) else {
            return;
        };
        let index = &snap.index;
        let dirs: Vec<PathBuf> = (0..index.len() as u32)
            .filter(|&id| index.is_dir(id))
            .map(|id| index.full_path(id))
            .collect();
        match w.add(dirs) {
            Ok(failed) if !failed.is_empty() => {
                log::info!("{} folders could not be watched", failed.len())
            }
            Ok(_) => {}
            Err(e) => log::warn!("registering folders with everyfile-watchd: {e}"),
        }
    }

    fn apply_dirty(&mut self) {
        self.first_dirty = None;
        let Some((base, generation)) = self.base.clone() else {
            return;
        };
        let dirs: Vec<PathBuf> = self.dirty.drain().collect();
        let uopts = UpdateOptions::from_scan_options(&self.opts);
        let Some((snap, report)) = update(&base, dirs, &uopts) else {
            return;
        };
        // A change under a folder the index does not have yet: read the nearest folder it
        // has (the parents, up to a root).
        let roots: Vec<Vec<u8>> = snap.index.roots().iter().map(|r| r.path.clone()).collect();
        let retry: Vec<PathBuf> = report
            .skipped
            .iter()
            .filter(|p| {
                let b = p.as_os_str().as_bytes();
                roots.iter().any(|r| {
                    b.len() > r.len()
                        && b.starts_with(r)
                        && (r.as_slice() == b"/" || b[r.len()] == b'/')
                })
            })
            .filter_map(|p| p.parent().map(Path::to_path_buf))
            .collect();
        if let Some(w) = &self.watcher {
            if !report.removed_dirs.is_empty() {
                w.remove(report.removed_dirs.iter().map(PathBuf::as_path));
            }
            if !report.added_dirs.is_empty() {
                let _ = w.add(report.added_dirs.clone());
            }
        }
        let changed = report.added + report.removed + report.updated > 0;
        if changed {
            self.unsaved = true;
            self.base = Some((snap.clone(), generation));
            (self.out)(FromLive::Updated {
                snap,
                generation,
                report,
            });
        }
        self.mark(retry);
    }

    fn save(&mut self) {
        self.last_save = Instant::now();
        if let Some((snap, _)) = &self.base
            && snap.meta.is_some()
        {
            store::save_quietly(&self.path, snap, &self.key);
            self.unsaved = false;
        }
    }
}

/// Re-reads `dirs` and applies them to `base`, then reads the folders that appeared.
fn update(
    base: &Snapshot,
    mut dirs: Vec<PathBuf>,
    uopts: &UpdateOptions,
) -> Option<(Snapshot, UpdateReport)> {
    // Parents before children: a new folder is in the index before its own listing.
    dirs.sort_by_key(|p| p.as_os_str().len());
    let mut changes = Vec::new();
    let mut seen = HashSet::new();
    for d in dirs {
        if let Some(l) = listing(&d, &mut seen) {
            changes.push(Change::Listed(l));
        }
    }
    let (mut snap, mut report) = match base.apply_changes(changes, uopts) {
        Ok(r) => r,
        Err(e) => {
            log::warn!("cannot update the index: {e}");
            return None;
        }
    };
    let mut budget = MAX_NEW_DIRS;
    while !report.unread.is_empty() && budget > 0 {
        let mut more = Vec::new();
        for d in std::mem::take(&mut report.unread) {
            if budget == 0 {
                break;
            }
            match read_subtree(&d, uopts, budget) {
                Ok(ls) => {
                    budget = budget.saturating_sub(ls.len());
                    more.extend(ls.into_iter().map(Change::Listed));
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => more.push(Change::Listed(DirListing::empty(d))),
            }
        }
        if more.is_empty() {
            break;
        }
        let Ok((next, r)) = snap.apply_changes(more, uopts) else {
            break;
        };
        snap = next;
        report.added += r.added;
        report.removed += r.removed;
        report.updated += r.updated;
        report.added_dirs.extend(r.added_dirs);
        report.removed_dirs.extend(r.removed_dirs);
        report.skipped.extend(r.skipped);
        report.same_index &= r.same_index;
        report.elapsed += r.elapsed;
        report.unread = r.unread;
    }
    Some((snap, report))
}

/// The listing of `dir`; if it is gone, that of the nearest folder above it that is not
/// (its listing removes the folder). An unreadable folder is listed as empty, as the scan
/// records it.
fn listing(dir: &Path, seen: &mut HashSet<PathBuf>) -> Option<DirListing> {
    let mut d = dir.to_path_buf();
    loop {
        if !seen.insert(d.clone()) {
            return None;
        }
        match read_dir(&d) {
            Ok(l) => return Some(l),
            Err(e)
                if e.kind() == io::ErrorKind::NotFound
                    || e.kind() == io::ErrorKind::NotADirectory =>
            {
                d = d.parent()?.to_path_buf();
            }
            Err(_) => return Some(DirListing::empty(d)),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use everyfile_core::scan::{Progress, ScanOptions};
    use everyfile_core::{Snapshot, UpdateOptions, scan_and_build};

    use super::update;

    fn names(s: &Snapshot) -> Vec<String> {
        let mut v: Vec<String> = (0..s.index.len() as u32)
            .map(|id| s.index.full_path(id).display().to_string())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn dirty_folders_match_a_rescan() {
        let tmp = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tmp.path()).unwrap();
        fs::create_dir_all(root.join("a/b")).unwrap();
        fs::write(root.join("a/one.txt"), "1").unwrap();
        fs::write(root.join("a/b/two.txt"), "2").unwrap();
        let opts = ScanOptions {
            roots: vec![root.clone()],
            ..ScanOptions::default()
        };
        let progress = Arc::new(Progress::default());
        let (base, _, _) = scan_and_build(&opts, &progress).unwrap();

        // A new subtree, a removed folder, and a renamed file.
        fs::create_dir_all(root.join("a/new/deep")).unwrap();
        fs::write(root.join("a/new/deep/three.txt"), "3").unwrap();
        fs::remove_dir_all(root.join("a/b")).unwrap();
        fs::rename(root.join("a/one.txt"), root.join("a/uno.txt")).unwrap();

        // The removed folder itself is reported, as a watcher would.
        let (snap, report) = update(
            &base,
            vec![root.join("a/b"), root.join("a")],
            &UpdateOptions::from_scan_options(&opts),
        )
        .unwrap();
        assert!(report.unread.is_empty());
        let (fresh, _, _) = scan_and_build(&opts, &progress).unwrap();
        assert_eq!(names(&snap), names(&fresh));
    }
}
