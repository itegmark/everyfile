//! Where a tab is, and its Back and Forward history (TRD TAB-1, ADR-9).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Location {
    /// A folder, by its logical path (links kept, TRD NAV-11).
    Folder(PathBuf),
    /// Search across all indexed roots.
    Everywhere,
    /// Every trash folder's items (TRD TRS-2).
    Trash,
}

impl Location {
    pub fn folder(&self) -> Option<&Path> {
        match self {
            Location::Folder(p) => Some(p),
            Location::Everywhere | Location::Trash => None,
        }
    }

    /// The tab title for this location.
    pub fn title(&self) -> String {
        match self {
            Location::Folder(p) => match p.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => "File system".into(),
            },
            Location::Everywhere => "Everywhere".into(),
            Location::Trash => "Trash".into(),
        }
    }

    /// The parent folder, for Up (TRD NAV-11: the link's parent, not the target's).
    pub fn up(&self) -> Option<Location> {
        self.folder()
            .and_then(Path::parent)
            .map(|p| Location::Folder(p.to_path_buf()))
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct History {
    back: Vec<Location>,
    forward: Vec<Location>,
}

const LIMIT: usize = 200;

impl History {
    /// Records leaving `from` for somewhere new.
    pub fn leave(&mut self, from: Location) {
        if self.back.last() != Some(&from) {
            self.back.push(from);
        }
        if self.back.len() > LIMIT {
            self.back.remove(0);
        }
        self.forward.clear();
    }

    pub fn back(&mut self, current: Location) -> Option<Location> {
        let to = self.back.pop()?;
        self.forward.push(current);
        Some(to)
    }

    pub fn forward(&mut self, current: Location) -> Option<Location> {
        let to = self.forward.pop()?;
        self.back.push(current);
        Some(to)
    }

    pub fn can_back(&self) -> bool {
        !self.back.is_empty()
    }

    pub fn can_forward(&self) -> bool {
        !self.forward.is_empty()
    }

    /// Recent places, newest first, for the history menu.
    pub fn back_list(&self) -> impl Iterator<Item = &Location> {
        self.back.iter().rev()
    }

    pub fn forward_list(&self) -> impl Iterator<Item = &Location> {
        self.forward.iter().rev()
    }

    /// Goes `steps` back (1 = Back) and returns the destination.
    pub fn back_by(&mut self, mut current: Location, steps: usize) -> Option<Location> {
        for _ in 0..steps {
            current = self.back(current)?;
        }
        Some(current)
    }

    pub fn forward_by(&mut self, mut current: Location, steps: usize) -> Option<Location> {
        for _ in 0..steps {
            current = self.forward(current)?;
        }
        Some(current)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(p: &str) -> Location {
        Location::Folder(p.into())
    }

    #[test]
    fn back_and_forward() {
        let mut h = History::default();
        h.leave(f("/a"));
        h.leave(f("/b"));
        // Now at /c.
        assert_eq!(h.back(f("/c")), Some(f("/b")));
        assert_eq!(h.back(f("/b")), Some(f("/a")));
        assert_eq!(h.back(f("/a")), None);
        assert_eq!(h.forward(f("/a")), Some(f("/b")));
        h.leave(f("/b"));
        assert!(!h.can_forward(), "going somewhere new clears Forward");
        assert_eq!(h.back_by(f("/d"), 2), Some(f("/a")));
    }

    #[test]
    fn up_and_titles() {
        assert_eq!(f("/home/u/x").up(), Some(f("/home/u")));
        assert_eq!(f("/").up(), None);
        assert_eq!(f("/").title(), "File system");
        assert_eq!(Location::Everywhere.up(), None);
    }
}
