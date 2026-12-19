//! Everyfile's engine: a parallel filesystem scanner, a compact in-memory index of every
//! file name, and a search that scans the whole index on each keystroke.
//!
//! The pieces, in the order data flows through them:
//! - [`scan`] walks the configured roots with raw `getdents64` on a thread pool and
//!   produces a [`scan::RawTree`] (names, parents, kinds; no `stat` calls).
//! - [`Index::build`] turns that into the searchable [`Index`]: a single name arena, a
//!   case-folded copy of it, name and path orderings, directory paths and child lists.
//! - [`Meta::collect`] adds sizes and modification times in a second pass (one `statx`
//!   per entry), so names are searchable before metadata is ready.
//! - [`Query::parse`] compiles the search syntax and [`search()`] runs it.
//! - [`store`] saves and loads the whole thing so startup is instant.
//! - [`update`] applies re-read directories to a snapshot without a rescan (TRD ENG-5).

pub mod config;
pub mod fold;
mod index;
mod meta;
pub mod mounts;
mod query;
pub mod scan;
mod search;
pub mod store;
pub mod update;

pub use index::{Index, Kind, NONE};
pub use meta::Meta;
pub use query::{Highlight, Query, SearchOptions};
pub use search::{Cancelled, Scope, Sort, SortKey, search, search_in};
pub use update::{Change, DirListing, ListedEntry, UpdateOptions, UpdateReport};

use std::sync::Arc;
use std::time::SystemTime;

/// An index together with its metadata, as one unit the UI can swap atomically.
#[derive(Clone)]
pub struct Snapshot {
    pub index: Arc<Index>,
    /// `None` until the metadata pass has finished.
    pub meta: Option<Arc<Meta>>,
    /// When the scan that produced this index started.
    pub scanned_at: SystemTime,
}

/// Walks the configured roots and builds the index. The snapshot has no metadata yet;
/// add it with [`Meta::collect`].
pub fn scan_and_build(
    opts: &scan::ScanOptions,
    progress: &scan::Progress,
) -> std::io::Result<(Snapshot, scan::ScanStats, std::time::Duration)> {
    let scanned_at = SystemTime::now();
    let (raw, stats) = scan::scan(opts, progress)?;
    let started = std::time::Instant::now();
    let index = Index::build(raw);
    let snap = Snapshot {
        index: Arc::new(index),
        meta: None,
        scanned_at,
    };
    Ok((snap, stats, started.elapsed()))
}
