//! `~/.config/everyfile/config.toml`, shared by the app and the `ew` command.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::scan::{ScanOptions, default_excludes};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Folders to index.
    pub roots: Vec<PathBuf>,
    /// Folders whose contents are not indexed.
    pub exclude: Vec<PathBuf>,
    /// Skip kernel, network, image and duplicate (bind) mounts.
    pub skip_special_mounts: bool,
    /// Scan threads; 0 means one per CPU.
    pub threads: usize,
    /// When the window gains focus, rescan if the index is older than this many
    /// seconds (0 turns it off).
    pub rescan_on_focus_after_secs: u64,
    /// While the app runs, rescan every this many minutes (0 turns it off).
    pub rescan_every_mins: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            roots: vec![PathBuf::from("/")],
            exclude: default_excludes(),
            skip_special_mounts: true,
            threads: 0,
            rescan_on_focus_after_secs: 60,
            rescan_every_mins: 30,
        }
    }
}

/// An XDG base folder: `$var` if it is absolute, else `~/<fallback>`.
fn xdg_home(var: &str, fallback: &str) -> Option<PathBuf> {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(fallback)))
}

/// The file name of the marker that says the files of the earlier name were looked for.
const ADOPTED: &str = ".adopted-everywhere";

/// The app was called Everywhere before its first public release. Once per folder, its
/// files (`config.toml` and `settings.toml` in the config folder, `state.toml` in the state
/// folder) are copied into Everyfile's folders where Everyfile has none yet. The old files
/// are left as they are. Errors are ignored: the defaults are used instead.
pub fn adopt_earlier_name() {
    for (home, files) in [
        (
            xdg_home("XDG_CONFIG_HOME", ".config"),
            &["config.toml", "settings.toml"][..],
        ),
        (
            xdg_home("XDG_STATE_HOME", ".local/state"),
            &["state.toml"][..],
        ),
    ] {
        let Some(home) = home else { continue };
        adopt_from(&home.join("everywhere"), &home.join("everyfile"), files);
    }
}

fn adopt_from(old: &std::path::Path, new: &std::path::Path, files: &[&str]) {
    let marker = new.join(ADOPTED);
    if marker.exists() || !old.is_dir() {
        return;
    }
    if std::fs::create_dir_all(new).is_err() {
        return;
    }
    for f in files {
        let (from, to) = (old.join(f), new.join(f));
        if from.is_file() && !to.exists() {
            let _ = std::fs::copy(&from, &to);
        }
    }
    let _ = std::fs::write(
        &marker,
        "Files copied from the folder of the app's earlier name.\n",
    );
}

impl Config {
    /// `$XDG_CONFIG_HOME/everyfile/config.toml`, or `~/.config/everyfile/config.toml`.
    pub fn path() -> PathBuf {
        xdg_home("XDG_CONFIG_HOME", ".config")
            .unwrap_or_else(|| PathBuf::from("/etc"))
            .join("everyfile")
            .join("config.toml")
    }

    /// Reads the config file; a missing file gives the defaults.
    pub fn load() -> Result<Config, String> {
        let path = Self::path();
        match std::fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// The defaults, as a commented file a user can start from.
    pub fn default_file() -> String {
        let body = toml::to_string_pretty(&Config::default()).unwrap_or_default();
        format!(
            "# Everyfile settings. Delete a line to get its default back.\n\
             # The index is rebuilt on the next start when roots or exclusions change.\n\n{body}"
        )
    }

    pub fn scan_options(&self) -> ScanOptions {
        ScanOptions {
            roots: self.roots.clone(),
            exclude: self.exclude.clone(),
            skip_special_mounts: self.skip_special_mounts,
            threads: self.threads,
            low_priority: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_file_round_trips() {
        let text = Config::default_file();
        let c: Config = toml::from_str(&text).unwrap();
        assert_eq!(c.roots, Config::default().roots);
        let partial: Config = toml::from_str("roots = [\"/home\"]").unwrap();
        assert_eq!(partial.rescan_every_mins, 30);
        assert!(toml::from_str::<Config>("rooots = []").is_err());
    }
}

#[cfg(test)]
mod adopt_tests {
    use super::adopt_from;

    #[test]
    fn copies_once_and_keeps_newer_files() {
        let tmp = tempfile::tempdir().unwrap();
        let (old, new) = (tmp.path().join("everywhere"), tmp.path().join("everyfile"));
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("config.toml"), "old config").unwrap();
        std::fs::write(old.join("settings.toml"), "old settings").unwrap();
        std::fs::create_dir_all(&new).unwrap();
        std::fs::write(new.join("settings.toml"), "new settings").unwrap();
        adopt_from(&old, &new, &["config.toml", "settings.toml"]);
        assert_eq!(
            std::fs::read_to_string(new.join("config.toml")).unwrap(),
            "old config"
        );
        assert_eq!(
            std::fs::read_to_string(new.join("settings.toml")).unwrap(),
            "new settings"
        );
        // Once only: a file deleted later is not brought back.
        std::fs::remove_file(new.join("config.toml")).unwrap();
        adopt_from(&old, &new, &["config.toml", "settings.toml"]);
        assert!(!new.join("config.toml").exists());
        assert!(old.join("config.toml").exists(), "the old files stay");
    }
}
