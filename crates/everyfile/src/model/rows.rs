//! What the file list shows: a folder listing or a set of search results, in one shape, so
//! the same details view, selection and commands work on both (TRD SRC-7).

use std::cmp::Ordering;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use everyfile_core::{Highlight, Snapshot};
use everyfile_fs::listing::{Entry, Kind};
use everyfile_fs::mime::{self, Category};
use everyfile_fs::{lossy, natural, path_from_bytes};
use serde::{Deserialize, Serialize};

/// The columns of the details view (TRD LST-1).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Col {
    Name,
    /// The containing folder; search results only.
    Folder,
    Modified,
    Type,
    Size,
    Created,
    Permissions,
    /// When an item was trashed; Trash view only.
    Deleted,
}

/// What a list shows, which decides its columns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListKind {
    Folder,
    Results,
    Trash,
}

impl Col {
    pub const ALL: [Col; 8] = [
        Col::Name,
        Col::Folder,
        Col::Modified,
        Col::Type,
        Col::Size,
        Col::Created,
        Col::Permissions,
        Col::Deleted,
    ];

    /// The header text; in the Trash view Folder is the original location.
    pub fn title_in(self, kind: ListKind) -> &'static str {
        match (self, kind) {
            (Col::Folder, ListKind::Trash) => "Original location",
            _ => self.title(),
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Col::Name => "Name",
            Col::Folder => "Folder",
            Col::Modified => "Date modified",
            Col::Type => "Type",
            Col::Size => "Size",
            Col::Created => "Date created",
            Col::Permissions => "Permissions",
            Col::Deleted => "Date deleted",
        }
    }

    pub fn default_width(self) -> f32 {
        match self {
            Col::Name => 320.,
            Col::Folder => 340.,
            Col::Modified => 140.,
            Col::Type => 150.,
            Col::Size => 90.,
            Col::Created => 140.,
            Col::Permissions => 100.,
            Col::Deleted => 140.,
        }
    }

    /// Size and dates sort largest and newest first on the first click (TRD LST-3).
    pub fn descending_first(self) -> bool {
        matches!(
            self,
            Col::Size | Col::Modified | Col::Created | Col::Deleted
        )
    }

    pub fn right_aligned(self) -> bool {
        self == Col::Size
    }

    /// Whether search results can be ordered by this column (TRD SRC-4).
    pub fn sorts_results(self) -> bool {
        matches!(self, Col::Name | Col::Folder | Col::Size | Col::Modified)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SortSpec {
    pub col: Col,
    pub descending: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        SortSpec {
            col: Col::Name,
            descending: false,
        }
    }
}

impl SortSpec {
    /// The engine's sort for a search with this column.
    pub fn engine(self) -> everyfile_core::Sort {
        use everyfile_core::SortKey;
        everyfile_core::Sort {
            key: match self.col {
                Col::Folder => SortKey::Path,
                Col::Size => SortKey::Size,
                Col::Modified => SortKey::Modified,
                _ => SortKey::Name,
            },
            descending: self.descending,
        }
    }

    /// The order after a click on `col`'s header.
    pub fn clicked(self, col: Col) -> SortSpec {
        if self.col == col {
            SortSpec {
                col,
                descending: !self.descending,
            }
        } else {
            SortSpec {
                col,
                descending: col.descending_first(),
            }
        }
    }
}

/// Identifies a row across re-sorts and re-reads, to keep the selection (TRD LST-7).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RowKey {
    Name(Box<[u8]>),
    Id(u32),
}

#[derive(Clone, Default)]
pub enum Source {
    #[default]
    Empty,
    Folder {
        dir: PathBuf,
        entries: Arc<Vec<Entry>>,
    },
    Results {
        snap: Snapshot,
        highlights: Arc<Vec<Highlight>>,
    },
    /// Trashed items, each with its listing entry (TRD TRS-2).
    Trash { items: Arc<Vec<TrashRow>> },
}

#[derive(Clone, Debug)]
pub struct TrashRow {
    pub item: everyfile_fs::trash::TrashItem,
    /// Named by the original name, with the trashed item's metadata.
    pub entry: Entry,
}

/// The rows on screen, in display order.
#[derive(Clone, Default)]
pub struct Rows {
    pub source: Source,
    /// Folder: indices into `entries`. Results: index ids.
    pub order: Arc<Vec<u32>>,
    /// Folder totals from the index, by child name (TRD IDX-1).
    pub dir_sizes: Arc<HashMap<Box<[u8]>, u64>>,
    /// Group headers, when grouped (TRD LST-4); see `model::groups`.
    pub groups: Arc<Vec<super::groups::Group>>,
}

/// Results above this count keep the engine's name order instead of the natural order
/// (TRD ENG-3 fallback).
const NATURAL_LIMIT: usize = 100_000;

/// One row's values, as the view needs them.
pub struct RowView {
    pub name: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub broken_link: bool,
    pub size: Option<u64>,
    pub modified: Option<i64>,
    pub created: Option<i64>,
    pub mode: Option<u32>,
    pub category: Category,
    pub type_text: String,
    pub folder: Option<String>,
    pub hidden: bool,
    pub deleted: Option<i64>,
}

impl Rows {
    pub fn len(&self) -> usize {
        self.order.len()
    }

    pub fn is_empty(&self) -> bool {
        self.order.is_empty()
    }

    /// Builds the rows of a folder listing.
    pub fn folder(
        dir: PathBuf,
        entries: Arc<Vec<Entry>>,
        show_hidden: bool,
        sort: SortSpec,
        dir_sizes: Arc<HashMap<Box<[u8]>, u64>>,
    ) -> Rows {
        let mut order: Vec<u32> = (0..entries.len() as u32)
            .filter(|&i| show_hidden || !entries[i as usize].is_hidden())
            .collect();
        sort_folder(&entries, &dir_sizes, &mut order, sort);
        Rows {
            source: Source::Folder { dir, entries },
            order: Arc::new(order),
            dir_sizes,
            groups: Arc::default(),
        }
    }

    /// Builds the rows of a search: `ids` are in the engine's order for `sort`; folders
    /// move first, and small result sets get the natural name order.
    pub fn results(
        snap: Snapshot,
        ids: Vec<u32>,
        highlights: Vec<Highlight>,
        sort: SortSpec,
    ) -> Rows {
        let index = &snap.index;
        let mut ids = ids;
        if sort.col == Col::Name && ids.len() <= NATURAL_LIMIT {
            ids.sort_by(|&a, &b| {
                let o = natural::compare(index.name(a), index.name(b));
                if sort.descending { o.reverse() } else { o }
            });
        }
        let (mut dirs, files): (Vec<u32>, Vec<u32>) =
            ids.into_iter().partition(|&id| index.is_dir(id));
        dirs.extend(files);
        Rows {
            source: Source::Results {
                snap,
                highlights: Arc::new(highlights),
            },
            order: Arc::new(dirs),
            dir_sizes: Arc::default(),
            groups: Arc::default(),
        }
    }

    /// The rows of the Trash view. `query` filters by name (case-insensitive).
    pub fn trash(items: Arc<Vec<TrashRow>>, query: &str, sort: SortSpec) -> Rows {
        let q = query.to_lowercase();
        let mut order: Vec<u32> = (0..items.len() as u32)
            .filter(|&i| {
                q.is_empty()
                    || lossy(&items[i as usize].entry.name)
                        .to_lowercase()
                        .contains(&q)
            })
            .collect();
        order.sort_by(|&a, &b| {
            let (x, y) = (&items[a as usize], &items[b as usize]);
            let group = y.entry.is_dir_like().cmp(&x.entry.is_dir_like());
            if group != Ordering::Equal {
                return group;
            }
            let by_name = || natural::compare(&x.entry.name, &y.entry.name);
            let key = match sort.col {
                Col::Deleted => x.item.deleted.cmp(&y.item.deleted),
                Col::Folder => x.item.original.cmp(&y.item.original),
                Col::Size => {
                    let s = |r: &TrashRow| r.entry.meta.as_ref().map_or(0, |m| m.size);
                    s(x).cmp(&s(y))
                }
                Col::Type => type_of_entry(&x.entry).1.cmp(&type_of_entry(&y.entry).1),
                _ => by_name(),
            };
            let key = if sort.descending { key.reverse() } else { key };
            key.then_with(by_name)
        });
        Rows {
            source: Source::Trash { items },
            order: Arc::new(order),
            dir_sizes: Arc::default(),
            groups: Arc::default(),
        }
    }

    pub fn entry(&self, row: usize) -> Option<&Entry> {
        match &self.source {
            Source::Folder { entries, .. } => entries.get(*self.order.get(row)? as usize),
            Source::Trash { items } => items.get(*self.order.get(row)? as usize).map(|t| &t.entry),
            _ => None,
        }
    }

    /// The trashed item of a Trash view row.
    pub fn trash_item(&self, row: usize) -> Option<&everyfile_fs::trash::TrashItem> {
        match &self.source {
            Source::Trash { items } => items.get(*self.order.get(row)? as usize).map(|t| &t.item),
            _ => None,
        }
    }

    pub fn name_bytes(&self, row: usize) -> &[u8] {
        match &self.source {
            Source::Folder { entries, .. } => &entries[self.order[row] as usize].name,
            Source::Results { snap, .. } => snap.index.name(self.order[row]),
            Source::Trash { items } => &items[self.order[row] as usize].entry.name,
            Source::Empty => b"",
        }
    }

    pub fn key(&self, row: usize) -> RowKey {
        match &self.source {
            Source::Results { .. } => RowKey::Id(self.order[row]),
            Source::Trash { items } => {
                RowKey::Name(items[self.order[row] as usize].item.name.clone().into())
            }
            _ => RowKey::Name(self.name_bytes(row).into()),
        }
    }

    /// The row's full path (logical for folder views).
    pub fn path(&self, row: usize) -> PathBuf {
        match &self.source {
            Source::Folder { dir, entries } => {
                dir.join(path_from_bytes(&entries[self.order[row] as usize].name))
            }
            Source::Results { snap, .. } => snap.index.full_path(self.order[row]),
            Source::Trash { items } => items[self.order[row] as usize].item.file_path(),
            Source::Empty => PathBuf::new(),
        }
    }

    /// Something that opens by navigating into it.
    pub fn is_dir(&self, row: usize) -> bool {
        match &self.source {
            Source::Folder { entries, .. } => entries[self.order[row] as usize].is_dir_like(),
            Source::Results { snap, .. } => snap.index.is_dir(self.order[row]),
            Source::Trash { items } => items[self.order[row] as usize].entry.is_dir_like(),
            Source::Empty => false,
        }
    }

    pub fn highlights(&self) -> &[Highlight] {
        match &self.source {
            Source::Results { highlights, .. } => highlights,
            _ => &[],
        }
    }

    /// The row's values for display.
    pub fn view(&self, row: usize) -> RowView {
        match &self.source {
            Source::Folder { entries, .. } => {
                let e = &entries[self.order[row] as usize];
                let is_dir = e.is_dir_like();
                let meta = e.meta.as_ref();
                let (category, type_text) = type_of_entry(e);
                RowView {
                    name: lossy(&e.name),
                    is_dir,
                    is_link: e.is_link(),
                    broken_link: e.is_broken_link(),
                    size: if is_dir {
                        self.dir_sizes.get(&e.name).copied()
                    } else {
                        meta.map(|m| m.size)
                    },
                    modified: meta.and_then(|m| m.modified),
                    created: meta.and_then(|m| m.created),
                    mode: meta.map(|m| m.mode),
                    category,
                    type_text,
                    folder: None,
                    hidden: e.is_hidden(),
                    deleted: None,
                }
            }
            Source::Trash { items } => {
                let t = &items[self.order[row] as usize];
                let e = &t.entry;
                let meta = e.meta.as_ref();
                let (category, type_text) = type_of_entry(e);
                RowView {
                    name: lossy(&e.name),
                    is_dir: e.is_dir_like(),
                    is_link: e.is_link(),
                    broken_link: e.is_broken_link(),
                    size: if e.is_dir_like() {
                        None
                    } else {
                        meta.map(|m| m.size)
                    },
                    modified: meta.and_then(|m| m.modified),
                    created: meta.and_then(|m| m.created),
                    mode: meta.map(|m| m.mode),
                    category,
                    type_text,
                    folder: t
                        .item
                        .original
                        .parent()
                        .map(|p| p.to_string_lossy().into_owned()),
                    hidden: false,
                    deleted: t.item.deleted,
                }
            }
            Source::Results { snap, .. } => {
                let id = self.order[row];
                let ix = &snap.index;
                let name = ix.name(id);
                let kind = ix.kind(id);
                let is_dir = kind == everyfile_core::Kind::Dir;
                let (category, type_text) = if is_dir {
                    (Category::Folder, "File folder".to_string())
                } else if kind == everyfile_core::Kind::Symlink {
                    (Category::Other, "Link".to_string())
                } else {
                    let t = mime::file_type(name);
                    (t.category, t.description)
                };
                let meta = snap.meta.as_deref();
                RowView {
                    name: lossy(name),
                    is_dir,
                    is_link: kind == everyfile_core::Kind::Symlink,
                    broken_link: false,
                    size: meta.map(|m| m.size(id)),
                    modified: meta.and_then(|m| m.mtime(id)),
                    created: None,
                    mode: None,
                    category,
                    type_text,
                    folder: Some(lossy(ix.folder(id))),
                    hidden: name.first() == Some(&b'.'),
                    deleted: None,
                }
            }
            Source::Empty => RowView {
                name: String::new(),
                is_dir: false,
                is_link: false,
                broken_link: false,
                size: None,
                modified: None,
                created: None,
                mode: None,
                category: Category::Other,
                type_text: String::new(),
                folder: None,
                hidden: false,
                deleted: None,
            },
        }
    }

    /// The row whose key is `key`, if still present.
    pub fn find(&self, key: &RowKey) -> Option<usize> {
        match key {
            RowKey::Id(id) => self.order.iter().position(|x| x == id),
            RowKey::Name(n) => (0..self.len()).find(|&r| self.name_bytes(r) == &**n),
        }
    }

    /// Keys of the given rows, for restoring a selection after the rows change.
    pub fn keys(&self, rows: impl Iterator<Item = usize>) -> Vec<RowKey> {
        rows.filter(|&r| r < self.len())
            .map(|r| self.key(r))
            .collect()
    }

    /// Positions of `keys` among these rows (missing keys are skipped). Uses a map when
    /// there are many keys.
    pub fn positions(&self, keys: &[RowKey]) -> Vec<usize> {
        if keys.len() <= 8 {
            return keys.iter().filter_map(|k| self.find(k)).collect();
        }
        let wanted: std::collections::HashSet<&RowKey> = keys.iter().collect();
        (0..self.len())
            .filter(|&r| wanted.contains(&self.key(r)))
            .collect()
    }
}

/// The category and Type column text of a listed entry.
pub fn type_of_entry(e: &Entry) -> (Category, String) {
    match e.kind {
        Kind::Dir => (Category::Folder, "File folder".into()),
        Kind::Link {
            target: Some(everyfile_fs::listing::Target::Dir),
        } => (Category::Folder, "Link to folder".into()),
        Kind::Link { target: None } => (Category::Other, "Broken link".into()),
        Kind::Special => (Category::Other, special_type(e)),
        _ => {
            let t = mime::file_type(&e.name);
            if t.mime.is_none() && e.is_executable() {
                (Category::Executable, "Program".into())
            } else {
                (t.category, t.description)
            }
        }
    }
}

fn special_type(e: &Entry) -> String {
    let fmt = e.meta.as_ref().map(|m| m.mode & 0o170000).unwrap_or(0);
    match fmt {
        0o010000 => "Pipe",
        0o140000 => "Socket",
        0o020000 => "Character device",
        0o060000 => "Block device",
        _ => "Special file",
    }
    .into()
}

fn sort_folder(
    entries: &[Entry],
    dir_sizes: &HashMap<Box<[u8]>, u64>,
    order: &mut [u32],
    sort: SortSpec,
) {
    // Type text is computed once per entry when sorting by it.
    let types: Option<Vec<String>> =
        (sort.col == Col::Type).then(|| entries.iter().map(|e| type_of_entry(e).1).collect());
    let size = |e: &Entry| -> u64 {
        if e.is_dir_like() {
            dir_sizes.get(&e.name).copied().unwrap_or(0)
        } else {
            e.meta.as_ref().map_or(0, |m| m.size)
        }
    };
    order.sort_by(|&a, &b| {
        let (ea, eb) = (&entries[a as usize], &entries[b as usize]);
        // Folders first, whatever the direction (TRD LST-3).
        let group = eb.is_dir_like().cmp(&ea.is_dir_like());
        if group != Ordering::Equal {
            return group;
        }
        let by_name = || natural::compare(&ea.name, &eb.name);
        let key = match sort.col {
            Col::Name | Col::Folder => by_name(),
            Col::Size => size(ea).cmp(&size(eb)),
            Col::Modified => key_time(ea, |m| m.modified).cmp(&key_time(eb, |m| m.modified)),
            Col::Created => key_time(ea, |m| m.created).cmp(&key_time(eb, |m| m.created)),
            Col::Type => {
                let t = types.as_ref().unwrap();
                t[a as usize]
                    .to_lowercase()
                    .cmp(&t[b as usize].to_lowercase())
            }
            Col::Permissions => {
                let m = |e: &Entry| e.meta.as_ref().map_or(0, |m| m.mode & 0o7777);
                m(ea).cmp(&m(eb))
            }
            Col::Deleted => Ordering::Equal,
        };
        let key = if sort.descending { key.reverse() } else { key };
        key.then_with(by_name)
    });
}

fn key_time(e: &Entry, f: impl Fn(&everyfile_fs::listing::Meta) -> Option<i64>) -> i64 {
    e.meta.as_ref().and_then(f).unwrap_or(i64::MIN)
}

/// Folder totals for the children of `dir`, from the index (TRD IDX-1, ENG-2). `dir` is the
/// resolved path; empty when the folder is not indexed or sizes are not collected yet.
pub fn index_dir_sizes(snap: &Snapshot, resolved_dir: &Path) -> HashMap<Box<[u8]>, u64> {
    let Some(meta) = snap.meta.as_deref() else {
        return HashMap::new();
    };
    let ix = &snap.index;
    let Some(id) = ix.lookup(everyfile_fs::path_bytes(resolved_dir)) else {
        return HashMap::new();
    };
    ix.children(id)
        .iter()
        .filter(|&&c| ix.is_dir(c))
        .map(|&c| (Box::<[u8]>::from(ix.name(c)), meta.size(c)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use everyfile_fs::listing::Meta;

    fn file(name: &str, size: u64, modified: i64) -> Entry {
        Entry {
            name: name.as_bytes().into(),
            kind: Kind::File,
            meta: Some(Meta {
                size,
                modified: Some(modified),
                ..Meta::default()
            }),
        }
    }

    fn dir(name: &str) -> Entry {
        Entry {
            name: name.as_bytes().into(),
            kind: Kind::Dir,
            meta: Some(Meta::default()),
        }
    }

    fn names(r: &Rows) -> Vec<String> {
        (0..r.len()).map(|i| r.view(i).name).collect()
    }

    #[test]
    fn folders_first_natural_order_and_hidden() {
        let entries = Arc::new(vec![
            file("file10.txt", 5, 3),
            file("file2.txt", 50, 1),
            dir("Zeta"),
            file(".secret", 1, 9),
            dir("alpha"),
        ]);
        let mk =
            |hidden, sort| Rows::folder("/x".into(), entries.clone(), hidden, sort, Arc::default());
        let r = mk(false, SortSpec::default());
        assert_eq!(names(&r), ["alpha", "Zeta", "file2.txt", "file10.txt"]);
        let r = mk(
            true,
            SortSpec {
                col: Col::Name,
                descending: true,
            },
        );
        assert_eq!(
            names(&r),
            ["Zeta", "alpha", "file10.txt", "file2.txt", ".secret"]
        );
        let r = mk(false, SortSpec::default().clicked(Col::Size));
        assert_eq!(
            names(&r),
            ["alpha", "Zeta", "file2.txt", "file10.txt"],
            "largest first"
        );
        let r = mk(false, SortSpec::default().clicked(Col::Modified));
        assert_eq!(names(&r)[2], "file10.txt", "newest first");
        assert_eq!(r.path(2), PathBuf::from("/x/file10.txt"));
        assert_eq!(r.find(&RowKey::Name(b"Zeta".to_vec().into())), Some(1));
    }

    #[test]
    fn header_clicks() {
        let s = SortSpec::default();
        assert!(!s.descending);
        let s = s.clicked(Col::Name);
        assert!(s.descending, "second click reverses");
        let s = s.clicked(Col::Size);
        assert!(
            s.descending && s.col == Col::Size,
            "size starts largest first"
        );
        let s = s.clicked(Col::Type);
        assert!(!s.descending);
    }
}
