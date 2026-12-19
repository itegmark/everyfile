//! Work that never runs on the UI thread (TRD ROB-1, 7.5): the index lifecycle, searches,
//! folder reads, free space and file watching. Each runs on threads the app owns and hands
//! its result back through a channel that a GPUI task awaits.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime};

use everyfile_core::config::Config;
use everyfile_core::scan::{Progress, ScanOptions, ScanStats, lower_priority_if};
use everyfile_core::{
    Highlight, Meta, Query, Scope, SearchOptions, Snapshot, Sort, scan_and_build, search_in, store,
};
use everyfile_fs::listing::{self, Entry};
use everyfile_fs::watch::{WatchError, Watcher};
use gpui_kit::*;

// ---------------------------------------------------------------------------------------
// The index
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub enum IndexState {
    /// Reading the saved index at startup.
    Loading,
    /// Walking the disk; the count of entries found so far is in `progress`.
    Scanning,
    /// Names are searchable; sizes and dates are still being read.
    Measuring,
    Ready,
    Failed(String),
}

#[derive(Clone, Debug, Default)]
pub struct ScanReport {
    pub entries: usize,
    pub folders: usize,
    pub errors: usize,
    pub walk: Duration,
    pub build: Duration,
    pub total: Duration,
    pub finished: Option<SystemTime>,
}

enum IndexEvent {
    Loaded(Snapshot),
    Scanned {
        snap: Snapshot,
        stats: ScanStats,
        build: Duration,
    },
    Complete {
        snap: Snapshot,
        total: Duration,
    },
    Failed(String),
    Idle,
    Live(crate::live::FromLive),
}

/// The one index of the process, shared by every window.
pub struct IndexHub {
    pub snapshot: Option<Snapshot>,
    pub state: IndexState,
    pub report: ScanReport,
    /// Problems reading `config.toml`; the defaults are used (TRD CFG-1, WIN-5).
    pub config_warning: Option<String>,
    pub config: Config,
    pub progress: Arc<Progress>,
    busy: Arc<AtomicBool>,
    opts: ScanOptions,
    key: Vec<u8>,
    path: PathBuf,
    tx: smol::channel::Sender<IndexEvent>,
    scan_pool: Arc<rayon::ThreadPool>,
    pub search_pool: Arc<rayon::ThreadPool>,
    last_scan_started: Option<Instant>,
    /// The live index (ENG-5): applies changed folders between scans.
    live: crate::live::Live,
    /// Counts the snapshots handed to the live index; its updates name the one they
    /// were made on, and those made on an older one are dropped.
    generation: u64,
    /// When the live index last changed the snapshot.
    pub live_at: Option<SystemTime>,
    /// The change service is connected: the whole index is kept current.
    pub watching: bool,
    _tasks: Vec<Task<()>>,
}

pub struct GlobalIndex(pub Entity<IndexHub>);
impl Global for GlobalIndex {}

impl IndexHub {
    pub fn start(use_cache: bool, cx: &mut App) -> Entity<IndexHub> {
        let (config, config_warning) = match Config::load() {
            Ok(c) => (c, None),
            Err(e) => (Config::default(), Some(e)),
        };
        let mut opts = config.scan_options();
        opts.low_priority = true;
        let (tx, rx) = smol::channel::unbounded();
        let scan_pool = rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("everyfile-index-{i}"))
            .start_handler(lower_priority_if(true))
            .build()
            .expect("could not start indexing threads");
        let search_pool = rayon::ThreadPoolBuilder::new()
            .thread_name(|i| format!("everyfile-search-{i}"))
            .build()
            .expect("could not start search threads");
        let every = config.rescan_every_mins;
        let live = {
            let tx = tx.clone();
            crate::live::Live::start(
                opts.clone(),
                store::default_path(),
                opts.cache_key(),
                move |m| {
                    let _ = tx.send_blocking(IndexEvent::Live(m));
                },
            )
        };
        let hub = cx.new(|cx| {
            let events = cx.spawn(async move |this, cx| {
                while let Ok(ev) = rx.recv().await {
                    if this
                        .update(cx, |hub: &mut IndexHub, cx| hub.apply(ev, cx))
                        .is_err()
                    {
                        break;
                    }
                }
            });
            let mut tasks = vec![events];
            if every > 0 {
                tasks.push(cx.spawn(async move |this, cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_secs(every * 60))
                            .await;
                        if this.update(cx, |hub, cx| hub.rescan(cx)).is_err() {
                            break;
                        }
                    }
                }));
            }
            IndexHub {
                snapshot: None,
                state: IndexState::Loading,
                report: ScanReport::default(),
                config_warning,
                key: opts.cache_key(),
                opts,
                config,
                progress: Arc::new(Progress::default()),
                busy: Arc::new(AtomicBool::new(false)),
                path: store::default_path(),
                tx,
                scan_pool: Arc::new(scan_pool),
                search_pool: Arc::new(search_pool),
                last_scan_started: None,
                live,
                generation: 0,
                live_at: None,
                watching: false,
                _tasks: tasks,
            }
        });
        hub.update(cx, |h, cx| h.spawn(use_cache, cx));
        cx.set_global(GlobalIndex(hub.clone()));
        hub
    }

    pub fn global(cx: &App) -> Entity<IndexHub> {
        cx.global::<GlobalIndex>().0.clone()
    }

    pub fn cache_path(&self) -> &Path {
        &self.path
    }

    /// Starts a rescan unless one is running (TRD IDX-4).
    pub fn rescan(&mut self, cx: &mut Context<Self>) {
        self.spawn(false, cx);
    }

    /// Rescans when the window gains focus and the index is older than configured.
    pub fn rescan_if_stale(&mut self, cx: &mut Context<Self>) {
        let after = self.config.rescan_on_focus_after_secs;
        if after == 0 {
            return;
        }
        let stale = self
            .last_scan_started
            .is_none_or(|t| t.elapsed() > Duration::from_secs(after));
        if stale {
            self.rescan(cx);
        }
    }

    fn spawn(&mut self, load_first: bool, cx: &mut Context<Self>) {
        if self.busy.swap(true, Ordering::AcqRel) {
            return;
        }
        self.last_scan_started = Some(Instant::now());
        self.live.send(crate::live::ToLive::ScanStarted);
        if self.snapshot.is_none() {
            self.state = if load_first {
                IndexState::Loading
            } else {
                IndexState::Scanning
            };
        }
        cx.notify();
        let job = (
            self.opts.clone(),
            self.key.clone(),
            self.path.clone(),
            self.tx.clone(),
            self.progress.clone(),
            self.busy.clone(),
            self.scan_pool.clone(),
        );
        std::thread::Builder::new()
            .name("everyfile-indexer".into())
            .spawn(move || {
                let (opts, key, path, tx, progress, busy, pool) = job;
                if load_first && let Ok(snap) = store::load(&path, &key) {
                    let _ = tx.send_blocking(IndexEvent::Loaded(snap));
                }
                let started = Instant::now();
                progress.entries.store(0, Ordering::Relaxed);
                progress.cancel.store(false, Ordering::Relaxed);
                match pool.install(|| scan_and_build(&opts, &progress)) {
                    Err(e) => {
                        let _ = tx.send_blocking(IndexEvent::Failed(e.to_string()));
                    }
                    Ok((snap, stats, build)) => {
                        let _ = tx.send_blocking(IndexEvent::Scanned {
                            snap: snap.clone(),
                            stats,
                            build,
                        });
                        if let Some(meta) =
                            pool.install(|| Meta::collect(&snap.index, &progress.cancel))
                        {
                            let full = Snapshot {
                                meta: Some(Arc::new(meta)),
                                ..snap
                            };
                            let _ = tx.send_blocking(IndexEvent::Complete {
                                snap: full.clone(),
                                total: started.elapsed(),
                            });
                            store::save_quietly(&path, &full, &key);
                        }
                    }
                }
                busy.store(false, Ordering::Release);
                let _ = tx.send_blocking(IndexEvent::Idle);
            })
            .expect("could not start the indexer thread");
    }

    fn apply(&mut self, ev: IndexEvent, cx: &mut Context<Self>) {
        let before = self.snapshot.as_ref().map(|s| Arc::as_ptr(&s.index));
        let before_meta = self.snapshot.as_ref().map(|s| s.meta.is_some());
        let from_scan = !matches!(ev, IndexEvent::Live(_));
        match ev {
            IndexEvent::Loaded(snap) => {
                self.state = if snap.meta.is_some() {
                    IndexState::Scanning
                } else {
                    IndexState::Measuring
                };
                self.snapshot = Some(snap);
            }
            IndexEvent::Scanned { snap, stats, build } => {
                self.report.entries = snap.index.len();
                self.report.folders = snap.index.dir_count();
                self.report.errors = stats.errors as usize;
                self.report.walk = stats.walk + stats.merge;
                self.report.build = build;
                // Keep sizes from the previous snapshot visible until the new ones are in:
                // swap only when there was nothing, or the old one also lacked sizes.
                if self.snapshot.as_ref().is_none_or(|s| s.meta.is_none()) {
                    self.snapshot = Some(snap);
                }
                self.state = IndexState::Measuring;
            }
            IndexEvent::Complete { snap, total } => {
                self.report.total = total;
                self.report.finished = Some(SystemTime::now());
                self.snapshot = Some(snap);
                self.state = IndexState::Ready;
            }
            IndexEvent::Failed(e) => {
                self.state = IndexState::Failed(e);
            }
            IndexEvent::Idle => {
                if matches!(self.state, IndexState::Scanning | IndexState::Measuring)
                    && self.snapshot.as_ref().is_some_and(|s| s.meta.is_some())
                {
                    self.state = IndexState::Ready;
                }
                self.live.send(crate::live::ToLive::ScanEnded);
            }
            IndexEvent::Live(crate::live::FromLive::Updated {
                snap,
                generation,
                report,
            }) => {
                if generation != self.generation {
                    return;
                }
                log::debug!(
                    "live index: +{} -{} ~{} in {:?}",
                    report.added,
                    report.removed,
                    report.updated,
                    report.elapsed
                );
                self.report.entries = snap.index.len();
                self.report.folders = snap.index.dir_count();
                self.snapshot = Some(snap);
                self.live_at = Some(SystemTime::now());
            }
            IndexEvent::Live(crate::live::FromLive::Lost) => self.rescan(cx),
            IndexEvent::Live(crate::live::FromLive::Watching(on)) => self.watching = on,
        }
        // A snapshot from a load or a scan becomes the live index's new base.
        let after = self.snapshot.as_ref().map(|s| Arc::as_ptr(&s.index));
        let after_meta = self.snapshot.as_ref().map(|s| s.meta.is_some());
        if from_scan
            && (after != before || after_meta != before_meta)
            && let Some(snap) = &self.snapshot
        {
            self.generation += 1;
            self.live.send(crate::live::ToLive::Base {
                snap: snap.clone(),
                generation: self.generation,
            });
        }
        cx.notify();
    }

    /// Folders whose contents changed (the app's own operations, open folders): the live
    /// index reads them again.
    pub fn touched(&self, dirs: impl IntoIterator<Item = PathBuf>) {
        let dirs: Vec<PathBuf> = dirs.into_iter().collect();
        if !dirs.is_empty() {
            self.live.send(crate::live::ToLive::Dirty(dirs));
        }
    }

    /// Stops a running scan (on quit).
    pub fn cancel(&self) {
        self.progress.cancel.store(true, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------------------
// Searches
// ---------------------------------------------------------------------------------------

pub struct Found {
    pub snap: Snapshot,
    pub ids: Vec<u32>,
    pub highlights: Vec<Highlight>,
    pub elapsed: Duration,
}

/// Runs a search on the search pool. `Ok(None)` means it was cancelled by a newer one.
pub fn search(
    pool: &rayon::ThreadPool,
    snap: Snapshot,
    text: String,
    opts: SearchOptions,
    sort: Sort,
    scope: Scope,
    cancel: Arc<AtomicBool>,
) -> smol::channel::Receiver<Result<Option<Found>, String>> {
    let (tx, rx) = smol::channel::bounded(1);
    pool.spawn(move || {
        let started = Instant::now();
        let out = match Query::parse(&text, opts) {
            Err(e) => Err(e),
            Ok(q) => {
                match search_in(&snap.index, snap.meta.as_deref(), &q, sort, &scope, &cancel) {
                    Err(_) => Ok(None),
                    Ok(ids) => Ok(Some(Found {
                        snap,
                        ids,
                        highlights: q.highlights().to_vec(),
                        elapsed: started.elapsed(),
                    })),
                }
            }
        };
        let _ = tx.send_blocking(out);
    });
    rx
}

// ---------------------------------------------------------------------------------------
// Folder reads
// ---------------------------------------------------------------------------------------

pub enum ListingMsg {
    /// Names and types; metadata follows.
    Names(Vec<Entry>),
    /// Everything, with the folder's resolved path (for the index, TRD NAV-11).
    Full {
        entries: Vec<Entry>,
        resolved: Option<PathBuf>,
    },
    Failed(String),
}

/// Reads `dir` on a thread of its own. A thread stuck in a dead mount is abandoned, never
/// joined (TRD ROB-6); `cancel` makes a slow read stop early.
pub fn read_folder(dir: PathBuf, cancel: Arc<AtomicBool>) -> smol::channel::Receiver<ListingMsg> {
    let (tx, rx) = smol::channel::unbounded();
    let _ = std::thread::Builder::new()
        .name("everyfile-list".into())
        .spawn(move || {
            let mut entries = match listing::read_names(&dir, &cancel) {
                Ok(Ok(e)) => e,
                Ok(Err(_)) => return,
                Err(e) => {
                    let _ = tx.send_blocking(ListingMsg::Failed(describe_io(&e)));
                    return;
                }
            };
            // Small folders arrive whole; big ones show their names first (TRD LST-6).
            if entries.len() > 2000 {
                let _ = tx.send_blocking(ListingMsg::Names(entries.clone()));
            }
            if listing::fill_metadata(&dir, &mut entries, &cancel).is_err()
                || cancel.load(Ordering::Relaxed)
            {
                return;
            }
            let resolved = std::fs::canonicalize(&dir).ok();
            let _ = tx.send_blocking(ListingMsg::Full { entries, resolved });
        });
    rx
}

/// Subfolders of `dir`, sorted, for the tree and for address completion.
pub fn read_subfolders(
    dir: PathBuf,
    show_hidden: bool,
) -> smol::channel::Receiver<Option<Vec<(String, PathBuf)>>> {
    let (tx, rx) = smol::channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("everyfile-tree".into())
        .spawn(move || {
            let out = listing::list(&dir).ok().map(|entries| {
                let mut dirs: Vec<&Entry> = entries
                    .iter()
                    .filter(|e| e.is_dir_like() && (show_hidden || !e.is_hidden()))
                    .collect();
                dirs.sort_by(|a, b| everyfile_fs::natural::compare(&a.name, &b.name));
                dirs.into_iter()
                    .map(|e| {
                        (
                            everyfile_fs::lossy(&e.name),
                            dir.join(everyfile_fs::path_from_bytes(&e.name)),
                        )
                    })
                    .collect()
            });
            let _ = tx.send_blocking(out);
        });
    rx
}

/// Free and total space of the volume holding `path`, off the UI thread.
pub fn free_space(path: PathBuf) -> smol::channel::Receiver<Option<(u64, u64)>> {
    let (tx, rx) = smol::channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("everyfile-statvfs".into())
        .spawn(move || {
            let _ = tx.send_blocking(everyfile_fs::devices::space(&path).ok());
        });
    rx
}

/// Whether `path` is a folder, checked off the UI thread (address bar, TRD ADR-3).
pub fn probe(path: PathBuf) -> smol::channel::Receiver<Probe> {
    let (tx, rx) = smol::channel::bounded(1);
    let _ = std::thread::Builder::new()
        .name("everyfile-probe".into())
        .spawn(move || {
            let p = match std::fs::metadata(&path) {
                Ok(m) if m.is_dir() => Probe::Folder,
                Ok(_) => Probe::File,
                Err(e) => Probe::Missing(describe_io(&e)),
            };
            let _ = tx.send_blocking(p);
        });
    rx
}

pub enum Probe {
    Folder,
    File,
    Missing(String),
}

pub fn describe_io(e: &std::io::Error) -> String {
    match e.kind() {
        std::io::ErrorKind::PermissionDenied => {
            "You do not have permission to open this folder.".into()
        }
        std::io::ErrorKind::NotFound => "This location does not exist.".into(),
        std::io::ErrorKind::NotADirectory => "This is not a folder.".into(),
        _ => format!("This folder cannot be opened: {e}."),
    }
}

// ---------------------------------------------------------------------------------------
// Watching
// ---------------------------------------------------------------------------------------

/// Folders that changed on disk.
pub struct DirsChanged(pub Vec<PathBuf>);

pub struct WatchHub {
    watcher: Option<Watcher>,
    /// The watch limit was reached; views fall back to refresh on focus (TRD 7.4).
    pub limited: bool,
    _task: Task<()>,
}

impl EventEmitter<DirsChanged> for WatchHub {}

pub struct GlobalWatch(pub Entity<WatchHub>);
impl Global for GlobalWatch {}

impl WatchHub {
    pub fn start(cx: &mut App) -> Entity<WatchHub> {
        let (tx, rx) = smol::channel::unbounded::<Vec<PathBuf>>();
        let watcher = Watcher::start(move |dirs| {
            let _ = tx.send_blocking(dirs);
        })
        .ok();
        let hub = cx.new(|cx| WatchHub {
            watcher,
            limited: false,
            _task: cx.spawn(async move |this, cx| {
                while let Ok(dirs) = rx.recv().await {
                    let alive = this.update(cx, |_, cx| {
                        // Open folders that changed are read into the index too (ENG-5).
                        if let Some(g) = cx.try_global::<GlobalIndex>() {
                            g.0.read(cx).touched(dirs.iter().cloned());
                        }
                        cx.emit(DirsChanged(dirs))
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }),
        });
        cx.set_global(GlobalWatch(hub.clone()));
        hub
    }

    pub fn global(cx: &App) -> Entity<WatchHub> {
        cx.global::<GlobalWatch>().0.clone()
    }

    pub fn watch(&mut self, dir: &Path) {
        if let Some(w) = &self.watcher
            && let Err(WatchError::LimitReached) = w.watch(dir)
        {
            self.limited = true;
        }
    }

    pub fn unwatch(&mut self, dir: &Path) {
        if let Some(w) = &self.watcher {
            w.unwatch(dir);
        }
    }
}

// ---------------------------------------------------------------------------------------
// For file operations (TRD 5.8, 5.9, 5.12)
// ---------------------------------------------------------------------------------------

/// The Trash view's rows: every trashed item with its metadata (TRD TRS-2).
pub fn read_trash(
    cfg: Arc<everyfile_fs::trash::TrashCfg>,
) -> smol::channel::Receiver<Vec<crate::model::rows::TrashRow>> {
    use everyfile_fs::listing::{Kind, Target};
    let (tx, rx) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        let rows = everyfile_fs::trash::list(&cfg)
            .into_iter()
            .map(|item| {
                let path = item.file_path();
                let meta = listing::stat_path(&path).ok();
                let kind = match meta.as_ref().map(|m| m.mode & 0o170000) {
                    Some(0o040000) => Kind::Dir,
                    Some(0o120000) => Kind::Link {
                        target: std::fs::metadata(&path).ok().map(|m| {
                            if m.is_dir() {
                                Target::Dir
                            } else {
                                Target::File
                            }
                        }),
                    },
                    Some(0o100000) | None => Kind::File,
                    _ => Kind::Special,
                };
                let name = item
                    .original
                    .file_name()
                    .map(|n| everyfile_fs::path_bytes(Path::new(n)).to_vec())
                    .unwrap_or_else(|| item.name.clone());
                crate::model::rows::TrashRow {
                    item,
                    entry: Entry {
                        name: name.into(),
                        kind,
                        meta,
                    },
                }
            })
            .collect();
        let _ = tx.send_blocking(rows);
    });
    rx
}

/// Whether every source is on the same file system as `dest` (drag and drop's default
/// action, TRD DND-5).
pub fn same_device(sources: Vec<PathBuf>, dest: PathBuf) -> smol::channel::Receiver<bool> {
    use std::os::unix::fs::MetadataExt;
    let (tx, rx) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        let same = std::fs::metadata(&dest).is_ok_and(|d| {
            sources
                .iter()
                .all(|s| std::fs::symlink_metadata(s).is_ok_and(|m| m.dev() == d.dev()))
        });
        let _ = tx.send_blocking(same);
    });
    rx
}

/// The files in the XDG Templates folder, for New ▸ (TRD CTX-3).
pub fn read_templates() -> smol::channel::Receiver<Vec<PathBuf>> {
    let (tx, rx) = smol::channel::bounded(1);
    std::thread::spawn(move || {
        let mut v: Vec<PathBuf> = everyfile_fs::places::templates_dir()
            .and_then(|d| std::fs::read_dir(d).ok())
            .map(|rd| {
                rd.flatten()
                    .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
                    .map(|e| e.path())
                    .filter(|p| {
                        !p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with('.'))
                    })
                    .collect()
            })
            .unwrap_or_default();
        v.sort();
        let _ = tx.send_blocking(v);
    });
    rx
}
