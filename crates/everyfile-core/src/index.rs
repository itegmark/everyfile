use std::cmp::Ordering;
use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use rayon::prelude::*;

use crate::fold;
use crate::scan::RawTree;

/// Marks "no entry": the parent of a root, or the directory slot of a non-directory.
pub const NONE: u32 = u32::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    File = 0,
    Dir = 1,
    Symlink = 2,
    /// Sockets, FIFOs, device nodes.
    Other = 3,
}

impl Kind {
    pub(crate) fn from_u8(v: u8) -> Kind {
        match v {
            0 => Kind::File,
            1 => Kind::Dir,
            2 => Kind::Symlink,
            _ => Kind::Other,
        }
    }
}

/// A scan root: the entry for the root directory itself and the path it was found at.
#[derive(Clone, Debug)]
pub struct Root {
    pub id: u32,
    /// Full path of the root directory, without a trailing slash (except `/`).
    pub path: Vec<u8>,
    /// The folder that contains the root (`""` for `/`), raw and folded.
    pub(crate) parent_path: Vec<u8>,
    pub(crate) parent_path_folded: Vec<u8>,
}

/// The searchable index. Every entry (file, directory, link) has an id `0..len()`.
///
/// Storage is columnar and flat: names live back to back in one arena, separated by
/// NUL bytes, so a substring search is a single `memmem` pass over contiguous memory.
/// `folded` is the same arena case-folded with [`fold`], which keeps every byte offset.
#[derive(Default)]
pub struct Index {
    pub(crate) parent: Vec<u32>,
    /// `name_off[id]..name_off[id + 1] - 1` is the name of `id`; the last byte is its NUL.
    pub(crate) name_off: Vec<u32>,
    pub(crate) kind: Vec<u8>,
    pub(crate) names: Vec<u8>,
    pub(crate) folded: Vec<u8>,
    /// All ids in name order, and each id's position in that order.
    pub(crate) by_name: Vec<u32>,
    pub(crate) name_rank: Vec<u32>,
    /// All ids in full-path order (a depth-first walk with sorted children).
    pub(crate) by_path: Vec<u32>,
    pub(crate) path_rank: Vec<u32>,
    /// Directory slot of each entry (`NONE` for non-directories), and the reverse map.
    pub(crate) dir_slot: Vec<u32>,
    pub(crate) dir_entry: Vec<u32>,
    /// Full path of each directory slot, as a span of `dir_paths` / `dir_paths_folded`.
    pub(crate) dir_path_start: Vec<u32>,
    pub(crate) dir_path_len: Vec<u32>,
    pub(crate) dir_paths: Vec<u8>,
    pub(crate) dir_paths_folded: Vec<u8>,
    /// Children of each directory slot, sorted by name: `children[child_off[s]..child_off[s + 1]]`.
    pub(crate) child_off: Vec<u32>,
    pub(crate) children: Vec<u32>,
    pub(crate) roots: Vec<Root>,
}

impl Index {
    /// Builds the derived structures (orderings, directory paths, child lists) from a scan.
    pub fn build(raw: RawTree) -> Index {
        let RawTree {
            parent,
            name_off,
            kind,
            names,
            roots: raw_roots,
        } = raw;
        let n = parent.len();
        let folded = fold_arena(&names, &name_off);

        let mut idx = Index {
            parent,
            name_off,
            kind,
            names,
            folded,
            ..Index::default()
        };

        let mut by_name: Vec<u32> = (0..n as u32).collect();
        by_name.par_sort_unstable_by(|&a, &b| idx.cmp_names(a, b));

        let roots: Vec<Root> = raw_roots
            .into_iter()
            .map(|r| {
                let parent_path = parent_of(&r.path).to_vec();
                Root {
                    id: r.id,
                    parent_path_folded: fold::fold(&parent_path),
                    parent_path,
                    path: r.path,
                }
            })
            .collect();
        idx.derive(by_name, roots);
        idx
    }

    /// Fills in every derived structure (ranks, child lists, path order, directory paths)
    /// from the base columns (`parent`, `name_off`, `kind`, `names`, `folded`), the name
    /// order and the roots. Shared by [`Index::build`] and the incremental update (TRD
    /// ENG-5), so both produce exactly the same arrays for the same entries.
    pub(crate) fn derive(&mut self, by_name: Vec<u32>, mut roots: Vec<Root>) {
        let idx = self;
        let n = idx.parent.len();
        debug_assert_eq!(by_name.len(), n);
        idx.name_rank = invert(&by_name);
        idx.by_name = by_name;

        let mut dir_slot = vec![NONE; n];
        let mut dir_entry = Vec::new();
        for (id, &k) in idx.kind.iter().enumerate() {
            if k == Kind::Dir as u8 {
                dir_slot[id] = dir_entry.len() as u32;
                dir_entry.push(id as u32);
            }
        }
        let nd = dir_entry.len();

        // Child lists: count, prefix-sum, then fill in name order so each list comes out sorted.
        let mut child_off = vec![0u32; nd + 1];
        for &p in &idx.parent {
            if p != NONE {
                child_off[dir_slot[p as usize] as usize + 1] += 1;
            }
        }
        for s in 0..nd {
            child_off[s + 1] += child_off[s];
        }
        let mut cursor = child_off[..nd].to_vec();
        let mut children = vec![0u32; child_off[nd] as usize];
        for &id in &idx.by_name {
            let p = idx.parent[id as usize];
            if p != NONE {
                let s = dir_slot[p as usize] as usize;
                children[cursor[s] as usize] = id;
                cursor[s] += 1;
            }
        }
        idx.dir_slot = dir_slot;
        idx.dir_entry = dir_entry;
        idx.child_off = child_off;
        idx.children = children;

        roots.sort_by(|a, b| a.path.cmp(&b.path));
        idx.roots = roots;

        // Path order: depth-first, children already sorted by name.
        let mut by_path = Vec::with_capacity(n);
        let mut stack: Vec<u32> = idx.roots.iter().rev().map(|r| r.id).collect();
        while let Some(id) = stack.pop() {
            by_path.push(id);
            let s = idx.dir_slot[id as usize];
            if s != NONE {
                stack.extend(idx.children_of_slot(s).iter().rev());
            }
        }
        debug_assert_eq!(by_path.len(), n, "every entry is reachable from a root");
        idx.path_rank = invert(&by_path);
        idx.by_path = by_path;

        // Directory paths, built in path order so a parent's path always exists first.
        let mut dir_path_start = vec![0u32; nd];
        let mut dir_path_len = vec![0u32; nd];
        let mut dir_paths = Vec::new();
        let mut dir_paths_folded = Vec::new();
        for &id in &idx.by_path {
            let s = idx.dir_slot[id as usize];
            if s == NONE {
                continue;
            }
            let start = dir_paths.len();
            let p = idx.parent[id as usize];
            if p == NONE {
                let root = idx.root_of(id).expect("entry without parent is a root");
                dir_paths.extend_from_slice(&root.path);
                dir_paths_folded.extend_from_slice(&fold::fold(&root.path));
            } else {
                let ps = idx.dir_slot[p as usize] as usize;
                let a = dir_path_start[ps] as usize;
                let l = dir_path_len[ps] as usize;
                dir_paths.extend_from_within(a..a + l);
                dir_paths_folded.extend_from_within(a..a + l);
                if !dir_paths.ends_with(b"/") {
                    dir_paths.push(b'/');
                    dir_paths_folded.push(b'/');
                }
                dir_paths.extend_from_slice(idx.name(id));
                dir_paths_folded.extend_from_slice(idx.folded_name(id));
            }
            dir_path_start[s as usize] = start as u32;
            dir_path_len[s as usize] = (dir_paths.len() - start) as u32;
        }
        idx.dir_path_start = dir_path_start;
        idx.dir_path_len = dir_path_len;
        idx.dir_paths = dir_paths;
        idx.dir_paths_folded = dir_paths_folded;
    }

    pub(crate) fn cmp_names(&self, a: u32, b: u32) -> Ordering {
        self.folded_name(a)
            .cmp(self.folded_name(b))
            .then_with(|| self.name(a).cmp(self.name(b)))
            .then(a.cmp(&b))
    }

    pub fn len(&self) -> usize {
        self.parent.len()
    }

    pub fn is_empty(&self) -> bool {
        self.parent.is_empty()
    }

    pub fn dir_count(&self) -> usize {
        self.dir_entry.len()
    }

    pub fn roots(&self) -> &[Root] {
        &self.roots
    }

    /// The entry's file name, as raw bytes.
    #[inline]
    pub fn name(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.names[self.name_off[i] as usize..self.name_off[i + 1] as usize - 1]
    }

    /// The entry's file name, case-folded (same length as [`Index::name`]).
    #[inline]
    pub fn folded_name(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.folded[self.name_off[i] as usize..self.name_off[i + 1] as usize - 1]
    }

    /// The entry's name followed by its NUL terminator, ready for `*at` syscalls.
    #[inline]
    pub(crate) fn name_with_nul(&self, id: u32) -> &[u8] {
        let i = id as usize;
        &self.names[self.name_off[i] as usize..self.name_off[i + 1] as usize]
    }

    #[inline]
    pub fn kind(&self, id: u32) -> Kind {
        Kind::from_u8(self.kind[id as usize])
    }

    #[inline]
    pub fn is_dir(&self, id: u32) -> bool {
        self.kind[id as usize] == Kind::Dir as u8
    }

    pub fn parent(&self, id: u32) -> Option<u32> {
        let p = self.parent[id as usize];
        (p != NONE).then_some(p)
    }

    pub fn by_name(&self) -> &[u32] {
        &self.by_name
    }

    pub fn by_path(&self) -> &[u32] {
        &self.by_path
    }

    #[inline]
    pub fn name_rank(&self, id: u32) -> u32 {
        self.name_rank[id as usize]
    }

    #[inline]
    pub fn path_rank(&self, id: u32) -> u32 {
        self.path_rank[id as usize]
    }

    pub(crate) fn root_of(&self, id: u32) -> Option<&Root> {
        self.roots.iter().find(|r| r.id == id)
    }

    fn children_of_slot(&self, s: u32) -> &[u32] {
        let s = s as usize;
        &self.children[self.child_off[s] as usize..self.child_off[s + 1] as usize]
    }

    /// The children of a directory, sorted by name (empty for non-directories).
    pub fn children(&self, id: u32) -> &[u32] {
        match self.dir_slot[id as usize] {
            NONE => &[],
            s => self.children_of_slot(s),
        }
    }

    fn dir_span(&self, slot: u32) -> std::ops::Range<usize> {
        let a = self.dir_path_start[slot as usize] as usize;
        a..a + self.dir_path_len[slot as usize] as usize
    }

    /// Full path of a directory entry. Panics if `id` is not a directory.
    pub fn dir_path(&self, id: u32) -> &[u8] {
        &self.dir_paths[self.dir_span(self.dir_slot[id as usize])]
    }

    /// The folder containing the entry, as shown in a "Path" column.
    pub fn folder(&self, id: u32) -> &[u8] {
        match self.parent[id as usize] {
            NONE => self.root_of(id).map_or(&[][..], |r| &r.parent_path),
            p => &self.dir_paths[self.dir_span(self.dir_slot[p as usize])],
        }
    }

    /// [`Index::folder`], case-folded.
    pub fn folded_folder(&self, id: u32) -> &[u8] {
        match self.parent[id as usize] {
            NONE => self.root_of(id).map_or(&[][..], |r| &r.parent_path_folded),
            p => &self.dir_paths_folded[self.dir_span(self.dir_slot[p as usize])],
        }
    }

    /// Writes the entry's full path into `buf` (replacing its contents).
    pub fn full_path_into(&self, id: u32, buf: &mut Vec<u8>) {
        buf.clear();
        join_into(self.folder(id), self.name(id), buf);
    }

    /// Writes the entry's case-folded full path into `buf` (replacing its contents).
    pub fn folded_full_path_into(&self, id: u32, buf: &mut Vec<u8>) {
        buf.clear();
        join_into(self.folded_folder(id), self.folded_name(id), buf);
    }

    pub fn full_path(&self, id: u32) -> PathBuf {
        let mut buf = Vec::new();
        self.full_path_into(id, &mut buf);
        PathBuf::from(OsStr::from_bytes(&buf))
    }

    /// The path ranks of `id` and everything below it: a subtree is one contiguous run of
    /// [`Index::by_path`], ending where the next sibling of `id` (or of its nearest ancestor
    /// that has one) begins. O(depth × log(children)).
    pub fn subtree_ranks(&self, id: u32) -> std::ops::Range<u32> {
        let start = self.path_rank(id);
        let mut node = id;
        loop {
            match self.parent(node) {
                Some(p) => {
                    let kids = self.children(p);
                    // Children were filled in name order, so their name ranks ascend.
                    let me = self.name_rank(node);
                    let next = kids.partition_point(|&c| self.name_rank(c) <= me);
                    if let Some(&sib) = kids.get(next) {
                        return start..self.path_rank(sib);
                    }
                    node = p;
                }
                None => {
                    let at = self.roots.iter().position(|r| r.id == node);
                    let end = at
                        .and_then(|i| self.roots.get(i + 1))
                        .map_or(self.len() as u32, |r| self.path_rank(r.id));
                    return start..end;
                }
            }
        }
    }

    /// The entry at an absolute path, if it is in the index. `path` must be canonical
    /// (no `.`, `..`, doubled slashes or symbolic links), as the roots are. No allocation
    /// beyond the folded copy of each component: one binary search per component.
    pub fn lookup(&self, path: &[u8]) -> Option<u32> {
        let path = if path.len() > 1 {
            path.strip_suffix(b"/").unwrap_or(path)
        } else {
            path
        };
        // The deepest root that contains `path`.
        let root = self
            .roots
            .iter()
            .filter(|r| {
                path == r.path.as_slice()
                    || (path.starts_with(&r.path)
                        && (r.path.ends_with(b"/") || path.get(r.path.len()) == Some(&b'/')))
            })
            .max_by_key(|r| r.path.len())?;
        let mut cur = root.id;
        let mut folded = Vec::new();
        for comp in path[root.path.len()..].split(|&b| b == b'/') {
            if comp.is_empty() {
                continue;
            }
            folded.clear();
            fold::fold_into(comp, &mut folded);
            let kids = self.children(cur);
            let at = kids.partition_point(|&c| {
                (self.folded_name(c), self.name(c)) < (folded.as_slice(), comp)
            });
            match kids.get(at) {
                Some(&c) if self.name(c) == comp => cur = c,
                _ => return None,
            }
        }
        Some(cur)
    }

    /// Approximate heap memory held by the index, in bytes.
    pub fn memory_bytes(&self) -> usize {
        let u32s = self.parent.len()
            + self.name_off.len()
            + self.by_name.len()
            + self.name_rank.len()
            + self.by_path.len()
            + self.path_rank.len()
            + self.dir_slot.len()
            + self.dir_entry.len()
            + self.dir_path_start.len()
            + self.dir_path_len.len()
            + self.child_off.len()
            + self.children.len();
        u32s * 4
            + self.kind.len()
            + self.names.len()
            + self.folded.len()
            + self.dir_paths.len()
            + self.dir_paths_folded.len()
    }

    /// Checks the invariants the accessors rely on, so a damaged index file is rejected
    /// instead of panicking later.
    pub(crate) fn validate(&self) -> Result<(), String> {
        let n = self.parent.len();
        let nd = self.dir_entry.len();
        let ok = |cond: bool, what: &str| if cond { Ok(()) } else { Err(what.to_string()) };
        ok(self.name_off.len() == n + 1, "name_off length")?;
        ok(self.kind.len() == n, "kind length")?;
        ok(self.folded.len() == self.names.len(), "folded length")?;
        ok(self.name_off.first() == Some(&0), "name_off start")?;
        ok(
            self.name_off.last().map(|&o| o as usize) == Some(self.names.len()),
            "name_off end",
        )?;
        ok(
            self.name_off
                .windows(2)
                .all(|w| w[0] < w[1] && self.names[w[1] as usize - 1] == 0),
            "name_off order",
        )?;
        for v in [
            &self.by_name,
            &self.name_rank,
            &self.by_path,
            &self.path_rank,
            &self.dir_slot,
        ] {
            ok(v.len() == n, "per-entry array length")?;
        }
        for v in [
            &self.by_name,
            &self.name_rank,
            &self.by_path,
            &self.path_rank,
        ] {
            ok(v.iter().all(|&x| (x as usize) < n), "permutation range")?;
        }
        ok(
            self.parent
                .iter()
                .all(|&p| p == NONE || ((p as usize) < n && self.dir_slot[p as usize] != NONE)),
            "parent range",
        )?;
        ok(
            self.dir_slot
                .iter()
                .all(|&s| s == NONE || (s as usize) < nd),
            "dir_slot range",
        )?;
        ok(
            self.dir_entry.iter().all(|&e| (e as usize) < n),
            "dir_entry range",
        )?;
        ok(
            self.dir_path_start.len() == nd && self.dir_path_len.len() == nd,
            "dir path lengths",
        )?;
        ok(
            self.dir_paths.len() == self.dir_paths_folded.len(),
            "dir path arena lengths",
        )?;
        ok(
            self.dir_path_start
                .iter()
                .zip(&self.dir_path_len)
                .all(|(&a, &l)| a as usize + l as usize <= self.dir_paths.len()),
            "dir path spans",
        )?;
        ok(self.child_off.len() == nd + 1, "child_off length")?;
        ok(
            self.child_off.windows(2).all(|w| w[0] <= w[1])
                && self.child_off.last().map(|&o| o as usize) == Some(self.children.len()),
            "child_off order",
        )?;
        ok(
            self.children.iter().all(|&c| (c as usize) < n),
            "children range",
        )?;
        ok(
            self.roots
                .iter()
                .all(|r| (r.id as usize) < n && self.parent[r.id as usize] == NONE),
            "roots",
        )?;
        ok(
            self.parent
                .iter()
                .enumerate()
                .all(|(id, &p)| p != NONE || self.roots.iter().any(|r| r.id as usize == id)),
            "orphan entries",
        )?;
        Ok(())
    }
}

/// `folder` + `/` + `name`, without doubling the slash after `/`.
pub(crate) fn join_into(folder: &[u8], name: &[u8], buf: &mut Vec<u8>) {
    buf.extend_from_slice(folder);
    if !folder.is_empty() && !folder.ends_with(b"/") {
        buf.push(b'/');
    }
    buf.extend_from_slice(name);
}

/// The folder part of an absolute path: `/a/b` → `/a`, `/a` → `/`, `/` → ``.
pub(crate) fn parent_of(path: &[u8]) -> &[u8] {
    if path == b"/" {
        return b"";
    }
    match memchr::memrchr(b'/', path) {
        Some(0) => b"/",
        Some(i) => &path[..i],
        None => b"",
    }
}

/// The last component of an absolute path (`/` for the root itself).
pub(crate) fn file_name_of(path: &[u8]) -> &[u8] {
    if path == b"/" {
        return b"/";
    }
    match memchr::memrchr(b'/', path) {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

fn invert(perm: &[u32]) -> Vec<u32> {
    let mut inv = vec![0u32; perm.len()];
    for (pos, &id) in perm.iter().enumerate() {
        inv[id as usize] = pos as u32;
    }
    inv
}

/// Folds the name arena in parallel, in chunks that start and end on name boundaries.
fn fold_arena(names: &[u8], name_off: &[u32]) -> Vec<u8> {
    const CHUNK: usize = 1 << 16;
    let n = name_off.len().saturating_sub(1);
    let parts: Vec<Vec<u8>> = (0..n.div_ceil(CHUNK))
        .into_par_iter()
        .map(|c| {
            let a = name_off[c * CHUNK] as usize;
            let b = name_off[((c + 1) * CHUNK).min(n)] as usize;
            fold::fold(&names[a..b])
        })
        .collect();
    parts.concat()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_helpers() {
        assert_eq!(parent_of(b"/"), b"");
        assert_eq!(parent_of(b"/usr"), b"/");
        assert_eq!(parent_of(b"/home/user"), b"/home");
        assert_eq!(file_name_of(b"/"), b"/");
        assert_eq!(file_name_of(b"/home/user"), b"user");
        let mut b = Vec::new();
        join_into(b"", b"/", &mut b);
        assert_eq!(b, b"/");
        b.clear();
        join_into(b"/", b"usr", &mut b);
        assert_eq!(b, b"/usr");
        b.clear();
        join_into(b"/usr", b"lib", &mut b);
        assert_eq!(b, b"/usr/lib");
    }
}
