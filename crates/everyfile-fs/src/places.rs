//! The home folder, the XDG user folders (TRD NAV-2) and the trash folders (TRD SRC-15).

use std::path::{Path, PathBuf};

pub fn home() -> PathBuf {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| PathBuf::from("/"))
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(fallback))
}

pub fn config_home() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config")
}

pub fn data_home() -> PathBuf {
    xdg_dir("XDG_DATA_HOME", ".local/share")
}

pub fn state_home() -> PathBuf {
    xdg_dir("XDG_STATE_HOME", ".local/state")
}

/// A user folder: what it is called in the navigation pane and where it is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserDir {
    pub key: &'static str,
    pub label: String,
    pub path: PathBuf,
}

/// The order Windows shows them in.
const KEYS: [(&str, &str, &str); 6] = [
    ("DESKTOP", "Desktop", "Desktop"),
    ("DOWNLOAD", "Downloads", "Downloads"),
    ("DOCUMENTS", "Documents", "Documents"),
    ("PICTURES", "Pictures", "Pictures"),
    ("MUSIC", "Music", "Music"),
    ("VIDEOS", "Videos", "Videos"),
];

/// Parses `user-dirs.dirs` (`XDG_DOWNLOAD_DIR="$HOME/Downloads"`).
pub fn parse_user_dirs(text: &str, home: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let Some(key) = k.strip_prefix("XDG_").and_then(|k| k.strip_suffix("_DIR")) else {
            continue;
        };
        let v = v.trim().trim_matches('"');
        let path = if let Some(rest) = v.strip_prefix("$HOME") {
            home.join(rest.trim_start_matches('/'))
        } else if v.starts_with('/') {
            PathBuf::from(v)
        } else {
            continue;
        };
        out.push((key.to_string(), path));
    }
    out
}

/// The user folders that exist, in Windows order. A folder set to the home folder itself
/// (how `xdg-user-dirs` disables one) is left out.
pub fn user_dirs() -> Vec<UserDir> {
    let home = home();
    let configured = std::fs::read_to_string(config_home().join("user-dirs.dirs"))
        .map(|t| parse_user_dirs(&t, &home))
        .unwrap_or_default();
    KEYS.iter()
        .filter_map(|&(key, label, default)| {
            let path = configured
                .iter()
                .find(|(k, _)| k == key)
                .map(|(_, p)| p.clone())
                .unwrap_or_else(|| home.join(default));
            (path != home && path.is_dir()).then(|| UserDir {
                key,
                label: path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| label.to_string()),
                path,
            })
        })
        .collect()
}

/// The XDG Templates folder, if set and present.
pub fn templates_dir() -> Option<PathBuf> {
    let home = home();
    std::fs::read_to_string(config_home().join("user-dirs.dirs"))
        .ok()
        .and_then(|t| {
            parse_user_dirs(&t, &home)
                .into_iter()
                .find(|(k, _)| k == "TEMPLATES")
                .map(|(_, p)| p)
        })
        .filter(|p| p != &home && p.is_dir())
}

/// The home trash (`$XDG_DATA_HOME/Trash`).
pub fn home_trash() -> PathBuf {
    data_home().join("Trash")
}

/// Trash folders on other volumes for this user: `$topdir/.Trash/$uid` and
/// `$topdir/.Trash-$uid`, for each mount point given (TRD TRS-1).
pub fn volume_trashes(mount_points: &[PathBuf]) -> Vec<PathBuf> {
    let uid = rustix::process::getuid().as_raw();
    mount_points
        .iter()
        .flat_map(|top| {
            [
                top.join(".Trash").join(uid.to_string()),
                top.join(format!(".Trash-{uid}")),
            ]
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_user_dirs() {
        let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Загрузки\"\n\
                    XDG_MUSIC_DIR=\"/data/music\"\nXDG_TEMPLATES_DIR=\"$HOME/\"\nbroken line\n";
        let got = parse_user_dirs(text, Path::new("/home/u"));
        assert_eq!(
            got,
            vec![
                ("DESKTOP".into(), PathBuf::from("/home/u/Desktop")),
                ("DOWNLOAD".into(), PathBuf::from("/home/u/Загрузки")),
                ("MUSIC".into(), PathBuf::from("/data/music")),
                ("TEMPLATES".into(), PathBuf::from("/home/u")),
            ]
        );
    }
}
