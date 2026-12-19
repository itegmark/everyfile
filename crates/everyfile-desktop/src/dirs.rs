//! The directories and settings of the session that this crate reads (TRD 7.7). Everything
//! is passed in explicitly so tests can point them at temporary folders (TRD TEST-8); the app
//! builds one with [`Dirs::from_env`].

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Where desktop entries, `mimeapps.list` files and the PATH are looked up.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Dirs {
    /// `$HOME`; launched apps start here when their entry names no `Path`.
    pub home: PathBuf,
    /// `$XDG_CONFIG_HOME`, by default `~/.config`.
    pub config_home: PathBuf,
    /// `$XDG_CONFIG_DIRS`, most important first, by default `/etc/xdg`.
    pub config_dirs: Vec<PathBuf>,
    /// `$XDG_DATA_HOME`, by default `~/.local/share`.
    pub data_home: PathBuf,
    /// `$XDG_DATA_DIRS`, most important first, by default `/usr/local/share:/usr/share`.
    pub data_dirs: Vec<PathBuf>,
    /// `$XDG_CURRENT_DESKTOP` split at `:`, as written (`COSMIC`, `ubuntu`, `GNOME`).
    pub desktops: Vec<String>,
    /// The message locale (`de_DE.UTF-8`) from `LC_ALL`, `LC_MESSAGES` or `LANG`; `None`
    /// for `C` and `POSIX`.
    pub locale: Option<String>,
    /// `$PATH`, used for `TryExec`, for the program of `Exec` and for terminals.
    pub path: Vec<PathBuf>,
    /// `$DBUS_SESSION_BUS_ADDRESS`; `None` means the default session bus.
    pub session_bus: Option<String>,
}

fn abs_var(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

fn list_var(name: &str, default: &str) -> Vec<PathBuf> {
    let raw: OsString = std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| default.into());
    let v: Vec<PathBuf> = std::env::split_paths(&raw)
        .filter(|p| p.is_absolute())
        .collect();
    if v.is_empty() {
        std::env::split_paths(default).collect()
    } else {
        v
    }
}

impl Dirs {
    /// Reads the process environment, with the XDG Base Directory defaults. Relative paths
    /// in the variables are ignored, as the Base Directory specification says.
    pub fn from_env() -> Dirs {
        let home = abs_var("HOME").unwrap_or_else(|| PathBuf::from("/"));
        let config_home = abs_var("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(".config"));
        let data_home = abs_var("XDG_DATA_HOME").unwrap_or_else(|| home.join(".local/share"));
        let desktops = std::env::var("XDG_CURRENT_DESKTOP")
            .unwrap_or_default()
            .split(':')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect();
        let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .filter_map(|v| std::env::var(v).ok())
            .find(|v| !v.is_empty())
            .filter(|v| v != "C" && v != "POSIX" && !v.starts_with("C."));
        let path = std::env::var_os("PATH")
            .map(|p| {
                std::env::split_paths(&p)
                    .filter(|d| d.is_absolute())
                    .collect()
            })
            .unwrap_or_else(|| vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")]);
        Dirs {
            home,
            config_home,
            config_dirs: list_var("XDG_CONFIG_DIRS", "/etc/xdg"),
            data_home,
            data_dirs: list_var("XDG_DATA_DIRS", "/usr/local/share:/usr/share"),
            desktops,
            locale,
            path,
            session_bus: std::env::var("DBUS_SESSION_BUS_ADDRESS")
                .ok()
                .filter(|s| !s.is_empty()),
        }
    }

    /// A layout under one folder, for tests: `root/home`, `root/config`, `root/etc-xdg`,
    /// `root/data`, `root/share`, no desktop, no locale, PATH `/usr/bin:/bin` and a session
    /// bus address that cannot be reached. Nothing is created on disk.
    pub fn under(root: &Path) -> Dirs {
        Dirs {
            home: root.join("home"),
            config_home: root.join("config"),
            config_dirs: vec![root.join("etc-xdg")],
            data_home: root.join("data"),
            data_dirs: vec![root.join("share")],
            desktops: Vec::new(),
            locale: None,
            path: vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")],
            session_bus: Some(format!(
                "unix:path={}",
                root.join("no-such-bus-socket").display()
            )),
        }
    }

    /// Data directories, most important first: `data_home`, then `data_dirs`.
    pub fn all_data_dirs(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.data_home.as_path()).chain(self.data_dirs.iter().map(|p| p.as_path()))
    }

    /// Config directories, most important first: `config_home`, then `config_dirs`.
    pub fn all_config_dirs(&self) -> impl Iterator<Item = &Path> {
        std::iter::once(self.config_home.as_path())
            .chain(self.config_dirs.iter().map(|p| p.as_path()))
    }

    /// Desktop names for `$desktop-mimeapps.list`, lowercased (`cosmic`, `gnome`).
    pub fn desktop_prefixes(&self) -> Vec<String> {
        let mut v: Vec<String> = Vec::new();
        for d in &self.desktops {
            let l = d.to_ascii_lowercase();
            if !l.contains('/') && !v.contains(&l) {
                v.push(l);
            }
        }
        v
    }

    /// Finds a program: a path with a slash must be an executable file; a bare name is
    /// looked up in [`Dirs::path`].
    pub fn find_program(&self, program: &str) -> Option<PathBuf> {
        if program.is_empty() {
            return None;
        }
        if program.contains('/') {
            let p = Path::new(program);
            return (p.is_absolute() && is_executable(p)).then(|| p.to_path_buf());
        }
        self.path
            .iter()
            .map(|d| d.join(program))
            .find(|p| is_executable(p))
    }
}

/// A regular file (after links) with an execute bit set.
pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_prefixes_are_lowercased_and_unique() {
        let mut d = Dirs::under(Path::new("/x"));
        d.desktops = vec!["COSMIC".into(), "cosmic".into(), "GNOME".into()];
        assert_eq!(d.desktop_prefixes(), vec!["cosmic", "gnome"]);
    }

    #[test]
    fn find_program_in_path_and_absolute() {
        let d = Dirs::under(Path::new("/x"));
        assert!(d.find_program("sh").is_some());
        assert!(d.find_program("/bin/sh").is_some());
        assert!(d.find_program("bin/sh").is_none());
        assert!(d.find_program("no-such-program-everyfile").is_none());
        assert!(d.find_program("").is_none());
    }
}
