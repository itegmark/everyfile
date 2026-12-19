//! Everyfile's archives: compress and extract without a GUI (TRD DEP-3).
//!
//! Extraction reads zip, tar, tar.gz, tar.xz, tar.zst and tar.bz2; compression writes zip
//! (deflate), tar.zst and tar.gz (TRD OPS-18). Archives are untrusted input (ROB-3):
//! extraction writes only beneath its target folder, never through a symbolic link, never
//! creates device nodes or FIFOs, drops setuid, setgid and owners, checks hard links, and
//! stops at declared sizes and at an output limit against zip bombs (OPS-21, TEST-10).
//! Files appear under their final names only when complete, and existing items are never
//! replaced without the caller's answer (OPS-4, OPS-6, 6.3).
//!
//! Both directions are plain blocking functions meant to run as jobs (OPS-1): they report
//! progress through a callback that can cancel them.

mod compress;
mod extract;
mod names;
mod sys;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

pub use compress::compress;
pub use extract::{extract, extract_to_new_folder, top_level_folder};
pub use names::{
    CompressFormat, Format, default_archive_name, detect_format, format_from_magic,
    format_from_name, keep_both_name, suggested_folder_name,
};

/// The answer to a name conflict (TRD OPS-4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Conflict {
    /// Replace the existing item. A file never replaces a folder or the reverse; there this
    /// acts as [`Conflict::KeepBoth`] and the summary says so.
    Replace,
    /// Leave the existing item and skip this entry (for a folder entry, everything in it).
    Skip,
    /// Write the entry under a free name `name (2).ext`.
    KeepBoth,
    /// Stop the whole job.
    Cancel,
}

/// Returned by a progress callback to stop the job.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cancelled;

/// Where a job is, passed to its progress callback regularly: per entry and per chunk of
/// data (TRD OPS-2).
#[derive(Debug)]
pub struct Progress<'a> {
    /// The entry being worked on, as named inside the archive.
    pub current: &'a Path,
    /// Entries done so far.
    pub entries: u64,
    /// Input bytes consumed: the position in the archive (extract) or the bytes of source
    /// files read (compress).
    pub read: u64,
    /// Total input bytes: the archive's size (extract) or the counted size of the sources
    /// (compress).
    pub total: u64,
    /// Bytes of file data written (extract) or stored (compress).
    pub written: u64,
}

/// One entry the job skipped or changed, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// The entry as named inside the archive (extract) or the source item (compress).
    pub path: PathBuf,
    pub message: String,
}

/// What a finished job did.
#[derive(Clone, Debug, Default)]
pub struct Summary {
    /// Items written: files, folders and links.
    pub entries: u64,
    /// Bytes of file data written (extract) or stored (compress).
    pub bytes: u64,
    /// Entries not written, with the reason (unsafe paths, device nodes, conflicts
    /// answered with Skip, ...).
    pub skipped: Vec<Note>,
    /// Entries written with a change: a new name from Keep both, dropped permission bits,
    /// a name made valid UTF-8 for zip, a file that changed while it was read.
    pub warnings: Vec<Note>,
    /// Notes beyond the first 10,000, counted but not kept.
    pub notes_dropped: u64,
    /// For [`extract_to_new_folder`]: the folder made, or `None` when its conflict was
    /// answered with Skip. For [`compress`]: the archive written.
    pub output: Option<PathBuf>,
}

const MAX_NOTES: usize = 10_000;

impl Summary {
    fn push(list: &mut Vec<Note>, dropped: &mut u64, path: &Path, message: String) {
        log::warn!("{}: {message}", path.display());
        if list.len() < MAX_NOTES {
            list.push(Note {
                path: path.to_path_buf(),
                message,
            });
        } else {
            *dropped += 1;
        }
    }

    pub(crate) fn skip(&mut self, path: &Path, message: impl Into<String>) {
        Self::push(
            &mut self.skipped,
            &mut self.notes_dropped,
            path,
            message.into(),
        );
    }

    pub(crate) fn warn(&mut self, path: &Path, message: impl Into<String>) {
        Self::push(
            &mut self.warnings,
            &mut self.notes_dropped,
            path,
            message.into(),
        );
    }
}

/// Limits against archive bombs (TRD OPS-21, TEST-10).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Most bytes of file data an extraction may write. `None` means
    /// `max(max_ratio × archive size, min_output_bytes)`.
    pub max_output_bytes: Option<u64>,
    /// Allowed ratio of written bytes to archive size. Default 100.
    pub max_ratio: u64,
    /// Output always allowed however small the archive, so tiny archives of empty-ish
    /// files work. Default 64 MiB.
    pub min_output_bytes: u64,
    /// Most entries an archive may have. Default 1,000,000.
    pub max_entries: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_output_bytes: None,
            max_ratio: 100,
            min_output_bytes: 64 << 20,
            max_entries: 1_000_000,
        }
    }
}

impl Limits {
    /// The output limit for an archive of `archive_size` bytes.
    pub fn output_limit(&self, archive_size: u64) -> u64 {
        self.max_output_bytes.unwrap_or_else(|| {
            archive_size
                .saturating_mul(self.max_ratio)
                .max(self.min_output_bytes)
        })
    }
}

/// Settings for extraction.
#[derive(Clone, Debug, Default)]
pub struct ExtractOptions {
    pub limits: Limits,
}

/// Why a job failed.
#[derive(Debug)]
pub enum Error {
    /// A system call failed (permission denied, no space, ...).
    Io(io::Error),
    /// The progress callback or a conflict answer cancelled the job.
    Cancelled,
    /// Neither the first bytes nor the name tell the archive's format.
    UnknownFormat,
    /// The archive is damaged or not what its format promises.
    Malformed(String),
    /// An entry holds more data than its header declares (TRD OPS-21).
    EntryTooLarge { entry: PathBuf, declared: u64 },
    /// The archive would write more than [`Limits`] allow: a likely archive bomb.
    LimitExceeded(String),
    /// The archive's declared contents do not fit in the free space of the target.
    NoSpace { needed: u64, available: u64 },
    /// The destination name exists; nothing was replaced.
    AlreadyExists(PathBuf),
    /// The arguments make no sense (an empty item list, a name with `/`).
    InvalidInput(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Io(e) => write!(f, "{e}"),
            Error::Cancelled => write!(f, "cancelled"),
            Error::UnknownFormat => write!(f, "not an archive this app can open"),
            Error::Malformed(m) => write!(f, "the archive is damaged: {m}"),
            Error::EntryTooLarge { entry, declared } => write!(
                f,
                "{} holds more than the {declared} bytes its header declares",
                entry.display()
            ),
            Error::LimitExceeded(m) => write!(f, "extraction stopped: {m}"),
            Error::NoSpace { needed, available } => write!(
                f,
                "not enough free space: {needed} bytes needed, {available} available"
            ),
            Error::AlreadyExists(p) => write!(f, "{} already exists", p.display()),
            Error::InvalidInput(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(e: io::Error) -> Self {
        Error::Io(e)
    }
}

impl From<rustix::io::Errno> for Error {
    fn from(e: rustix::io::Errno) -> Self {
        Error::Io(e.into())
    }
}

impl From<Cancelled> for Error {
    fn from(_: Cancelled) -> Self {
        Error::Cancelled
    }
}

/// The progress callback type taken by every job.
pub type ProgressFn<'a> = dyn FnMut(&Progress<'_>) -> Result<(), Cancelled> + 'a;

/// The conflict callback type: gets the existing item's full path, answers what to do.
pub type ConflictFn<'a> = dyn FnMut(&Path) -> Conflict + 'a;
