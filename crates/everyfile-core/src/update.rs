//! Incremental index updates (TRD ENG-5, IDX-6, section 7.6).
//!
//! The caller re-reads a directory that changed (because the watcher said so, or after one of
//! its own file operations) and hands the listing to [`Snapshot::apply_changes`]. The result
//! is a new, ordinary [`Snapshot`]: the same immutable [`Index`] and [`Meta`] types a full
//! scan produces, so searching, scopes, path lookup, folder sizes and the saved index all
//! work on it unchanged.
//!
//! Design: a partial rebuild, not an overlay. An overlay merged at search time would slow
//! every keystroke and touch every caller; a rebuild costs one pass per batch instead.
//! The batch is applied to a small working tree that sits on top of the old index (only
//! the re-read directories are materialised); the new index then
//! - keeps every surviving entry in its old relative id order and appends new entries after
//!   them, so the old name order, filtered, is still sorted and new names are merged into it
//!   by binary search (no full sort, no re-folding of old names);
//! - recomputes the derived arrays (child lists, path order, directory paths) with the same
//!   linear code [`Index::build`] uses, so an updated index is identical, array for array,
//!   to one built from scratch over the same entries;
//! - recomputes every folder total from the file sizes (IDX-1), so the ancestors of a
//!   changed directory are correct at once.
//!
//! Ids are not stable across an update (removed entries are compacted out); ids from one
//! snapshot are only meaningful with that snapshot, as with a rescan.
//!
//! A directory that appears (created, moved or renamed in) is added as an entry whose
//! contents are unknown. Its path is reported in [`UpdateReport::unread`]: the caller reads
//! its subtree (for example with [`read_subtree`]) and applies that too. Until then its
//! folder size is a lower bound and its contents are missing from search results.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use crate::Snapshot;
use crate::fold;
use crate::index::{Index, Kind, NONE, Root, file_name_of, join_into, parent_of};
use crate::meta::{Meta, UNKNOWN_TIME, sum_folder_sizes};
use crate::scan::{ScanOptions, excluded_paths};

/// One entry of a directory listing, as the caller read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedEntry {
    /// The file name (one path component, no `/`).
    pub name: Vec<u8>,
    pub kind: Kind,
    /// Apparent size (`st_size`); ignored for directories, whose size is their total.
    pub size: u64,
    /// Modification time in seconds since the Unix epoch, if it could be read.
    pub mtime: Option<i64>,
}

impl ListedEntry {
    pub fn new(name: impl AsRef<OsStr>, kind: Kind, size: u64, mtime: Option<i64>) -> Self {
        ListedEntry {
            name: name.as_ref().as_bytes().to_vec(),
            kind,
            size,
            mtime,
        }
    }
}

/// The complete current contents of one directory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DirListing {
    /// Canonical absolute path of the directory (no `.`, `..` or symbolic links), as the
    /// scan roots are.
    pub path: PathBuf,
    /// The directory's own modification time, if known.
    pub mtime: Option<i64>,
    /// Every entry of the directory except `.` and `..`, in any order.
    pub entries: Vec<ListedEntry>,
}

impl DirListing {
    /// A listing with no entries: what a scan records for a directory it cannot read.
    pub fn empty(path: impl Into<PathBuf>) -> Self {
        DirListing {
            path: path.into(),
            ..DirListing::default()
        }
    }
}

/// One change to apply (TRD ENG-5).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// The directory was re-read: its listing replaces what the index holds for it. Entries
    /// that kept their name and kind keep their subtree; entries no longer listed are
    /// removed with everything below them.
    Listed(DirListing),
    /// The entry at this canonical path is gone (a file, or a directory with its subtree).
    /// Useful after the app's own deletes; re-reading the parent does the same.
    Removed(PathBuf),
}

/// What [`Snapshot::apply_changes`] did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateReport {
    /// Entries added to the index.
    pub added: usize,
    /// Entries removed from the index, subtrees included.
    pub removed: usize,
    /// Surviving entries whose size or modification time changed.
    pub updated: usize,
    /// Directories added by this batch whose contents were not in it: their subtree is
    /// missing and their folder size is a lower bound (IDX-1) until they are read and
    /// applied. Excluded directories are never listed here.
    pub unread: Vec<PathBuf>,
    /// Changes that were not applied because their directory is not in the index (outside
    /// the roots, under an excluded folder, or not yet added by a listing of its parent) or
    /// is not a directory there. Re-read the nearest indexed ancestor instead.
    pub skipped: Vec<PathBuf>,
    /// Directories that are new in the index (created, moved or renamed in, read or not),
    /// for example to register them with the watcher.
    pub added_dirs: Vec<PathBuf>,
    /// Directories that left the index, subtrees included, with their old paths.
    pub removed_dirs: Vec<PathBuf>,
    /// True when only metadata changed, so the new snapshot shares the old index.
    pub same_index: bool,
    pub elapsed: Duration,
}

/// Settings for incremental updates: which directories' contents are never indexed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateOptions {
    /// Canonical paths of directories whose contents are skipped, as by the scan.
    pub excluded: HashSet<Vec<u8>>,
}

impl UpdateOptions {
    /// Excludes exactly the given directories.
    pub fn new(excluded: impl IntoIterator<Item = PathBuf>) -> Self {
        UpdateOptions {
            excluded: excluded
                .into_iter()
                .map(|p| p.as_os_str().as_bytes().to_vec())
                .collect(),
        }
    }

    /// The same exclusions a scan with `opts` applies (configured excludes and, with
    /// `skip_special_mounts`, the skipped mount points as the mount table shows them now).
    pub fn from_scan_options(opts: &ScanOptions) -> Self {
        UpdateOptions {
            excluded: excluded_paths(opts),
        }
    }

    fn excludes(&self, path: &[u8]) -> bool {
        !self.excluded.is_empty() && self.excluded.contains(path)
    }
}

impl Snapshot {
    /// Applies `changes` in order and returns the updated snapshot (TRD ENG-5). `self` is
    /// left untouched, so views holding it keep working; swap the result in when it is
    /// ready. Costs a few linear passes over the index per call, whatever the batch size,
    /// so callers should batch the changes they have (for example every 100 ms to 1 s).
    /// Runs on the calling thread; call it off the UI thread.
    ///
    /// Fails only if the result would exceed the index's 4-billion-entry or 4 GiB-name
    /// limits.
    pub fn apply_changes(
        &self,
        changes: impl IntoIterator<Item = Change>,
        opts: &UpdateOptions,
    ) -> io::Result<(Snapshot, UpdateReport)> {
        let started = Instant::now();
        let mut batch = Batch::new(&self.index, self.meta.as_deref());
        let mut skipped = Vec::new();
        for change in changes {
            match change {
                Change::Listed(listing) => {
                    let path = listing.path.as_os_str().as_bytes();
                    let path = trim_slash(path);
                    let is_root = self.index.roots.iter().any(|r| r.path == path);
                    if !is_root && opts.excludes(path) {
                        continue;
                    }
                    match batch.resolve(path) {
                        Some(dir) if batch.kind(dir) == Kind::Dir => {
                            batch.apply_listing(dir, listing)
                        }
                        _ => skipped.push(listing.path),
                    }
                }
                Change::Removed(path) => {
                    if !batch.remove_path(trim_slash(path.as_os_str().as_bytes())) {
                        skipped.push(path);
                    }
                }
            }
        }
        let (snap, mut report) = batch.finish(self, opts)?;
        report.skipped = skipped;
        report.elapsed = started.elapsed();
        Ok((snap, report))
    }
}

/// Reads one directory into a [`DirListing`] (names, kinds, sizes and modification times,
/// without following symbolic links). Entries that vanish while being read are left out.
pub fn read_dir(path: &Path) -> io::Result<DirListing> {
    let md = fs::symlink_metadata(path)?;
    if !md.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "not a directory",
        ));
    }
    let mut entries = Vec::new();
    for e in fs::read_dir(path)? {
        let Ok(e) = e else { continue };
        let name = e.file_name();
        // `DirEntry::metadata` does not follow symbolic links.
        let (kind, size, mtime) = match e.metadata() {
            Ok(m) => (kind_of(m.file_type()), m.len(), Some(m.mtime())),
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(_) => match e.file_type() {
                Ok(t) => (kind_of(t), 0, None),
                Err(_) => (Kind::Other, 0, None),
            },
        };
        entries.push(ListedEntry::new(name, kind, size, mtime));
    }
    Ok(DirListing {
        path: path.to_path_buf(),
        mtime: Some(md.mtime()),
        entries,
    })
}

/// Reads `path` and every directory below it (not following symbolic links, not entering
/// excluded directories), parents before children, so the result can be applied as one
/// batch. Stops after `max_dirs` listings; directories left unread then show up in the next
/// [`UpdateReport::unread`]. A subdirectory that cannot be read is recorded as empty, as
/// the scan does. Fails only if `path` itself cannot be read: if it is gone, re-read its
/// parent; if it is unreadable, apply [`DirListing::empty`].
pub fn read_subtree(
    path: &Path,
    opts: &UpdateOptions,
    max_dirs: usize,
) -> io::Result<Vec<DirListing>> {
    let mut out = vec![read_dir(path)?];
    let mut next = 0;
    while next < out.len() && out.len() < max_dirs {
        let base = out[next].path.clone();
        let subdirs: Vec<PathBuf> = out[next]
            .entries
            .iter()
            .filter(|e| e.kind == Kind::Dir)
            .map(|e| base.join(OsStr::from_bytes(&e.name)))
            .filter(|p| !opts.excludes(p.as_os_str().as_bytes()))
            .collect();
        for dir in subdirs {
            if out.len() >= max_dirs {
                break;
            }
            match read_dir(&dir) {
                Ok(l) => out.push(l),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(_) => out.push(DirListing::empty(dir)),
            }
        }
        next += 1;
    }
    Ok(out)
}

fn kind_of(t: fs::FileType) -> Kind {
    if t.is_symlink() {
        Kind::Symlink
    } else if t.is_dir() {
        Kind::Dir
    } else if t.is_file() {
        Kind::File
    } else {
        Kind::Other
    }
}

fn trim_slash(path: &[u8]) -> &[u8] {
    if path.len() > 1 {
        path.strip_suffix(b"/").unwrap_or(path)
    } else {
        path
    }
}

/// A name the index can hold: one non-empty component.
fn valid_name(name: &[u8]) -> bool {
    !name.is_empty() && name != b"." && name != b".." && !name.contains(&b'/') && !name.contains(&0)
}

/// An entry of the working tree: one from the old index, or one added by this batch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Node {
    Old(u32),
    New(u32),
}

struct NewNode {
    name: Vec<u8>,
    kind: Kind,
    parent: Node,
    size: u64,
    mtime: i64,
    /// Still listed by its parent (a later listing of the parent may drop it again).
    listed: bool,
    /// Its own contents were listed in this batch.
    read: bool,
}

/// The working tree of one batch: the old index plus the directories re-read so far.
struct Batch<'a> {
    ix: &'a Index,
    meta: Option<&'a Meta>,
    /// Current children of every re-read directory, sorted by raw name.
    lists: HashMap<Node, Vec<Node>>,
    new: Vec<NewNode>,
    /// Old entries dropped by a listing; each takes its whole old subtree with it.
    dropped: Vec<u32>,
    size_set: HashMap<u32, u64>,
    mtime_set: HashMap<u32, i64>,
}

impl<'a> Batch<'a> {
    fn new(ix: &'a Index, meta: Option<&'a Meta>) -> Self {
        Batch {
            ix,
            meta,
            lists: HashMap::new(),
            new: Vec::new(),
            dropped: Vec::new(),
            size_set: HashMap::new(),
            mtime_set: HashMap::new(),
        }
    }

    fn name(&self, n: Node) -> &[u8] {
        match n {
            Node::Old(id) => self.ix.name(id),
            Node::New(k) => &self.new[k as usize].name,
        }
    }

    fn kind(&self, n: Node) -> Kind {
        match n {
            Node::Old(id) => self.ix.kind(id),
            Node::New(k) => self.new[k as usize].kind,
        }
    }

    fn find_child(&self, dir: Node, name: &[u8]) -> Option<Node> {
        if let Some(list) = self.lists.get(&dir) {
            return list
                .binary_search_by(|&c| self.name(c).cmp(name))
                .ok()
                .map(|i| list[i]);
        }
        let Node::Old(id) = dir else { return None };
        let ix = self.ix;
        let folded = fold::fold(name);
        let kids = ix.children(id);
        let at =
            kids.partition_point(|&c| (ix.folded_name(c), ix.name(c)) < (folded.as_slice(), name));
        match kids.get(at) {
            Some(&c) if ix.name(c) == name => Some(Node::Old(c)),
            _ => None,
        }
    }

    /// The node at a canonical absolute path in the working tree.
    fn resolve(&self, path: &[u8]) -> Option<Node> {
        let root = self
            .ix
            .roots
            .iter()
            .filter(|r| {
                path == r.path.as_slice()
                    || (path.starts_with(&r.path)
                        && (r.path.ends_with(b"/") || path.get(r.path.len()) == Some(&b'/')))
            })
            .max_by_key(|r| r.path.len())?;
        let mut cur = Node::Old(root.id);
        for comp in path[root.path.len()..].split(|&b| b == b'/') {
            if !comp.is_empty() {
                cur = self.find_child(cur, comp)?;
            }
        }
        Some(cur)
    }

    /// The current children of `dir`, sorted by raw name.
    fn current_children(&self, dir: Node) -> Vec<Node> {
        if let Some(list) = self.lists.get(&dir) {
            return list.clone();
        }
        match dir {
            Node::Old(id) => {
                let mut kids: Vec<Node> =
                    self.ix.children(id).iter().map(|&c| Node::Old(c)).collect();
                kids.sort_unstable_by(|&a, &b| self.name(a).cmp(self.name(b)));
                kids
            }
            Node::New(_) => Vec::new(),
        }
    }

    fn drop_node(&mut self, n: Node) {
        match n {
            Node::Old(id) => self.dropped.push(id),
            Node::New(k) => self.new[k as usize].listed = false,
        }
    }

    fn add(&mut self, parent: Node, e: ListedEntry) -> Node {
        let k = self.new.len() as u32;
        self.new.push(NewNode {
            name: e.name,
            kind: e.kind,
            parent,
            size: if e.kind == Kind::Dir { 0 } else { e.size },
            mtime: e.mtime.unwrap_or(UNKNOWN_TIME),
            listed: true,
            read: false,
        });
        Node::New(k)
    }

    /// Records new metadata for an entry that kept its name and kind.
    fn touch(&mut self, n: Node, e: &ListedEntry) {
        let mtime = e.mtime.unwrap_or(UNKNOWN_TIME);
        match n {
            Node::Old(id) => {
                if e.kind != Kind::Dir {
                    self.size_set.insert(id, e.size);
                }
                self.mtime_set.insert(id, mtime);
            }
            Node::New(k) => {
                let nn = &mut self.new[k as usize];
                if e.kind != Kind::Dir {
                    nn.size = e.size;
                }
                nn.mtime = mtime;
            }
        }
    }

    fn set_dir_mtime(&mut self, dir: Node, mtime: Option<i64>) {
        let Some(t) = mtime else { return };
        match dir {
            Node::Old(id) => {
                self.mtime_set.insert(id, t);
            }
            Node::New(k) => self.new[k as usize].mtime = t,
        }
    }

    fn apply_listing(&mut self, dir: Node, listing: DirListing) {
        let mut entries = listing.entries;
        entries.retain(|e| valid_name(&e.name));
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        entries.dedup_by(|a, b| a.name == b.name);
        let cur = self.current_children(dir);
        let mut out = Vec::with_capacity(entries.len());
        let mut i = 0;
        let mut it = entries.into_iter().peekable();
        loop {
            let order = match (cur.get(i), it.peek()) {
                (None, None) => break,
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (Some(&c), Some(e)) => self.name(c).cmp(&e.name),
            };
            match order {
                std::cmp::Ordering::Less => {
                    self.drop_node(cur[i]);
                    i += 1;
                }
                std::cmp::Ordering::Greater => {
                    let e = it.next().expect("peeked");
                    let n = self.add(dir, e);
                    out.push(n);
                }
                std::cmp::Ordering::Equal => {
                    let c = cur[i];
                    let e = it.next().expect("peeked");
                    if self.kind(c) == e.kind {
                        self.touch(c, &e);
                        out.push(c);
                    } else {
                        self.drop_node(c);
                        let n = self.add(dir, e);
                        out.push(n);
                    }
                    i += 1;
                }
            }
        }
        self.lists.insert(dir, out);
        if let Node::New(k) = dir {
            self.new[k as usize].read = true;
        }
        self.set_dir_mtime(dir, listing.mtime);
    }

    /// Removes the entry at `path` from its parent's list. False if the parent is not in
    /// the working tree or `path` is a root; true (and nothing done) if the entry is
    /// already absent.
    fn remove_path(&mut self, path: &[u8]) -> bool {
        if self.ix.roots.iter().any(|r| r.path == path) {
            return false;
        }
        let (parent, name) = (parent_of(path), file_name_of(path));
        let Some(dir) = self.resolve(parent) else {
            return false;
        };
        if self.kind(dir) != Kind::Dir {
            return false;
        }
        let Some(child) = self.find_child(dir, name) else {
            return true;
        };
        let mut kids = self.current_children(dir);
        kids.retain(|&c| c != child);
        self.lists.insert(dir, kids);
        self.drop_node(child);
        true
    }

    /// Full path of a working-tree directory node.
    fn path_of(&self, n: Node) -> Vec<u8> {
        match n {
            Node::Old(id) => self.ix.dir_path(id).to_vec(),
            Node::New(k) => {
                let nn = &self.new[k as usize];
                let mut out = Vec::new();
                join_into(&self.path_of(nn.parent), &nn.name, &mut out);
                out
            }
        }
    }

    fn finish(self, snap: &Snapshot, opts: &UpdateOptions) -> io::Result<(Snapshot, UpdateReport)> {
        let ix = self.ix;
        let n = ix.len();
        let mut report = UpdateReport::default();

        // Old entries that are gone: each dropped entry with its whole subtree, which is one
        // contiguous run of the path order (ENG-1).
        let mut dead = vec![false; if self.dropped.is_empty() { 0 } else { n }];
        for &d in &self.dropped {
            if dead[d as usize] {
                continue;
            }
            for rank in ix.subtree_ranks(d) {
                let id = ix.by_path[rank as usize] as usize;
                if !dead[id] {
                    dead[id] = true;
                    report.removed += 1;
                }
            }
        }
        let is_dead = |id: u32| !dead.is_empty() && dead[id as usize];

        // New entries survive if still listed and their parent survives. A parent is always
        // created before its children, so one pass in creation order suffices.
        let mut alive_new = vec![false; self.new.len()];
        for (k, nn) in self.new.iter().enumerate() {
            let parent_alive = match nn.parent {
                Node::Old(p) => !is_dead(p),
                Node::New(q) => alive_new[q as usize],
            };
            alive_new[k] = nn.listed && parent_alive;
        }
        report.added = alive_new.iter().filter(|&&a| a).count();
        let to_path = |p: &[u8]| PathBuf::from(OsStr::from_bytes(p));
        for (k, nn) in self.new.iter().enumerate() {
            if alive_new[k] && nn.kind == Kind::Dir {
                let path = self.path_of(Node::New(k as u32));
                if !nn.read && !opts.excludes(&path) {
                    report.unread.push(to_path(&path));
                }
                report.added_dirs.push(to_path(&path));
            }
        }
        for (id, _) in dead.iter().enumerate().filter(|&(_, &d)| d) {
            if ix.is_dir(id as u32) {
                report.removed_dirs.push(to_path(ix.dir_path(id as u32)));
            }
        }

        if let Some(m) = self.meta {
            report.updated = self
                .size_set
                .iter()
                .filter(|&(&id, &s)| !is_dead(id) && m.size[id as usize] != s)
                .map(|(&id, _)| id)
                .chain(
                    self.mtime_set
                        .iter()
                        .filter(|&(&id, &t)| !is_dead(id) && m.mtime[id as usize] != t)
                        .map(|(&id, _)| id),
                )
                .collect::<HashSet<u32>>()
                .len();
        }

        // Only metadata changed: share the index, rebuild the metadata.
        if report.removed == 0 && report.added == 0 {
            report.same_index = true;
            let meta = match self.meta {
                Some(_) if report.updated == 0 => snap.meta.clone(),
                Some(m) => {
                    let mut size = m.size.clone();
                    let mut mtime = m.mtime.clone();
                    for (&id, &s) in &self.size_set {
                        size[id as usize] = s;
                    }
                    for (&id, &t) in &self.mtime_set {
                        mtime[id as usize] = t;
                    }
                    sum_folder_sizes(ix, &mut size);
                    Some(Arc::new(Meta { size, mtime }))
                }
                None => None,
            };
            let out = Snapshot {
                index: snap.index.clone(),
                meta,
                scanned_at: snap.scanned_at,
            };
            return Ok((out, report));
        }

        // New ids: survivors keep their relative order, new entries follow.
        let mut remap = vec![NONE; n];
        let mut next: u64 = 0;
        for (id, slot) in remap.iter_mut().enumerate() {
            if !is_dead(id as u32) {
                *slot = next as u32;
                next += 1;
            }
        }
        let survivors = next as u32;
        let mut new_id = vec![NONE; self.new.len()];
        for (k, slot) in new_id.iter_mut().enumerate() {
            if alive_new[k] {
                *slot = next as u32;
                next += 1;
            }
        }
        let total = next as usize;
        let new_bytes: usize = self
            .new
            .iter()
            .zip(&alive_new)
            .filter(|&(_, &a)| a)
            .map(|(nn, _)| nn.name.len() + 1)
            .sum();
        if total >= NONE as usize || ix.names.len() + new_bytes >= u32::MAX as usize {
            return Err(io::Error::other(
                "more than 4 billion entries or 4 GiB of names: too large for one index",
            ));
        }

        // Base columns: survivors copied in runs of consecutive ids, then the new entries.
        let mut parent = Vec::with_capacity(total);
        let mut kind = Vec::with_capacity(total);
        let mut name_off = Vec::with_capacity(total + 1);
        let mut names = Vec::with_capacity(ix.names.len() + new_bytes);
        let mut folded = Vec::with_capacity(ix.names.len() + new_bytes);
        let mut id = 0usize;
        while id < n {
            if is_dead(id as u32) {
                id += 1;
                continue;
            }
            let start = id;
            while id < n && !is_dead(id as u32) {
                id += 1;
            }
            let (a, b) = (ix.name_off[start] as usize, ix.name_off[id] as usize);
            let shift = names.len() as i64 - a as i64;
            name_off.extend(
                ix.name_off[start..id]
                    .iter()
                    .map(|&o| (o as i64 + shift) as u32),
            );
            names.extend_from_slice(&ix.names[a..b]);
            folded.extend_from_slice(&ix.folded[a..b]);
            kind.extend_from_slice(&ix.kind[start..id]);
            parent.extend(
                ix.parent[start..id].iter().map(
                    |&p| {
                        if p == NONE { NONE } else { remap[p as usize] }
                    },
                ),
            );
        }
        for (k, nn) in self.new.iter().enumerate() {
            if !alive_new[k] {
                continue;
            }
            parent.push(match nn.parent {
                Node::Old(p) => remap[p as usize],
                Node::New(q) => new_id[q as usize],
            });
            kind.push(nn.kind as u8);
            name_off.push(names.len() as u32);
            names.extend_from_slice(&nn.name);
            names.push(0);
            fold::fold_into(&nn.name, &mut folded);
            folded.push(0);
        }
        name_off.push(names.len() as u32);

        let mut idx = Index {
            parent,
            name_off,
            kind,
            names,
            folded,
            ..Index::default()
        };

        // Name order: the old order minus the dead is still sorted (ids only shrank, in
        // order); new entries are sorted and merged in by binary search.
        let old_order: Vec<u32> = ix
            .by_name
            .iter()
            .filter(|&&id| !is_dead(id))
            .map(|&id| remap[id as usize])
            .collect();
        let mut fresh: Vec<u32> = (survivors..total as u32).collect();
        fresh.sort_unstable_by(|&a, &b| idx.cmp_names(a, b));
        let mut by_name = Vec::with_capacity(total);
        let mut from = 0;
        for &f in &fresh {
            let at = from
                + old_order[from..]
                    .partition_point(|&o| idx.cmp_names(o, f) == std::cmp::Ordering::Less);
            by_name.extend_from_slice(&old_order[from..at]);
            by_name.push(f);
            from = at;
        }
        by_name.extend_from_slice(&old_order[from..]);
        drop(old_order);

        let roots: Vec<Root> = ix
            .roots
            .iter()
            .map(|r| Root {
                id: remap[r.id as usize],
                ..r.clone()
            })
            .collect();
        idx.derive(by_name, roots);
        debug_assert_eq!(idx.validate(), Ok(()));

        let meta = self.meta.map(|m| {
            let mut size = Vec::with_capacity(total);
            let mut mtime = Vec::with_capacity(total);
            for old in 0..n as u32 {
                if !is_dead(old) {
                    size.push(m.size[old as usize]);
                    mtime.push(m.mtime[old as usize]);
                }
            }
            for (&old, &s) in &self.size_set {
                if !is_dead(old) {
                    size[remap[old as usize] as usize] = s;
                }
            }
            for (&old, &t) in &self.mtime_set {
                if !is_dead(old) {
                    mtime[remap[old as usize] as usize] = t;
                }
            }
            for (k, nn) in self.new.iter().enumerate() {
                if alive_new[k] {
                    size.push(nn.size);
                    mtime.push(nn.mtime);
                }
            }
            sum_folder_sizes(&idx, &mut size);
            Arc::new(Meta { size, mtime })
        });

        let out = Snapshot {
            index: Arc::new(idx),
            meta,
            scanned_at: snap.scanned_at,
        };
        Ok((out, report))
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::scan::{RawRoot, RawTree};

    /// A model of the file system: path relative to the root → (kind, size).
    type Model = BTreeMap<String, (Kind, u64)>;

    const ROOT: &str = "/r";

    fn raw_from_model(model: &Model) -> RawTree {
        let mut ids: HashMap<String, u32> = HashMap::new();
        let mut tree = RawTree {
            parent: vec![NONE],
            name_off: vec![0],
            kind: vec![Kind::Dir as u8],
            names: b"r\0".to_vec(),
            roots: vec![RawRoot {
                id: 0,
                path: ROOT.as_bytes().to_vec(),
            }],
        };
        ids.insert(String::new(), 0);
        // BTreeMap order puts "a" before "a/b", so parents come first.
        for (path, &(kind, _)) in model {
            let (parent, name) = path.rsplit_once('/').unwrap_or(("", path));
            let id = tree.parent.len() as u32;
            tree.parent.push(ids[parent]);
            tree.name_off.push(tree.names.len() as u32);
            tree.names.extend_from_slice(name.as_bytes());
            tree.names.push(0);
            tree.kind.push(kind as u8);
            ids.insert(path.clone(), id);
        }
        tree.name_off.push(tree.names.len() as u32);
        tree
    }

    fn meta_from_model(ix: &Index, model: &Model) -> Meta {
        let mut size = vec![0u64; ix.len()];
        let mtime = vec![7i64; ix.len()];
        for id in 0..ix.len() as u32 {
            if let Some(&(_, s)) = model.get(&rel(ix, id)) {
                size[id as usize] = s;
            }
        }
        sum_folder_sizes(ix, &mut size);
        Meta { size, mtime }
    }

    fn rel(ix: &Index, id: u32) -> String {
        let p = ix.full_path(id);
        let p = p.to_str().unwrap();
        p.strip_prefix(ROOT)
            .unwrap()
            .trim_start_matches('/')
            .to_string()
    }

    fn snapshot(model: &Model) -> Snapshot {
        let ix = Index::build(raw_from_model(model));
        let meta = meta_from_model(&ix, model);
        Snapshot {
            index: Arc::new(ix),
            meta: Some(Arc::new(meta)),
            scanned_at: std::time::UNIX_EPOCH,
        }
    }

    fn listing(model: &Model, dir: &str) -> DirListing {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let entries = model
            .iter()
            .filter_map(|(p, &(k, s))| {
                let rest = p.strip_prefix(&prefix)?;
                (!rest.is_empty() && !rest.contains('/'))
                    .then(|| ListedEntry::new(rest, k, s, Some(7)))
            })
            .collect();
        DirListing {
            path: abs(dir),
            mtime: Some(7),
            entries,
        }
    }

    fn abs(rel: &str) -> PathBuf {
        if rel.is_empty() {
            PathBuf::from(ROOT)
        } else {
            PathBuf::from(format!("{ROOT}/{rel}"))
        }
    }

    /// The exact oracle: an updated index equals a fresh build over the same entries, and
    /// its contents and folder sizes equal the model.
    fn check(snap: &Snapshot, model: &Model) {
        let ix = &snap.index;
        ix.validate().unwrap();
        let raw = RawTree {
            parent: ix.parent.clone(),
            name_off: ix.name_off.clone(),
            kind: ix.kind.clone(),
            names: ix.names.clone(),
            roots: ix
                .roots
                .iter()
                .map(|r| RawRoot {
                    id: r.id,
                    path: r.path.clone(),
                })
                .collect(),
        };
        let fresh = Index::build(raw);
        assert_eq!(ix.folded, fresh.folded, "folded");
        assert_eq!(ix.by_name, fresh.by_name, "by_name");
        assert_eq!(ix.name_rank, fresh.name_rank, "name_rank");
        assert_eq!(ix.by_path, fresh.by_path, "by_path");
        assert_eq!(ix.path_rank, fresh.path_rank, "path_rank");
        assert_eq!(ix.dir_slot, fresh.dir_slot, "dir_slot");
        assert_eq!(ix.children, fresh.children, "children");
        assert_eq!(ix.child_off, fresh.child_off, "child_off");
        assert_eq!(ix.dir_paths, fresh.dir_paths, "dir_paths");
        assert_eq!(
            ix.dir_paths_folded, fresh.dir_paths_folded,
            "dir_paths_folded"
        );
        assert_eq!(ix.dir_path_start, fresh.dir_path_start, "dir_path_start");

        let have: BTreeMap<String, (Kind, u64)> = (1..ix.len() as u32)
            .map(|id| {
                let size = snap.meta.as_ref().unwrap().size(id);
                (rel(ix, id), (ix.kind(id), size))
            })
            .collect();
        let want_meta = meta_from_model(&fresh, model);
        let want: BTreeMap<String, (Kind, u64)> = (1..fresh.len() as u32)
            .map(|id| (rel(&fresh, id), (fresh.kind(id), want_meta.size(id))))
            .collect();
        assert_eq!(have, want, "contents and folder sizes");
        assert_eq!(
            have.keys().collect::<Vec<_>>(),
            model.keys().collect::<Vec<_>>()
        );
    }

    /// Re-reads `dirs` and every directory the report says is unread, until none is left.
    fn update(snap: &Snapshot, model: &Model, dirs: &[&str]) -> (Snapshot, UpdateReport) {
        let changes = dirs.iter().map(|d| Change::Listed(listing(model, d)));
        let (mut snap, mut report) = snap
            .apply_changes(changes, &UpdateOptions::default())
            .unwrap();
        let mut total = report.clone();
        while !report.unread.is_empty() {
            let changes: Vec<Change> = report
                .unread
                .iter()
                .map(|p| {
                    let p = p.to_str().unwrap();
                    let r = p.strip_prefix(ROOT).unwrap().trim_start_matches('/');
                    Change::Listed(listing(model, r))
                })
                .collect();
            (snap, report) = snap
                .apply_changes(changes, &UpdateOptions::default())
                .unwrap();
            total.added += report.added;
        }
        (snap, total)
    }

    fn model(items: &[(&str, Kind, u64)]) -> Model {
        items
            .iter()
            .map(|&(p, k, s)| (p.to_string(), (k, if k == Kind::Dir { 0 } else { s })))
            .collect()
    }

    fn base() -> Model {
        use Kind::*;
        model(&[
            ("a", Dir, 0),
            ("a/b", Dir, 0),
            ("a/b/x.txt", File, 10),
            ("a/b/Y.txt", File, 20),
            ("a/c.rs", File, 5),
            ("d", Dir, 0),
            ("d/e", Dir, 0),
            ("d/e/f", File, 1),
            ("z", Symlink, 3),
        ])
    }

    #[test]
    fn add_remove_rename_and_subtrees_match_a_fresh_build() {
        let mut m = base();
        let snap = snapshot(&m);
        check(&snap, &m);

        m.insert("a/b/new.txt".into(), (Kind::File, 100));
        let (snap, r) = update(&snap, &m, &["a/b"]);
        assert_eq!((r.added, r.removed), (1, 0));
        check(&snap, &m);

        m.remove("a/b/x.txt");
        let (snap, r) = update(&snap, &m, &["a/b"]);
        assert_eq!((r.added, r.removed), (0, 1));
        check(&snap, &m);

        // Rename a directory: the old subtree goes, the new name is read again.
        let moved: Vec<_> = m
            .range("d/".to_string()..)
            .take_while(|(k, _)| k.starts_with("d/"))
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        m.retain(|k, _| k != "d" && !k.starts_with("d/"));
        m.insert("D2".into(), (Kind::Dir, 0));
        for (k, v) in moved {
            m.insert(format!("D2/{}", &k[2..]), v);
        }
        let (snap, r) = update(&snap, &m, &[""]);
        assert_eq!(r.removed, 3);
        assert_eq!(r.added, 3);
        assert_eq!(r.removed_dirs, vec![abs("d"), abs("d/e")]);
        assert_eq!(
            r.added_dirs,
            vec![abs("D2")],
            "the first batch reads only the root"
        );
        check(&snap, &m);

        // Kind change: a file replaced by a directory of the same name.
        m.remove("a/c.rs");
        m.insert("a/c.rs".into(), (Kind::Dir, 0));
        m.insert("a/c.rs/inner".into(), (Kind::File, 9));
        let (snap, _) = update(&snap, &m, &["a"]);
        check(&snap, &m);
    }

    #[test]
    fn metadata_only_changes_share_the_index() {
        let mut m = base();
        let snap = snapshot(&m);
        m.insert("a/b/x.txt".into(), (Kind::File, 1000));
        let (next, r) = snap
            .apply_changes(
                [Change::Listed(listing(&m, "a/b"))],
                &UpdateOptions::default(),
            )
            .unwrap();
        assert!(r.same_index);
        assert_eq!(r.updated, 1);
        assert!(Arc::ptr_eq(&next.index, &snap.index));
        check(&next, &m);
        let a = next.index.lookup(b"/r/a").unwrap();
        assert_eq!(next.meta.as_ref().unwrap().size(a), 1000 + 20 + 5);

        // Nothing changed at all: the metadata is shared too.
        let (again, r) = next
            .apply_changes(
                [Change::Listed(listing(&m, "a/b"))],
                &UpdateOptions::default(),
            )
            .unwrap();
        assert_eq!(r.updated, 0);
        assert!(Arc::ptr_eq(
            again.meta.as_ref().unwrap(),
            next.meta.as_ref().unwrap()
        ));
    }

    #[test]
    fn listings_in_one_batch_build_on_each_other() {
        let mut m = base();
        let snap = snapshot(&m);
        m.insert("n".into(), (Kind::Dir, 0));
        m.insert("n/o".into(), (Kind::Dir, 0));
        m.insert("n/o/p.txt".into(), (Kind::File, 4));
        let changes = ["", "n", "n/o"].map(|d| Change::Listed(listing(&m, d)));
        let (snap, r) = snap
            .apply_changes(changes, &UpdateOptions::default())
            .unwrap();
        assert!(r.unread.is_empty(), "{:?}", r.unread);
        assert_eq!(r.added, 3);
        check(&snap, &m);

        // The same directory twice in a batch: the later listing wins, and entries the first
        // one added but the second dropped leave no trace.
        let mut m2 = m.clone();
        m2.insert("tmp".into(), (Kind::Dir, 0));
        m2.insert("tmp/t".into(), (Kind::File, 1));
        let changes = [
            Change::Listed(listing(&m2, "")),
            Change::Listed(listing(&m2, "tmp")),
            Change::Listed(listing(&m, "")),
        ];
        let (snap2, r) = snap
            .apply_changes(changes, &UpdateOptions::default())
            .unwrap();
        assert_eq!((r.added, r.removed), (0, 0));
        assert!(r.unread.is_empty());
        check(&snap2, &m);
    }

    #[test]
    fn removed_and_skipped_changes() {
        let mut m = base();
        let snap = snapshot(&m);
        let changes = [
            Change::Removed(abs("a")),
            Change::Removed(abs("nothing/here")),
            Change::Removed(abs("d/gone")),
            Change::Removed(PathBuf::from(ROOT)),
            Change::Listed(listing(&m, "zz")),
            Change::Listed(DirListing::empty("/elsewhere")),
            Change::Listed(DirListing::empty(abs("z"))),
        ];
        let (snap, r) = snap
            .apply_changes(changes, &UpdateOptions::default())
            .unwrap();
        m.retain(|k, _| k != "a" && !k.starts_with("a/"));
        assert_eq!(r.removed, 5);
        assert_eq!(
            r.skipped,
            vec![
                abs("nothing/here"),
                PathBuf::from(ROOT),
                abs("zz"),
                PathBuf::from("/elsewhere"),
                abs("z"),
            ]
        );
        check(&snap, &m);
    }

    #[test]
    fn excluded_directories_stay_unindexed() {
        let mut m = base();
        let snap = snapshot(&m);
        let opts = UpdateOptions::new([abs("skip")]);
        m.insert("skip".into(), (Kind::Dir, 0));
        let (snap, r) = snap
            .apply_changes([Change::Listed(listing(&m, ""))], &opts)
            .unwrap();
        assert!(
            r.unread.is_empty(),
            "an excluded folder is never reported unread"
        );
        let mut inside = m.clone();
        inside.insert("skip/secret".into(), (Kind::File, 1));
        let (snap, r) = snap
            .apply_changes([Change::Listed(listing(&inside, "skip"))], &opts)
            .unwrap();
        assert_eq!(r.added, 0);
        assert!(r.skipped.is_empty());
        check(&snap, &m);
    }

    #[test]
    fn invalid_and_duplicate_names_are_ignored() {
        let m = base();
        let snap = snapshot(&m);
        let mut l = listing(&m, "a/b");
        for bad in ["", ".", "..", "x/y"] {
            l.entries.push(ListedEntry::new(bad, Kind::File, 1, None));
        }
        l.entries.push(ListedEntry {
            name: b"nul\0".to_vec(),
            kind: Kind::File,
            size: 1,
            mtime: None,
        });
        l.entries.push(l.entries[0].clone());
        let (snap, r) = snap
            .apply_changes([Change::Listed(l)], &UpdateOptions::default())
            .unwrap();
        assert_eq!((r.added, r.removed), (0, 0));
        check(&snap, &m);
    }

    /// Many random operations, each followed by re-reading the affected directories, checked
    /// against a fresh build every time.
    #[test]
    fn random_updates_match_a_fresh_build() {
        let mut rng = 0x2545_F491_4F6C_DD1Du64;
        let mut next = move |n: usize| {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            (rng % n as u64) as usize
        };
        let names = [
            "a", "B", "c.txt", "Ä", "ä", "d", "e1", "e10", "e2", "f", "_g",
        ];
        let mut m = base();
        let mut snap = snapshot(&m);
        let (mut added, mut removed, mut max_len) = (0, 0, 0);
        for _ in 0..300 {
            let dirs: Vec<String> = std::iter::once(String::new())
                .chain(
                    m.iter()
                        .filter(|(_, v)| v.0 == Kind::Dir)
                        .map(|(k, _)| k.clone()),
                )
                .collect();
            let dir = dirs[next(dirs.len())].clone();
            let join = |n: &str| {
                if dir.is_empty() {
                    n.to_string()
                } else {
                    format!("{dir}/{n}")
                }
            };
            let mut touched = vec![dir.clone()];
            match next(5) {
                0 | 1 => {
                    let p = join(names[next(names.len())]);
                    let kind = [Kind::File, Kind::Dir, Kind::Symlink][next(3)];
                    let size = if kind == Kind::Dir {
                        0
                    } else {
                        next(1000) as u64
                    };
                    m.entry(p).or_insert((kind, size));
                }
                2 => {
                    let p = join(names[next(names.len())]);
                    let sub = format!("{p}/");
                    m.retain(|k, _| *k != p && !k.starts_with(&sub));
                }
                3 => {
                    // Move an entry (with its subtree) to another directory under a new name.
                    let kids: Vec<String> = m
                        .keys()
                        .filter(|k| k.rsplit_once('/').map_or("", |x| x.0) == dir)
                        .cloned()
                        .collect();
                    if let Some(from) = kids.get(next(kids.len().max(1))).cloned() {
                        let to_dir = dirs[next(dirs.len())].clone();
                        let to = if to_dir.is_empty() {
                            names[next(names.len())].to_string()
                        } else {
                            format!("{to_dir}/{}", names[next(names.len())])
                        };
                        let fsub = format!("{from}/");
                        if !m.contains_key(&to) && to != from && !to.starts_with(&fsub) {
                            let moved: Vec<(String, (Kind, u64))> = m
                                .iter()
                                .filter(|(k, _)| **k == from || k.starts_with(&fsub))
                                .map(|(k, v)| (format!("{to}{}", &k[from.len()..]), *v))
                                .collect();
                            m.retain(|k, _| *k != from && !k.starts_with(&fsub));
                            m.extend(moved);
                            touched.push(to_dir);
                        }
                    }
                }
                _ => {
                    // Resize a file.
                    let files: Vec<String> = m
                        .iter()
                        .filter(|(_, v)| v.0 == Kind::File)
                        .map(|(k, _)| k.clone())
                        .collect();
                    if let Some(f) = files.get(next(files.len().max(1))).cloned() {
                        m.insert(f.clone(), (Kind::File, next(5000) as u64));
                        touched = vec![
                            f.rsplit_once('/')
                                .map_or(String::new(), |x| x.0.to_string()),
                        ];
                    }
                }
            }
            // A touched directory may itself be gone after a move; re-read what still exists.
            touched.retain(|d| d.is_empty() || m.contains_key(d));
            let refs: Vec<&str> = touched.iter().map(String::as_str).collect();
            let (s, r) = update(&snap, &m, &refs);
            snap = s;
            check(&snap, &m);
            added += r.added;
            removed += r.removed;
            max_len = max_len.max(snap.index.len());
        }
        assert!(
            added > 100 && removed > 50 && max_len > 30,
            "{added} {removed} {max_len}"
        );
    }

    /// Cost of one small update on an index of about 1.5 million entries. Run with
    /// `cargo test --release -p everyfile-core --lib -- --ignored --nocapture update_cost`.
    #[test]
    #[ignore]
    fn update_cost_on_a_large_index() {
        let mut tree = RawTree {
            parent: vec![NONE],
            name_off: vec![0],
            kind: vec![Kind::Dir as u8],
            names: b"r\0".to_vec(),
            roots: vec![RawRoot {
                id: 0,
                path: ROOT.as_bytes().to_vec(),
            }],
        };
        let push = |tree: &mut RawTree, parent: u32, name: String, kind: Kind| {
            let id = tree.parent.len() as u32;
            tree.parent.push(parent);
            tree.name_off.push(tree.names.len() as u32);
            tree.names.extend_from_slice(name.as_bytes());
            tree.names.push(0);
            tree.kind.push(kind as u8);
            id
        };
        for d in 0..50_000u32 {
            let dir = push(&mut tree, 0, format!("dir{d:05}"), Kind::Dir);
            for f in 0..29u32 {
                push(
                    &mut tree,
                    dir,
                    format!("file{f}-{}.txt", d * 31 + f),
                    Kind::File,
                );
            }
        }
        tree.name_off.push(tree.names.len() as u32);
        let t = Instant::now();
        let ix = Index::build(tree);
        let build = t.elapsed();
        let meta = Meta {
            size: vec![1; ix.len()],
            mtime: vec![0; ix.len()],
        };
        let snap = Snapshot {
            index: Arc::new(ix),
            meta: Some(Arc::new(meta)),
            scanned_at: std::time::UNIX_EPOCH,
        };
        let dir = snap.index.lookup(b"/r/dir12345").unwrap();
        let mut entries: Vec<ListedEntry> = snap
            .index
            .children(dir)
            .iter()
            .skip(1)
            .map(|&c| {
                ListedEntry::new(
                    OsStr::from_bytes(snap.index.name(c)),
                    Kind::File,
                    1,
                    Some(0),
                )
            })
            .collect();
        entries.push(ListedEntry::new("added.txt", Kind::File, 5, Some(0)));
        let listing = DirListing {
            path: PathBuf::from("/r/dir12345"),
            mtime: Some(0),
            entries,
        };
        let t = Instant::now();
        let (next, r) = snap
            .apply_changes([Change::Listed(listing)], &UpdateOptions::default())
            .unwrap();
        let update = t.elapsed();
        assert_eq!((r.added, r.removed), (1, 1));
        eprintln!(
            "{} entries: full build {build:?}, one add + one remove {update:?}",
            next.index.len()
        );
    }
}
