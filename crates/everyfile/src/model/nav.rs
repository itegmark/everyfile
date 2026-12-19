//! The navigation pane's tree (TRD 5.2): sections of roots (pins, Everywhere, devices),
//! each expandable into folders that load on demand.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use everyfile_fs::devices::VolumeKind;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootKind {
    Pin,
    Everywhere,
    Device(VolumeKind),
    /// A file system on a removable drive that is not mounted: a click mounts it (DEV-3).
    /// The UDisks object path.
    Unmounted(String),
    Trash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRoot {
    pub label: String,
    pub path: Option<PathBuf>,
    pub kind: RootKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Children {
    Loading,
    /// Subfolders: (display name, path), sorted.
    Loaded(Vec<(String, PathBuf)>),
    Failed,
}

/// A node is a path under one root; the same folder can appear under several roots.
pub type NodeKey = (usize, PathBuf);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowKind {
    Section(&'static str),
    Root(RootKind),
    Folder,
    /// "Loading…" or "Cannot open" under an expanded node.
    Note(&'static str),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NavRow {
    pub depth: usize,
    pub label: String,
    pub path: Option<PathBuf>,
    pub kind: RowKind,
    /// Root index this row belongs to.
    pub root: usize,
    pub expandable: bool,
    pub expanded: bool,
}

#[derive(Default)]
pub struct NavTree {
    pub pins: Vec<NavRoot>,
    pub devices: Vec<NavRoot>,
    pub expanded: HashSet<NodeKey>,
    pub children: HashMap<PathBuf, Children>,
}

impl NavTree {
    /// All roots in display order: pins, Everywhere, devices, Trash (TRD NAV-1).
    pub fn roots(&self) -> Vec<NavRoot> {
        let mut v = self.pins.clone();
        v.push(NavRoot {
            label: "Everywhere".into(),
            path: None,
            kind: RootKind::Everywhere,
        });
        v.extend(self.devices.iter().cloned());
        v.push(NavRoot {
            label: "Trash".into(),
            path: None,
            kind: RootKind::Trash,
        });
        v
    }

    /// The visible rows, flattened.
    pub fn rows(&self) -> Vec<NavRow> {
        let roots = self.roots();
        let mut out = Vec::new();
        for (i, root) in roots.iter().enumerate() {
            if i == 0 && !self.pins.is_empty() {
                out.push(section("Pinned", i));
            }
            if root.kind == RootKind::Everywhere {
                out.push(section("Search", i));
            }
            if matches!(root.kind, RootKind::Device(_)) && i == self.pins.len() + 1 {
                out.push(section("Devices", i));
            }
            let expanded = root
                .path
                .as_ref()
                .is_some_and(|p| self.expanded.contains(&(i, p.clone())));
            out.push(NavRow {
                depth: 0,
                label: root.label.clone(),
                path: root.path.clone(),
                kind: RowKind::Root(root.kind.clone()),
                root: i,
                expandable: root.path.is_some(),
                expanded,
            });
            if let (true, Some(p)) = (expanded, &root.path) {
                self.push_children(&mut out, i, p, 1);
            }
        }
        out
    }

    fn push_children(&self, out: &mut Vec<NavRow>, root: usize, dir: &PathBuf, depth: usize) {
        match self.children.get(dir) {
            None | Some(Children::Loading) => out.push(note("Loading…", root, depth)),
            Some(Children::Failed) => out.push(note("Cannot open", root, depth)),
            Some(Children::Loaded(kids)) => {
                for (name, path) in kids {
                    let key = (root, path.clone());
                    let expanded = self.expanded.contains(&key);
                    let known_empty = matches!(self.children.get(path), Some(Children::Loaded(k)) if k.is_empty());
                    out.push(NavRow {
                        depth,
                        label: name.clone(),
                        path: Some(path.clone()),
                        kind: RowKind::Folder,
                        root,
                        expandable: !known_empty,
                        expanded,
                    });
                    if expanded {
                        self.push_children(out, root, path, depth + 1);
                    }
                }
            }
        }
    }

    /// Expands or collapses a node; returns the folder to load if its children are unknown.
    pub fn toggle(&mut self, key: NodeKey) -> Option<PathBuf> {
        if self.expanded.remove(&key) {
            return None;
        }
        let path = key.1.clone();
        self.expanded.insert(key);
        (!self.children.contains_key(&path)).then(|| {
            self.children.insert(path.clone(), Children::Loading);
            path
        })
    }

    /// Expands every ancestor of `target` under the root that contains it most closely,
    /// so the tree reveals the current folder (TRD NAV-6). Returns folders to load and the
    /// root used.
    pub fn reveal(&mut self, target: &std::path::Path) -> (Vec<PathBuf>, Option<usize>) {
        let roots = self.roots();
        let best = roots
            .iter()
            .enumerate()
            .filter_map(|(i, r)| {
                r.path
                    .as_ref()
                    .filter(|p| target.starts_with(p))
                    .map(|p| (i, p.clone()))
            })
            .max_by_key(|(_, p)| p.components().count());
        let Some((root, root_path)) = best else {
            return (Vec::new(), None);
        };
        let mut load = Vec::new();
        let mut cur = root_path.clone();
        let rel: Vec<_> = target
            .strip_prefix(&root_path)
            .unwrap()
            .components()
            .collect();
        // Expand the root and each ancestor, not the target itself.
        let mut chain = vec![cur.clone()];
        for c in rel.iter().take(rel.len().saturating_sub(1)) {
            cur.push(c);
            chain.push(cur.clone());
        }
        if rel.is_empty() {
            chain.clear();
        }
        for p in chain {
            self.expanded.insert((root, p.clone()));
            if !self.children.contains_key(&p) {
                self.children.insert(p.clone(), Children::Loading);
                load.push(p);
            }
        }
        (load, Some(root))
    }

    /// Folders whose children are shown (to watch them, TRD NAV-9).
    pub fn shown_dirs(&self) -> HashSet<PathBuf> {
        self.expanded.iter().map(|(_, p)| p.clone()).collect()
    }
}

fn section(name: &'static str, root: usize) -> NavRow {
    NavRow {
        depth: 0,
        label: name.into(),
        path: None,
        kind: RowKind::Section(name),
        root,
        expandable: false,
        expanded: false,
    }
}

fn note(text: &'static str, root: usize, depth: usize) -> NavRow {
    NavRow {
        depth,
        label: text.into(),
        path: None,
        kind: RowKind::Note(text),
        root,
        expandable: false,
        expanded: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> NavTree {
        NavTree {
            pins: vec![NavRoot {
                label: "Home".into(),
                path: Some("/home/u".into()),
                kind: RootKind::Pin,
            }],
            devices: vec![NavRoot {
                label: "File system".into(),
                path: Some("/".into()),
                kind: RootKind::Device(VolumeKind::Root),
            }],
            ..NavTree::default()
        }
    }

    #[test]
    fn expand_load_and_flatten() {
        let mut t = tree();
        assert_eq!(t.toggle((0, "/home/u".into())), Some("/home/u".into()));
        let rows = t.rows();
        assert!(rows.iter().any(|r| r.kind == RowKind::Note("Loading…")));
        t.children.insert(
            "/home/u".into(),
            Children::Loaded(vec![("Docs".into(), "/home/u/Docs".into())]),
        );
        let rows = t.rows();
        let labels: Vec<_> = rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Pinned",
                "Home",
                "Docs",
                "Search",
                "Everywhere",
                "Devices",
                "File system",
                "Trash"
            ]
        );
        assert_eq!(
            t.toggle((0, "/home/u".into())),
            None,
            "collapse loads nothing"
        );
    }

    #[test]
    fn reveal_uses_the_closest_root() {
        let mut t = tree();
        let (load, root) = t.reveal(std::path::Path::new("/home/u/Docs/a"));
        assert_eq!(root, Some(0), "Home is closer than /");
        assert_eq!(
            load,
            vec![PathBuf::from("/home/u"), PathBuf::from("/home/u/Docs")]
        );
        let (load, root) = t.reveal(std::path::Path::new("/etc"));
        assert_eq!(root, Some(2));
        assert_eq!(load, vec![PathBuf::from("/")]);
    }
}
