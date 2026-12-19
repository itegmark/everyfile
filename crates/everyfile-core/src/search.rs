//! Running a [`Query`] over an [`Index`].
//!
//! Every search is a full scan; there is no inverted index to keep in sync, and none is
//! needed. When the query has a plain name term (the "driver"), the scan is a SIMD
//! `memmem` over the folded name arena, split into chunks on name boundaries and run on
//! all cores; each hit is mapped back to its entry with a binary search over the name
//! offsets, then checked against the remaining terms. Other queries evaluate every entry,
//! still in parallel. Results come back in ascending id order and are then put in the
//! requested order using the precomputed name and path rankings.

use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;

use crate::index::{Index, join_into};
use crate::meta::Meta;
use crate::query::{Atom, Query};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SortKey {
    #[default]
    Name,
    Path,
    Size,
    Modified,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Sort {
    pub key: SortKey,
    pub descending: bool,
}

/// The search was stopped through its cancel flag.
#[derive(Debug)]
pub struct Cancelled;

const CHUNK: usize = 1 << 15;

/// Returns the ids of all entries matching `query`, in `sort` order.
///
/// Runs on the current rayon pool. `cancel` is checked between chunks, so a stale search
/// stops within a fraction of a millisecond. Sorting by size or date needs `meta`; without
/// it those orders fall back to name order.
pub fn search(
    index: &Index,
    meta: Option<&Meta>,
    query: &Query,
    sort: Sort,
    cancel: &AtomicBool,
) -> Result<Vec<u32>, Cancelled> {
    let matched = if query.is_empty() {
        None
    } else {
        Some(find(index, meta, query, cancel)?)
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled);
    }
    let mut ids = order(index, meta, matched, sort.key);
    if sort.descending {
        ids.reverse();
    }
    Ok(ids)
}

/// Where a search looks, in path ranks (see [`Index::subtree_ranks`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Scope {
    /// Only entries whose path rank lies in this range; `None` searches everything.
    pub within: Option<std::ops::Range<u32>>,
    /// Path-rank ranges to leave out (for example trash folders).
    pub exclude: Vec<std::ops::Range<u32>>,
}

impl Scope {
    pub fn everything() -> Scope {
        Scope::default()
    }

    fn keeps(&self, rank: u32) -> bool {
        self.within.as_ref().is_none_or(|r| r.contains(&rank))
            && !self.exclude.iter().any(|r| r.contains(&rank))
    }
}

/// [`search`] limited to a [`Scope`]. An empty query lists the whole scope (a flat view).
/// A small scope is evaluated entry by entry instead of scanning the whole name arena.
pub fn search_in(
    index: &Index,
    meta: Option<&Meta>,
    query: &Query,
    sort: Sort,
    scope: &Scope,
    cancel: &AtomicBool,
) -> Result<Vec<u32>, Cancelled> {
    if scope.within.is_none() && scope.exclude.is_empty() {
        return search(index, meta, query, sort, cancel);
    }
    let n = index.len();
    let keep = |id: &u32| scope.keeps(index.path_rank(*id));
    let matched: Vec<u32> = match &scope.within {
        Some(r) if query.is_empty() => {
            let r = r.start as usize..(r.end as usize).min(n);
            index.by_path[r].par_iter().copied().filter(keep).collect()
        }
        Some(r) if (r.end.saturating_sub(r.start) as usize) < n / 8 => {
            let r = r.start as usize..(r.end as usize).min(n);
            let parts: Vec<Option<Vec<u32>>> = index.by_path[r]
                .par_chunks(CHUNK)
                .map(|ids| {
                    if cancel.load(Ordering::Relaxed) {
                        return None;
                    }
                    let mut ev = Evaluator::new(index, meta);
                    Some(
                        ids.iter()
                            .copied()
                            .filter(|&id| keep(&id) && ev.matches(query, id, None))
                            .collect(),
                    )
                })
                .collect();
            if parts.iter().any(Option::is_none) {
                return Err(Cancelled);
            }
            parts.into_iter().flatten().flatten().collect()
        }
        _ if query.is_empty() => (0..n as u32).into_par_iter().filter(keep).collect(),
        _ => {
            let mut ids = find(index, meta, query, cancel)?;
            ids.retain(keep);
            ids
        }
    };
    if cancel.load(Ordering::Relaxed) {
        return Err(Cancelled);
    }
    let mut ids = order(index, meta, Some(matched), sort.key);
    if sort.descending {
        ids.reverse();
    }
    Ok(ids)
}

fn find(
    index: &Index,
    meta: Option<&Meta>,
    query: &Query,
    cancel: &AtomicBool,
) -> Result<Vec<u32>, Cancelled> {
    let n = index.len();
    let parts: Vec<Option<Vec<u32>>> = (0..n.div_ceil(CHUNK))
        .into_par_iter()
        .map(|c| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let lo = c * CHUNK;
            let hi = (lo + CHUNK).min(n);
            let mut ev = Evaluator::new(index, meta);
            let mut out = Vec::new();
            match &query.driver {
                Some(d) => {
                    let hay = if d.match_case {
                        &index.names
                    } else {
                        &index.folded
                    };
                    // offs[i] is where entry lo + i starts; offs[hi - lo] ends the chunk.
                    let offs = &index.name_off[lo..=hi];
                    let end = offs[hi - lo] as usize;
                    let mut pos = offs[0] as usize;
                    let mut cur = 0usize;
                    while let Some(found) = d.finder.find(&hay[pos..end]) {
                        let at = pos + found;
                        cur += offs[cur..].partition_point(|&o| o as usize <= at) - 1;
                        let id = (lo + cur) as u32;
                        let skip = d.sufficient.then_some(d.term);
                        if ev.matches(query, id, skip) {
                            out.push(id);
                        }
                        // Continue after this name: one hit per entry is enough.
                        cur += 1;
                        pos = offs[cur] as usize;
                        if pos >= end {
                            break;
                        }
                    }
                }
                None => {
                    for id in lo as u32..hi as u32 {
                        if ev.matches(query, id, None) {
                            out.push(id);
                        }
                    }
                }
            }
            Some(out)
        })
        .collect();
    if cancel.load(Ordering::Relaxed) || parts.iter().any(Option::is_none) {
        return Err(Cancelled);
    }
    Ok(parts.into_iter().flatten().flatten().collect())
}

/// Puts `matched` (ascending ids; `None` = everything) into `key` order.
fn order(index: &Index, meta: Option<&Meta>, matched: Option<Vec<u32>>, key: SortKey) -> Vec<u32> {
    let n = index.len();
    let (perm, rank) = match (key, meta) {
        (SortKey::Name, _) | (SortKey::Size | SortKey::Modified, None) => {
            (&index.by_name, &index.name_rank)
        }
        (SortKey::Path, _) => (&index.by_path, &index.path_rank),
        (SortKey::Size, Some(m)) => {
            let mut ids = matched.unwrap_or_else(|| (0..n as u32).collect());
            ids.par_sort_unstable_by_key(|&id| (m.size[id as usize], index.name_rank[id as usize]));
            return ids;
        }
        (SortKey::Modified, Some(m)) => {
            let mut ids = matched.unwrap_or_else(|| (0..n as u32).collect());
            ids.par_sort_unstable_by_key(|&id| {
                (m.mtime[id as usize], index.name_rank[id as usize])
            });
            return ids;
        }
    };
    match matched {
        None => perm.clone(),
        // Many hits: filter the precomputed order through a bitmap, O(n) and parallel.
        Some(ids) if ids.len() > n / 16 => {
            let mut bits = vec![0u64; n.div_ceil(64)];
            for &id in &ids {
                bits[id as usize / 64] |= 1 << (id % 64);
            }
            perm.par_iter()
                .copied()
                .filter(|&id| bits[id as usize / 64] & (1 << (id % 64)) != 0)
                .collect()
        }
        // Few hits: sort them by their rank.
        Some(mut ids) => {
            ids.par_sort_unstable_by_key(|&id| rank[id as usize]);
            ids
        }
    }
}

/// Checks terms against one entry, reusing a path buffer across entries.
struct Evaluator<'a> {
    index: &'a Index,
    meta: Option<&'a Meta>,
    path: Vec<u8>,
    /// (id, folded) the buffer currently holds.
    path_of: Option<(u32, bool)>,
}

impl<'a> Evaluator<'a> {
    fn new(index: &'a Index, meta: Option<&'a Meta>) -> Self {
        Evaluator {
            index,
            meta,
            path: Vec::new(),
            path_of: None,
        }
    }

    fn matches(&mut self, query: &Query, id: u32, skip: Option<usize>) -> bool {
        for (i, term) in query.terms.iter().enumerate() {
            if Some(i) == skip {
                continue;
            }
            let any = term.alts.iter().any(|a| self.atom(a, id));
            if any == term.negate {
                return false;
            }
        }
        true
    }

    fn full_path(&mut self, id: u32, folded: bool) -> &[u8] {
        if self.path_of != Some((id, folded)) {
            self.path.clear();
            if folded {
                join_into(
                    self.index.folded_folder(id),
                    self.index.folded_name(id),
                    &mut self.path,
                );
            } else {
                join_into(self.index.folder(id), self.index.name(id), &mut self.path);
            }
            self.path_of = Some((id, folded));
        }
        &self.path
    }

    fn atom(&mut self, atom: &Atom, id: u32) -> bool {
        let index = self.index;
        match atom {
            Atom::Sub {
                finder,
                match_case,
                path,
            } => {
                let hay = match (*path, *match_case) {
                    (false, true) => index.name(id),
                    (false, false) => index.folded_name(id),
                    (true, mc) => self.full_path(id, !mc),
                };
                finder.find(hay).is_some()
            }
            Atom::Exact { name, match_case } => {
                let have = if *match_case {
                    index.name(id)
                } else {
                    index.folded_name(id)
                };
                have == name.as_slice()
            }
            Atom::Re { re, path } => {
                if *path {
                    re.is_match(self.full_path(id, false))
                } else {
                    re.is_match(index.name(id))
                }
            }
            Atom::Glob { pieces, match_case } => {
                let name = if *match_case {
                    index.name(id)
                } else {
                    index.folded_name(id)
                };
                glob_match(pieces, name)
            }
            Atom::Ext(exts) => {
                if index.is_dir(id) {
                    return false;
                }
                let name = index.folded_name(id);
                match memchr::memrchr(b'.', name) {
                    Some(dot) if dot > 0 => exts.iter().any(|e| e.as_slice() == &name[dot + 1..]),
                    _ => false,
                }
            }
            Atom::Files => !index.is_dir(id),
            Atom::Folders => index.is_dir(id),
            Atom::Size(lo, hi) => self.meta.is_some_and(|m| (*lo..=*hi).contains(&m.size(id))),
            Atom::And(all) => all.iter().all(|a| self.atom(a, id)),
        }
    }
}

/// Matches `pieces` (a pattern split on `*`) against the whole of `name`.
fn glob_match(pieces: &[memchr::memmem::Finder<'static>], name: &[u8]) -> bool {
    let (first, rest) = match pieces.split_first() {
        Some(x) => x,
        None => return name.is_empty(),
    };
    let Some((last, middle)) = rest.split_last() else {
        return name == first.needle();
    };
    let (head, tail) = (first.needle(), last.needle());
    if name.len() < head.len() + tail.len() || !name.starts_with(head) || !name.ends_with(tail) {
        return false;
    }
    let mut hay = &name[head.len()..name.len() - tail.len()];
    for piece in middle {
        match piece.find(hay) {
            Some(at) => hay = &hay[at + piece.needle().len()..],
            None => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::glob_match;
    use memchr::memmem::Finder;

    fn m(pattern: &str, name: &str) -> bool {
        let pieces: Vec<_> = pattern
            .split('*')
            .map(|p| Finder::new(p.as_bytes()).into_owned())
            .collect();
        glob_match(&pieces, name.as_bytes())
    }

    #[test]
    fn globs() {
        assert!(m("*.rs", "main.rs"));
        assert!(!m("*.rs", "main.rsx"));
        assert!(m("a*b*c", "a-b-c"));
        assert!(m("a*b*c", "abc"));
        assert!(!m("a*b*c", "acb"));
        assert!(!m("ab*ba", "aba"), "head and tail may not overlap");
        assert!(m("*", "anything"));
        assert!(m("**x", "x"));
        assert!(m("x*", "x"));
    }
}
