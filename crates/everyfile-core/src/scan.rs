//! The parallel filesystem walk.
//!
//! Each directory is one task on a rayon pool. A task opens the directory by its full
//! path, reads it with raw `getdents64` into a per-thread buffer, and appends the
//! entries to that thread's own arenas, so no lock is ever contended and no `stat` call
//! is made: the entry type comes from `d_type`, exactly as `fd` does it. Subdirectories
//! become new tasks. When the pool drains, the per-thread arenas are concatenated and
//! the parent links (thread, local index) are rewritten to global ids.

use std::collections::HashSet;
use std::ffi::CStr;
use std::io;
use std::mem::MaybeUninit;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use rustix::fd::AsFd;
use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags, RawDir, StatxFlags};

use crate::index::{Kind, NONE, file_name_of};
use crate::mounts;

/// What to index.
#[derive(Clone, Debug)]
pub struct ScanOptions {
    /// Directories to index. Nested roots are folded into the outer one.
    pub roots: Vec<PathBuf>,
    /// Directories whose contents are skipped (the directory itself is still listed).
    pub exclude: Vec<PathBuf>,
    /// Skip pseudo, network, image and duplicate (bind) mounts; see [`mounts`].
    pub skip_special_mounts: bool,
    /// Worker threads; 0 means one per CPU.
    pub threads: usize,
    /// Run the walk at low CPU priority (nice 10), for rescans in the background.
    pub low_priority: bool,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            roots: vec![PathBuf::from("/")],
            exclude: default_excludes(),
            skip_special_mounts: true,
            threads: 0,
            low_priority: false,
        }
    }
}

/// Paths skipped by default: kernel pseudo-filesystems (also caught by mount type, but
/// containers do not always show them as mounts) and btrfs snapshot trees, which would
/// otherwise index the whole disk once per snapshot.
pub fn default_excludes() -> Vec<PathBuf> {
    ["/proc", "/sys", "/dev", "/.snapshots"]
        .iter()
        .map(PathBuf::from)
        .collect()
}

impl ScanOptions {
    /// A byte string that changes whenever the options would produce a different index;
    /// stored with a saved index so a configuration change forces a rescan.
    pub fn cache_key(&self) -> Vec<u8> {
        let mut key = Vec::new();
        for r in &self.roots {
            key.extend_from_slice(b"r:");
            key.extend_from_slice(r.as_os_str().as_bytes());
            key.push(0);
        }
        for e in &self.exclude {
            key.extend_from_slice(b"x:");
            key.extend_from_slice(e.as_os_str().as_bytes());
            key.push(0);
        }
        key.extend_from_slice(if self.skip_special_mounts {
            b"m:1"
        } else {
            b"m:0"
        });
        key
    }

    fn thread_count(&self) -> usize {
        match self.threads {
            0 => std::thread::available_parallelism().map_or(4, |n| n.get()),
            t => t,
        }
    }
}

/// Live counters a UI can poll while a scan runs, and a way to stop it.
#[derive(Default)]
pub struct Progress {
    pub entries: AtomicU64,
    pub cancel: AtomicBool,
}

#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    pub entries: usize,
    pub dirs: usize,
    /// Directories that could not be opened or read (usually permission denied).
    pub errors: u64,
    pub walk: Duration,
    pub merge: Duration,
}

/// The walk's output, before [`crate::Index::build`] derives the search structures.
pub struct RawTree {
    pub parent: Vec<u32>,
    pub name_off: Vec<u32>,
    pub kind: Vec<u8>,
    pub names: Vec<u8>,
    pub roots: Vec<RawRoot>,
}

pub struct RawRoot {
    pub id: u32,
    pub path: Vec<u8>,
}

/// Per-thread arenas. Parents are handles `(thread << 32) | local index` until the merge.
struct Local {
    parent: Vec<u64>,
    name_off: Vec<u32>,
    kind: Vec<u8>,
    names: Vec<u8>,
    buf: Vec<MaybeUninit<u8>>,
    errors: u64,
    dirs: usize,
}

impl Local {
    fn new() -> Local {
        Local {
            parent: Vec::new(),
            name_off: Vec::new(),
            kind: Vec::new(),
            names: Vec::new(),
            buf: vec![MaybeUninit::uninit(); 64 * 1024],
            errors: 0,
            dirs: 0,
        }
    }
}

const NO_HANDLE: u64 = u64::MAX;

struct Ctx<'a> {
    locals: Vec<Mutex<Local>>,
    excluded: HashSet<Vec<u8>>,
    progress: &'a Progress,
}

/// Walks the roots in `opts` and returns every entry found under them.
pub fn scan(opts: &ScanOptions, progress: &Progress) -> io::Result<(RawTree, ScanStats)> {
    let started = Instant::now();
    let threads = opts.thread_count();
    let roots = normalize_roots(&opts.roots);
    if roots.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "none of the roots is a readable directory",
        ));
    }

    let excluded = excluded_set(opts, &roots);

    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .thread_name(|i| format!("everyfile-scan-{i}"))
        .start_handler(lower_priority_if(opts.low_priority))
        .build()
        .map_err(io::Error::other)?;

    // Slot `threads` (outside the pool) holds the root entries themselves.
    let mut root_local = Local::new();
    for path in &roots {
        root_local.parent.push(NO_HANDLE);
        root_local.name_off.push(root_local.names.len() as u32);
        root_local.names.extend_from_slice(file_name_of(path));
        root_local.names.push(0);
        root_local.kind.push(Kind::Dir as u8);
        root_local.dirs += 1;
    }
    let mut locals: Vec<Mutex<Local>> = (0..threads).map(|_| Mutex::new(Local::new())).collect();
    locals.push(Mutex::new(root_local));
    let ctx = Ctx {
        locals,
        excluded,
        progress,
    };

    pool.scope(|s| {
        for (i, path) in roots.iter().enumerate() {
            let handle = ((threads as u64) << 32) | i as u64;
            let mut p = path.clone();
            p.push(0);
            let ctx = &ctx;
            s.spawn(move |s| visit(s, ctx, handle, p));
        }
    });
    if progress.cancel.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "scan cancelled"));
    }
    let walk = started.elapsed();

    let merge_started = Instant::now();
    let locals: Vec<Local> = ctx
        .locals
        .into_iter()
        .map(|m| m.into_inner().unwrap_or_else(|e| e.into_inner()))
        .collect();
    let mut ent_off = Vec::with_capacity(locals.len());
    let mut byte_off = Vec::with_capacity(locals.len());
    let (mut n, mut bytes) = (0usize, 0usize);
    for l in &locals {
        ent_off.push(n as u32);
        byte_off.push(bytes as u32);
        n += l.parent.len();
        bytes += l.names.len();
    }
    if n >= NONE as usize || bytes >= u32::MAX as usize {
        return Err(io::Error::other(
            "more than 4 billion entries or 4 GiB of names: too large for one index",
        ));
    }
    let mut tree = RawTree {
        parent: Vec::with_capacity(n),
        name_off: Vec::with_capacity(n + 1),
        kind: Vec::with_capacity(n),
        names: Vec::with_capacity(bytes),
        roots: Vec::new(),
    };
    let mut stats = ScanStats {
        entries: n,
        ..ScanStats::default()
    };
    for (w, l) in locals.iter().enumerate() {
        tree.parent.extend(l.parent.iter().map(|&h| {
            if h == NO_HANDLE {
                NONE
            } else {
                ent_off[(h >> 32) as usize] + h as u32
            }
        }));
        tree.name_off
            .extend(l.name_off.iter().map(|&o| o + byte_off[w]));
        tree.kind.extend_from_slice(&l.kind);
        tree.names.extend_from_slice(&l.names);
        stats.errors += l.errors;
        stats.dirs += l.dirs;
    }
    tree.name_off.push(bytes as u32);
    tree.roots = roots
        .into_iter()
        .enumerate()
        .map(|(i, path)| RawRoot {
            id: ent_off[threads] + i as u32,
            path,
        })
        .collect();
    stats.walk = walk;
    stats.merge = merge_started.elapsed();
    Ok((tree, stats))
}

fn visit<'s>(s: &rayon::Scope<'s>, ctx: &'s Ctx<'_>, dir: u64, path: Vec<u8>) {
    if ctx.progress.cancel.load(Ordering::Relaxed) {
        return;
    }
    let tid = rayon::current_thread_index().expect("scan tasks run on the scan pool");
    let Ok(cpath) = CStr::from_bytes_with_nul(&path) else {
        return;
    };
    let fd = rfs::open(
        cpath,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    );
    let mut guard = ctx.locals[tid].lock().unwrap_or_else(|e| e.into_inner());
    let Local {
        parent,
        name_off,
        kind,
        names,
        buf,
        errors,
        dirs,
    } = &mut *guard;
    let fd = match fd {
        Ok(fd) => fd,
        Err(_) => {
            *errors += 1;
            return;
        }
    };

    let base = &path[..path.len() - 1];
    let mut subdirs: Vec<(u64, Vec<u8>)> = Vec::new();
    let first = parent.len();
    let mut entries = RawDir::new(fd.as_fd(), buf);
    while let Some(entry) = entries.next() {
        let entry = match entry {
            Ok(e) => e,
            Err(_) => {
                *errors += 1;
                break;
            }
        };
        let name = entry.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        let k = match entry.file_type() {
            FileType::RegularFile => Kind::File,
            FileType::Directory => Kind::Dir,
            FileType::Symlink => Kind::Symlink,
            FileType::Unknown => kind_by_stat(fd.as_fd(), entry.file_name()),
            _ => Kind::Other,
        };
        let local = parent.len();
        parent.push(dir);
        name_off.push(names.len() as u32);
        names.extend_from_slice(name);
        names.push(0);
        kind.push(k as u8);
        if k == Kind::Dir {
            *dirs += 1;
            let mut child = Vec::with_capacity(base.len() + name.len() + 2);
            child.extend_from_slice(base);
            if !base.ends_with(b"/") {
                child.push(b'/');
            }
            child.extend_from_slice(name);
            if !ctx.excluded.is_empty() && ctx.excluded.contains(&child) {
                continue;
            }
            child.push(0);
            subdirs.push((((tid as u64) << 32) | local as u64, child));
        }
    }
    let found = parent.len() - first;
    drop(guard);
    ctx.progress
        .entries
        .fetch_add(found as u64, Ordering::Relaxed);
    for (handle, child) in subdirs {
        s.spawn(move |s| visit(s, ctx, handle, child));
    }
}

/// The directories whose contents a scan with `opts` skips: the configured excludes plus,
/// with `skip_special_mounts`, the skipped mount points (read from the mount table now).
/// Roots are never excluded. Incremental updates use the same set (TRD ENG-5), so a
/// re-read never indexes what a full scan would leave out.
pub fn excluded_paths(opts: &ScanOptions) -> HashSet<Vec<u8>> {
    excluded_set(opts, &normalize_roots(&opts.roots))
}

fn excluded_set(opts: &ScanOptions, roots: &[Vec<u8>]) -> HashSet<Vec<u8>> {
    let mut excluded: HashSet<Vec<u8>> = opts
        .exclude
        .iter()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect();
    if opts.skip_special_mounts
        && let Ok(table) = mounts::read_mounts()
    {
        excluded.extend(mounts::skipped_mount_points(&table));
    }
    // A root is always walked, even if it is itself a skipped mount.
    for r in roots {
        excluded.remove(r.as_slice());
    }
    excluded
}

/// A thread-start hook that renices the new thread to 10 when `low` is set.
/// On Linux, `setpriority(PRIO_PROCESS, 0, …)` applies to the calling thread only.
pub fn lower_priority_if(low: bool) -> impl Fn(usize) + Send + Sync + 'static {
    move |_| {
        if low {
            let _ = rustix::process::setpriority_process(None, 10);
        }
    }
}

/// For filesystems that do not fill in `d_type`.
fn kind_by_stat(dir: rustix::fd::BorrowedFd<'_>, name: &CStr) -> Kind {
    match rfs::statx(dir, name, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::TYPE) {
        Ok(st) => match FileType::from_raw_mode(st.stx_mode.into()) {
            FileType::RegularFile => Kind::File,
            FileType::Directory => Kind::Dir,
            FileType::Symlink => Kind::Symlink,
            _ => Kind::Other,
        },
        Err(_) => Kind::Other,
    }
}

/// Canonical, existing directories only, with roots inside other roots dropped.
fn normalize_roots(roots: &[PathBuf]) -> Vec<Vec<u8>> {
    let mut out: Vec<PathBuf> = roots
        .iter()
        .filter_map(|r| std::fs::canonicalize(r).ok())
        .filter(|r| r.is_dir())
        .collect();
    out.sort();
    out.dedup();
    let all = out.clone();
    out.retain(|r| !all.iter().any(|o| o != r && r.starts_with(o)));
    out.into_iter()
        .map(|p| p.as_os_str().as_bytes().to_vec())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_roots_collapse() {
        let r = normalize_roots(&[
            PathBuf::from("/usr"),
            PathBuf::from("/usr/lib"),
            PathBuf::from("/"),
        ]);
        assert_eq!(r, vec![b"/".to_vec()]);
    }
}
