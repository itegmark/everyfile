//! Application settings (`~/.config/everyfile/settings.toml`, TRD CFG-2) and session state
//! (`$XDG_STATE_HOME/everyfile/state.toml`, TRD CFG-3). The index configuration stays in
//! `config.toml`, read by the engine and shared with `ew` (TRD CFG-1).
//!
//! A missing or damaged file gives the defaults and is never an error dialog. Files are
//! written mode 0600 in folders of mode 0700 (TRD CFG-6), through a temporary file and a
//! rename so a crash cannot leave half a file.

use std::collections::HashMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use super::history::Location;
use super::rows::{Col, ListKind, SortSpec};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeChoice {
    /// Palenight when the desktop is dark, Blueberry when it is light (TRD APP-1).
    #[default]
    System,
    Palenight,
    Blueberry,
}

impl ThemeChoice {
    pub const ALL: [(ThemeChoice, &'static str); 3] = [
        (ThemeChoice::System, "Follow system"),
        (ThemeChoice::Palenight, "Palenight (dark)"),
        (ThemeChoice::Blueberry, "Blueberry (light)"),
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    /// Rows of about 24 px (TRD APP-3).
    #[default]
    Compact,
    /// Rows of about 32 px.
    Comfortable,
}

impl Density {
    pub fn row_height(self) -> f32 {
        match self {
            Density::Compact => 24.,
            Density::Comfortable => 32.,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: ThemeChoice,
    pub density: Density,
    /// Where a new tab opens; empty means the home folder.
    pub default_location: String,
    /// Command for Open in terminal; empty means automatic (TRD CTX-10).
    pub terminal: String,
    /// Typing in the list starts a search instead of jumping to a name (TRD KEY-7).
    pub typing_searches: bool,
    /// Restore the tabs of the last session (TRD TAB-6).
    pub restore_tabs: bool,
    /// The folder tree follows the current folder (TRD NAV-6).
    pub tree_follows: bool,
    /// Ask before opening more than ten files at once (TRD KEY-4).
    pub confirm_many_opens: bool,
    /// A second, slow click on a selected item's name starts renaming (TRD KEY-9).
    pub slow_click_rename: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            theme: ThemeChoice::System,
            density: Density::Compact,
            default_location: String::new(),
            terminal: String::new(),
            typing_searches: false,
            restore_tabs: true,
            tree_follows: true,
            confirm_many_opens: true,
            slow_click_rename: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ColumnState {
    pub widths: HashMap<Col, f32>,
    /// Optional columns that are on; Name is always shown, Folder only for results.
    pub shown: Vec<Col>,
}

impl Default for ColumnState {
    fn default() -> Self {
        ColumnState {
            widths: HashMap::new(),
            shown: vec![Col::Folder, Col::Modified, Col::Type, Col::Size],
        }
    }
}

impl ColumnState {
    pub fn width(&self, c: Col) -> f32 {
        self.widths.get(&c).copied().unwrap_or(c.default_width())
    }

    /// The columns to draw, in order. The Trash view has its own fixed set (TRD TRS-2).
    pub fn visible(&self, kind: ListKind) -> Vec<Col> {
        if kind == ListKind::Trash {
            return vec![Col::Name, Col::Folder, Col::Deleted, Col::Size, Col::Type];
        }
        let results = kind == ListKind::Results;
        let mut cols = vec![Col::Name];
        cols.extend(
            Col::ALL
                .iter()
                .copied()
                .filter(|c| *c != Col::Name && self.shown.contains(c))
                .filter(|c| results || *c != Col::Folder)
                .filter(|c| *c != Col::Deleted),
        );
        cols
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct SavedTab {
    pub location: Option<Location>,
    #[serde(default)]
    pub query: String,
    #[serde(default)]
    pub sort: SortSpec,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Pin {
    pub label: String,
    pub path: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Session {
    pub tabs: Vec<SavedTab>,
    pub active_tab: usize,
    pub window_width: f32,
    pub window_height: f32,
    pub maximized: bool,
    pub nav_width: f32,
    pub nav_hidden: bool,
    pub columns: ColumnState,
    pub show_hidden: bool,
    /// Group by for every list (TRD LST-4).
    pub group_by: crate::model::groups::GroupBy,
    /// `None` until first run sets the defaults (home and the XDG folders, TRD NAV-2).
    pub pins: Option<Vec<Pin>>,
    pub match_case: bool,
    pub match_path: bool,
    pub regex: bool,
}

impl Default for Session {
    fn default() -> Self {
        Session {
            tabs: Vec::new(),
            active_tab: 0,
            window_width: 1180.,
            window_height: 740.,
            maximized: false,
            nav_width: 240.,
            nav_hidden: false,
            columns: ColumnState::default(),
            show_hidden: false,
            group_by: Default::default(),
            pins: None,
            match_case: false,
            match_path: false,
            regex: false,
        }
    }
}

pub fn settings_path() -> PathBuf {
    everyfile_fs::places::config_home().join("everyfile/settings.toml")
}

pub fn session_path() -> PathBuf {
    everyfile_fs::places::state_home().join("everyfile/state.toml")
}

/// Reads a TOML file; `Err` carries a message for the status bar, with the defaults.
pub fn load<T: DeserializeOwned + Default>(path: &Path) -> (T, Option<String>) {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (T::default(), None),
        Err(e) => (T::default(), Some(format!("{}: {e}", path.display()))),
        Ok(text) => match toml::from_str(&text) {
            Ok(v) => (v, None),
            Err(e) => (
                T::default(),
                Some(format!("{}: {}", path.display(), e.message())),
            ),
        },
    }
}

/// Writes a TOML file privately and atomically.
pub fn save<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let text = toml::to_string_pretty(value).map_err(std::io::Error::other)?;
    if let Some(dir) = path.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_damage() {
        let dir = std::env::temp_dir().join(format!("ew-settings-{}", std::process::id()));
        let p = dir.join("sub/state.toml");
        let mut s = Session::default();
        s.tabs.push(SavedTab {
            location: Some(Location::Folder("/tmp".into())),
            query: "x".into(),
            sort: SortSpec::default(),
        });
        s.columns.widths.insert(Col::Size, 120.);
        save(&p, &s).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions();
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(mode.mode() & 0o777, 0o600);
        let (back, err): (Session, _) = load(&p);
        assert!(err.is_none());
        assert_eq!(back, s);
        std::fs::write(&p, "tabs = 3").unwrap();
        let (back, err): (Session, _) = load(&p);
        assert!(err.is_some());
        assert_eq!(back, Session::default());
        let (_, err): (Settings, _) = load(&dir.join("missing.toml"));
        assert!(err.is_none(), "a missing file is not an error");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
