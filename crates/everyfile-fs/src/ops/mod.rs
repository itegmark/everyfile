//! File operations (TRD 5.8): copy, move, link, rename, new folder or file, trash, delete,
//! restore from trash, and undo of all of these.
//!
//! A [`Job`] runs on a thread the caller owns, through [`run`]. It reports progress in a
//! shared [`Progress`], obeys a shared [`Control`] (pause, cancel; checked between files and
//! between chunks), and asks the user through a callback that blocks the job until it is
//! answered: name conflicts (OPS-4), errors (OPS-5), low space (OPS-3), items that cannot be
//! trashed (OPS-15, TRS-4). Other jobs keep running meanwhile. The [`Outcome`] carries a
//! [`Record`] that [`History`] keeps for undo and redo (OPS-13); each step stores a
//! [`Stamp`] of its item when the job finished, so undo refuses to touch anything that has
//! changed since (OPS-14).

mod archive;
pub mod names;
mod runner;
pub mod sys;

use std::collections::HashSet;
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;

pub use names::Limits;
pub use sys::Stamp;

use crate::trash::{self, TrashCfg, TrashError, TrashItem};

// ---------------------------------------------------------------------------------------
// What a job is, what it asks, what it leaves behind
// ---------------------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub enum Job {
    Copy {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Move {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    /// Symbolic links to the sources, made in `dest` (Ctrl+Shift drag, DND-5).
    Link {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Rename {
        path: PathBuf,
        name: Vec<u8>,
    },
    NewFolder {
        dir: PathBuf,
        name: Vec<u8>,
    },
    /// An empty file, or a copy of a template (CTX-3).
    NewFile {
        dir: PathBuf,
        name: Vec<u8>,
        template: Option<PathBuf>,
    },
    Trash {
        items: Vec<PathBuf>,
    },
    /// Permanent deletion; the caller has confirmed it (SAFE-1).
    Delete {
        items: Vec<PathBuf>,
    },
    Restore {
        items: Vec<TrashItem>,
    },
    /// Deletes trashed items for good (Delete permanently or Empty trash in the Trash view).
    Erase {
        items: Vec<TrashItem>,
    },
    /// Reverses a record. Its outcome's record reverses the reversal (redo).
    Undo {
        record: Record,
    },
    /// Packs `sources` into the new archive `dest`, which must not exist (OPS-18).
    Compress {
        sources: Vec<PathBuf>,
        dest: PathBuf,
        format: CompressFormat,
    },
    /// Unpacks `archive` into `dir` (Extract here), or into the new folder `dir/name`
    /// (Extract to "name"/), safely (OPS-18, OPS-21, CTX-4).
    Extract {
        archive: PathBuf,
        dir: PathBuf,
        new_folder: Option<Vec<u8>>,
    },
}

pub use everyfile_archive::CompressFormat;

fn count_label(n: usize) -> String {
    if n == 1 {
        "1 item".into()
    } else {
        format!("{n} items")
    }
}

fn short(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| p.display().to_string())
}

impl Job {
    /// One line for the progress panel and notifications.
    pub fn describe(&self) -> String {
        match self {
            Job::Copy { sources, dest } => format!("Copying {} to {}", what(sources), short(dest)),
            Job::Move { sources, dest } => format!("Moving {} to {}", what(sources), short(dest)),
            Job::Link { sources, dest } => format!("Linking {} in {}", what(sources), short(dest)),
            Job::Rename { path, name } => format!(
                "Renaming {} to {}",
                short(path),
                String::from_utf8_lossy(name)
            ),
            Job::NewFolder { name, .. } | Job::NewFile { name, .. } => {
                format!("Creating {}", String::from_utf8_lossy(name))
            }
            Job::Trash { items } => format!("Moving {} to the trash", what(items)),
            Job::Delete { items } => format!("Deleting {}", what(items)),
            Job::Restore { items } => format!("Restoring {}", count_label(items.len())),
            Job::Erase { items } => format!("Deleting {} from the trash", count_label(items.len())),
            Job::Undo { record } => format!("Undoing: {}", record.label),
            Job::Compress { sources, dest, .. } => {
                format!("Compressing {} into {}", what(sources), short(dest))
            }
            Job::Extract { archive, .. } => format!("Extracting {}", short(archive)),
        }
    }

    /// The label its record gets (what Undo names).
    fn label(&self) -> String {
        match self {
            Job::Copy { sources, .. } => format!("Copy of {}", what(sources)),
            Job::Move { sources, .. } => format!("Move of {}", what(sources)),
            Job::Link { sources, .. } => format!("Link to {}", what(sources)),
            Job::Rename { path, .. } => format!("Rename of {}", short(path)),
            Job::NewFolder { name, .. } => format!("New folder {}", String::from_utf8_lossy(name)),
            Job::NewFile { name, .. } => format!("New file {}", String::from_utf8_lossy(name)),
            Job::Trash { items } => format!("Delete of {}", what(items)),
            Job::Delete { items } => format!("Permanent delete of {}", what(items)),
            Job::Restore { items } => format!("Restore of {}", count_label(items.len())),
            Job::Erase { items } => format!("Erase of {}", count_label(items.len())),
            Job::Undo { record } => record.label.clone(),
            Job::Compress { dest, .. } => format!("Compress into {}", short(dest)),
            Job::Extract { archive, .. } => format!("Extract of {}", short(archive)),
        }
    }

    /// Every path the job reads or writes at its top level: an eject waits for jobs that
    /// touch the drive (DEV-4).
    pub fn paths(&self) -> Vec<PathBuf> {
        match self {
            Job::Copy { sources, dest }
            | Job::Move { sources, dest }
            | Job::Link { sources, dest } => sources.iter().chain([dest]).cloned().collect(),
            Job::Rename { path, .. } => vec![path.clone()],
            Job::NewFolder { dir, .. } | Job::NewFile { dir, .. } => vec![dir.clone()],
            Job::Trash { items } | Job::Delete { items } => items.clone(),
            Job::Restore { items } | Job::Erase { items } => items
                .iter()
                .flat_map(|i| [i.file_path(), i.original.clone()])
                .collect(),
            Job::Undo { record } => record.steps.iter().filter_map(|s| s.result()).collect(),
            Job::Compress { sources, dest, .. } => sources.iter().chain([dest]).cloned().collect(),
            Job::Extract { archive, dir, .. } => vec![archive.clone(), dir.clone()],
        }
    }

    /// The folder it writes into, if one.
    pub fn dest(&self) -> Option<&Path> {
        match self {
            Job::Copy { dest, .. } | Job::Move { dest, .. } | Job::Link { dest, .. } => Some(dest),
            Job::NewFolder { dir, .. } | Job::NewFile { dir, .. } => Some(dir),
            Job::Extract { dir, .. } => Some(dir),
            Job::Compress { dest, .. } => dest.parent(),
            _ => None,
        }
    }
}

fn what(paths: &[PathBuf]) -> String {
    match paths {
        [one] => format!("\"{}\"", short(one)),
        _ => count_label(paths.len()),
    }
}

/// Size and date of one side of a conflict.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Brief {
    pub is_dir: bool,
    pub size: u64,
    pub modified: i64,
}

impl Brief {
    fn of(st: &rustix::fs::Stat) -> Brief {
        Brief {
            is_dir: sys::is_dir(st),
            size: st.st_size as u64,
            modified: st.st_mtime,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ErrorClass {
    Permission,
    NoSpace,
    /// The source disappeared.
    Vanished,
    NameTooLong,
    ReadError,
    Exists,
    /// A name or size the destination cannot store (OPS-20).
    NotAllowed,
    Other,
}

fn classify(e: &io::Error) -> ErrorClass {
    match e.raw_os_error().map(Errno::from_raw_os_error) {
        Some(Errno::ACCESS | Errno::PERM | Errno::ROFS) => ErrorClass::Permission,
        Some(Errno::NOSPC | Errno::DQUOT | Errno::FBIG) => ErrorClass::NoSpace,
        Some(Errno::NOENT) => ErrorClass::Vanished,
        Some(Errno::NAMETOOLONG) => ErrorClass::NameTooLong,
        Some(Errno::IO) => ErrorClass::ReadError,
        Some(Errno::EXIST) => ErrorClass::Exists,
        _ if e.kind() == io::ErrorKind::UnexpectedEof => ErrorClass::ReadError,
        _ => ErrorClass::Other,
    }
}

/// A plain sentence for an error.
pub fn describe(e: &io::Error) -> String {
    match e.raw_os_error().map(Errno::from_raw_os_error) {
        Some(Errno::ACCESS | Errno::PERM) => "Permission denied.".into(),
        Some(Errno::ROFS) => "The drive is read-only.".into(),
        Some(Errno::NOSPC | Errno::DQUOT) => "There is not enough free space.".into(),
        Some(Errno::FBIG) => "The file is too large for this drive.".into(),
        Some(Errno::NOENT) => "It no longer exists.".into(),
        Some(Errno::NAMETOOLONG) => "The name or path is too long.".into(),
        Some(Errno::IO) => "A read or write error occurred (the drive may be failing).".into(),
        Some(Errno::EXIST) => "An item with this name already exists.".into(),
        Some(Errno::NOTEMPTY) => "The folder is not empty.".into(),
        Some(Errno::BUSY) => "It is in use.".into(),
        Some(Errno::INVAL) => "The operation is not possible here.".into(),
        Some(Errno::XDEV) => "It is on a different drive.".into(),
        _ => {
            let s = e.to_string();
            match s.find(" (os error") {
                Some(i) => format!("{}.", &s[..i]),
                None => s,
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Question {
    /// OPS-4. `replace_allowed` is false when one side is a folder and the other is not.
    Conflict {
        source: PathBuf,
        dest: PathBuf,
        source_info: Brief,
        dest_info: Brief,
        replace_allowed: bool,
    },
    /// OPS-5.
    Error {
        path: PathBuf,
        action: &'static str,
        message: String,
        class: ErrorClass,
    },
    /// OPS-3: the rest of the job needs more space than the destination has.
    NoSpace {
        dest: PathBuf,
        needed: u64,
        free: u64,
    },
    /// OPS-15, TRS-4: these cannot go to the trash; delete them permanently instead?
    CannotTrash { paths: Vec<PathBuf>, reason: String },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Replace,
    Skip,
    KeepBoth,
    Retry,
    /// Skip this error and every later error of its class in this job.
    SkipAll,
    Cancel,
    /// Go on despite low space.
    Continue,
    /// For [`Question::CannotTrash`].
    DeletePermanently,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reply {
    pub answer: Answer,
    /// "Do this for all conflicts in this job".
    pub for_all: bool,
}

impl From<Answer> for Reply {
    fn from(answer: Answer) -> Reply {
        Reply {
            answer,
            for_all: false,
        }
    }
}

/// Counters the progress panel reads (OPS-2). Totals grow while the background count runs
/// (OPS-3).
#[derive(Debug, Default)]
pub struct Progress {
    pub items_done: AtomicU64,
    pub items_total: AtomicU64,
    pub bytes_done: AtomicU64,
    pub bytes_total: AtomicU64,
    /// The background count has finished.
    pub counted: AtomicBool,
    current: Mutex<PathBuf>,
}

impl Progress {
    pub fn current(&self) -> PathBuf {
        self.current.lock().map(|p| p.clone()).unwrap_or_default()
    }

    fn set_current(&self, p: &Path) {
        if let Ok(mut c) = self.current.lock() {
            p.clone_into(&mut c);
        }
    }

    fn item(&self) {
        self.items_done.fetch_add(1, Ordering::Relaxed);
    }
}

/// Pause and cancel, set from the UI.
#[derive(Debug, Default)]
pub struct Control {
    cancel: AtomicBool,
    paused: Mutex<bool>,
    cv: Condvar,
}

impl Control {
    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Ok(mut p) = self.paused.lock() {
            *p = false;
        }
        self.cv.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }

    pub fn set_paused(&self, paused: bool) {
        if let Ok(mut p) = self.paused.lock() {
            *p = paused;
        }
        self.cv.notify_all();
    }

    pub fn is_paused(&self) -> bool {
        self.paused.lock().map(|p| *p).unwrap_or(false)
    }

    /// Waits while paused. False when the job is cancelled.
    pub fn proceed(&self) -> bool {
        let Ok(mut p) = self.paused.lock() else {
            return !self.is_cancelled();
        };
        while *p && !self.is_cancelled() {
            p = match self.cv.wait(p) {
                Ok(p) => p,
                Err(_) => break,
            };
        }
        !self.is_cancelled()
    }
}

/// One undoable change. Each kind's undo is the next or previous kind, so undoing an undo
/// is a redo.
#[derive(Clone, Debug)]
pub enum Step {
    /// Moved or renamed; undo moves it back.
    Moved {
        from: PathBuf,
        to: PathBuf,
        stamp: Option<Stamp>,
    },
    /// Made by copying; undo deletes the copy (after the caller confirms, OPS-13).
    Copied {
        from: PathBuf,
        to: PathBuf,
        stamp: Option<Stamp>,
    },
    /// A copy that undo deleted; redo copies again.
    Uncopied {
        from: PathBuf,
        to: PathBuf,
    },
    /// A new empty folder or file; undo removes it (a folder only while empty).
    Created {
        path: PathBuf,
        dir: bool,
        stamp: Option<Stamp>,
    },
    /// Removed by undo, or an emptied folder removed after a merge; undo makes it again.
    Uncreated {
        path: PathBuf,
        dir: bool,
    },
    /// Undo restores it.
    Trashed {
        item: TrashItem,
        stamp: Option<Stamp>,
    },
    /// Undo trashes it again.
    Restored {
        path: PathBuf,
        stamp: Option<Stamp>,
    },
    Linked {
        path: PathBuf,
        target: PathBuf,
        stamp: Option<Stamp>,
    },
    Unlinked {
        path: PathBuf,
        target: PathBuf,
    },
    /// A folder made by extracting `archive`; undo deletes it, like a copy.
    Extracted {
        archive: PathBuf,
        to: PathBuf,
        stamp: Option<Stamp>,
    },
    /// An extraction that undo deleted; redo extracts again.
    Unextracted {
        archive: PathBuf,
        to: PathBuf,
    },
    /// An archive made from `sources`; undo deletes it.
    Compressed {
        sources: Vec<PathBuf>,
        to: PathBuf,
        format: CompressFormat,
        stamp: Option<Stamp>,
    },
    /// An archive that undo deleted; redo makes it again.
    Uncompressed {
        sources: Vec<PathBuf>,
        to: PathBuf,
        format: CompressFormat,
    },
}

impl Step {
    /// The item this step left in place, which undo will act on.
    fn result(&self) -> Option<PathBuf> {
        match self {
            Step::Moved { to, .. }
            | Step::Copied { to, .. }
            | Step::Extracted { to, .. }
            | Step::Compressed { to, .. } => Some(to.clone()),
            Step::Created { path, .. }
            | Step::Restored { path, .. }
            | Step::Linked { path, .. } => Some(path.clone()),
            Step::Trashed { item, .. } => Some(item.file_path()),
            _ => None,
        }
    }

    fn stamp(&self) -> Option<Stamp> {
        match self {
            Step::Moved { stamp, .. }
            | Step::Copied { stamp, .. }
            | Step::Created { stamp, .. }
            | Step::Trashed { stamp, .. }
            | Step::Restored { stamp, .. }
            | Step::Linked { stamp, .. }
            | Step::Extracted { stamp, .. }
            | Step::Compressed { stamp, .. } => *stamp,
            _ => None,
        }
    }

    fn set_stamp(&mut self, s: Option<Stamp>) {
        match self {
            Step::Moved { stamp, .. }
            | Step::Copied { stamp, .. }
            | Step::Created { stamp, .. }
            | Step::Trashed { stamp, .. }
            | Step::Restored { stamp, .. }
            | Step::Linked { stamp, .. }
            | Step::Extracted { stamp, .. }
            | Step::Compressed { stamp, .. } => *stamp = s,
            _ => {}
        }
    }

    /// The path shown to the user for this step.
    fn shown(&self) -> PathBuf {
        match self {
            Step::Trashed { item, .. } => item.original.clone(),
            Step::Uncopied { to, .. }
            | Step::Unextracted { to, .. }
            | Step::Uncompressed { to, .. } => to.clone(),
            Step::Uncreated { path, .. } | Step::Unlinked { path, .. } => path.clone(),
            s => s.result().unwrap_or_default(),
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Record {
    pub label: String,
    pub steps: Vec<Step>,
    /// When the operation ended (seconds, nanoseconds): undo keeps a copied folder if
    /// anything inside it changed later (OPS-13).
    pub ended: Option<(i64, i64)>,
}

impl Record {
    /// How many copies undo would delete (named in its confirmation, OPS-13).
    pub fn copies(&self) -> usize {
        self.steps
            .iter()
            .filter(|s| matches!(s, Step::Copied { .. } | Step::Extracted { .. }))
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.steps.is_empty()
    }
}

#[derive(Debug, Default)]
pub struct Outcome {
    pub record: Record,
    /// Things reported once at the end (special files skipped, attributes not kept).
    pub warnings: Vec<String>,
    pub cancelled: bool,
    /// The job did nothing, for this reason (OPS-12, OPS-14).
    pub refused: Option<String>,
    /// The items to select afterwards (OPS-17).
    pub results: Vec<PathBuf>,
    /// Folders whose contents changed.
    pub dirs: Vec<PathBuf>,
    /// An undo or redo that stopped part way: the steps it did not reach, which stay in the
    /// history (OPS-13). The caller puts them back with [`History::unfinished`].
    pub remaining: Option<Record>,
}

/// Undo and redo for the whole app (OPS-13): at least 50 steps, for the session.
#[derive(Debug, Default)]
pub struct History {
    undo: Vec<Record>,
    redo: Vec<Record>,
}

pub const HISTORY_LIMIT: usize = 100;

impl History {
    /// A finished operation. Clears redo, as every editor does.
    pub fn push(&mut self, r: Record) {
        if r.is_empty() {
            return;
        }
        self.redo.clear();
        self.undo.push(r);
        if self.undo.len() > HISTORY_LIMIT {
            self.undo.remove(0);
        }
    }

    pub fn peek_undo(&self) -> Option<&Record> {
        self.undo.last()
    }

    pub fn peek_redo(&self) -> Option<&Record> {
        self.redo.last()
    }

    pub fn take_undo(&mut self) -> Option<Record> {
        self.undo.pop()
    }

    pub fn take_redo(&mut self) -> Option<Record> {
        self.redo.pop()
    }

    /// The record an undo job produced (what redo will reverse).
    pub fn undone(&mut self, r: Record) {
        if !r.is_empty() {
            self.redo.push(r);
        }
    }

    /// The part of an undo (`redo` false) or redo (`redo` true) that was not reached: it
    /// goes back where it came from, so it can still be undone or redone.
    pub fn unfinished(&mut self, r: Record, redo: bool) {
        if !r.is_empty() {
            if redo {
                self.redo.push(r);
            } else {
                self.undo.push(r);
            }
        }
    }

    /// The record a redo job produced.
    pub fn redone(&mut self, r: Record) {
        if !r.is_empty() {
            self.undo.push(r);
        }
    }
}

// ---------------------------------------------------------------------------------------
// Running a job
// ---------------------------------------------------------------------------------------

/// The job stops (Cancel, or the control was cancelled).
#[derive(Debug)]
struct Stop;

type Res<T> = Result<T, Stop>;

enum Next {
    Retry,
    Skip,
}

enum Decision {
    Fresh(Vec<u8>),
    Merge,
    Replace,
    Skip,
}

#[derive(Debug, PartialEq, Eq)]
enum Placed {
    /// Completely there (for a move: the source is gone).
    Done(PathBuf),
    /// Partly there: some content was skipped, so (for a move) the source remains.
    Partial(PathBuf),
    Skipped,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Way {
    Copy,
    /// A move across file systems: copy, flush, then delete the source (OPS-11).
    MoveAcross,
}

/// How many moved sources wait at most before their folder is flushed and they are deleted.
const FLUSH_BATCH: usize = 64;

/// Sources of a cross-file-system move waiting for their folder's flush before deletion.
struct Pending {
    name: CString,
    from: PathBuf,
    to: PathBuf,
    /// The source as copied; it is deleted only if still the same (OPS-11).
    ident: sys::Ident,
}

struct Runner<'a> {
    progress: &'a Progress,
    control: &'a Control,
    ask: &'a (dyn Fn(Question) -> Reply + Sync),
    trash: &'a TrashCfg,
    conflict_all: Option<Answer>,
    skip_classes: HashSet<ErrorClass>,
    steps: Vec<Step>,
    warnings: Vec<String>,
    warned: HashSet<&'static str>,
    limits: Limits,
    space_dest: Option<PathBuf>,
    space_checked: bool,
}

/// Runs a job to its end, on the caller's thread.
pub fn run(
    job: Job,
    progress: &Progress,
    control: &Control,
    ask: &(dyn Fn(Question) -> Reply + Sync),
    trash: &TrashCfg,
) -> Outcome {
    let label = job.label();
    let mut r = Runner {
        progress,
        control,
        ask,
        trash,
        conflict_all: None,
        skip_classes: HashSet::new(),
        steps: Vec::new(),
        warnings: Vec::new(),
        warned: HashSet::new(),
        limits: Limits::None,
        space_dest: None,
        space_checked: false,
    };
    let mut out = Outcome::default();
    let stop_count = AtomicBool::new(false);
    let result = std::thread::scope(|s| {
        if let Some(plan) = count_plan(&job) {
            let (progress, stop) = (progress, &stop_count);
            std::thread::Builder::new()
                .name("everyfile-count".into())
                .spawn_scoped(s, move || count(plan, progress, stop))
                .ok();
        } else {
            let n = match &job {
                Job::Trash { items } | Job::Delete { items } => items.len(),
                Job::Restore { items } | Job::Erase { items } => items.len(),
                Job::Undo { record } => record.steps.len(),
                _ => 1,
            };
            progress.items_total.store(n as u64, Ordering::Relaxed);
            progress.counted.store(true, Ordering::Relaxed);
        }
        let res = r.job(job, &mut out);
        stop_count.store(true, Ordering::Relaxed);
        res
    });
    if result.is_err() {
        out.cancelled = true;
    }
    // A job that ends before its count does: the totals are what was done.
    if !progress.counted.load(Ordering::Relaxed) {
        for (total, done) in [
            (&progress.items_total, &progress.items_done),
            (&progress.bytes_total, &progress.bytes_done),
        ] {
            total.fetch_max(done.load(Ordering::Relaxed), Ordering::Relaxed);
        }
        progress.counted.store(true, Ordering::Relaxed);
    }
    for st in r.steps.iter_mut() {
        let s = st.result().and_then(|p| Stamp::read(&p).ok());
        st.set_stamp(s);
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    out.record = Record {
        label,
        steps: r.steps,
        ended: Some((now.as_secs() as i64, now.subsec_nanos() as i64)),
    };
    out.warnings = r.warnings;
    out.dirs.sort();
    out.dirs.dedup();
    out
}

/// What the background count walks: the items, and for a move the destination, so
/// same-drive moves count as one item each.
struct CountPlan {
    items: Vec<PathBuf>,
    move_to: Option<PathBuf>,
}

fn count_plan(job: &Job) -> Option<CountPlan> {
    match job {
        Job::Copy { sources, .. } => Some(CountPlan {
            items: sources.clone(),
            move_to: None,
        }),
        Job::Move { sources, dest } => Some(CountPlan {
            items: sources.clone(),
            move_to: Some(dest.clone()),
        }),
        Job::Delete { items } => Some(CountPlan {
            items: items.clone(),
            move_to: None,
        }),
        _ => None,
    }
}

fn count(plan: CountPlan, progress: &Progress, stop: &AtomicBool) {
    fn walk(p: &Path, progress: &Progress, stop: &AtomicBool) {
        if stop.load(Ordering::Relaxed) {
            return;
        }
        let Ok(md) = std::fs::symlink_metadata(p) else {
            return;
        };
        progress.items_total.fetch_add(1, Ordering::Relaxed);
        if md.is_file() {
            progress.bytes_total.fetch_add(md.len(), Ordering::Relaxed);
        } else if md.is_dir()
            && let Ok(rd) = std::fs::read_dir(p)
        {
            for e in rd.flatten() {
                walk(&e.path(), progress, stop);
            }
        }
    }
    let dest_dev = plan
        .move_to
        .as_ref()
        .and_then(|d| sys::lstat(d).ok())
        .map(|s| s.st_dev);
    for p in &plan.items {
        if let Some(dev) = dest_dev
            && sys::lstat(p).is_ok_and(|s| s.st_dev == dev)
        {
            progress.items_total.fetch_add(1, Ordering::Relaxed);
            continue;
        }
        walk(p, progress, stop);
    }
    if !stop.load(Ordering::Relaxed) {
        progress.counted.store(true, Ordering::Relaxed);
    }
}

fn parent_of(p: &Path) -> PathBuf {
    p.parent().map(Path::to_path_buf).unwrap_or_default()
}
