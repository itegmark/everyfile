//! Desktop entries of type Application (Desktop Entry specification 1.5; TRD OPN-2, OPN-7).
//! A file that breaks the format is rejected as a whole and the caller logs it (TRD ROB-3);
//! entries of other types (Link, Directory) are not applications and are skipped quietly.

use std::path::{Path, PathBuf};

use crate::exec::split_exec;
use crate::keyfile::{self, Group};

/// One application from a desktop entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppInfo {
    /// The desktop file ID (`org.gnome.TextEditor.desktop`, `kde-foo.desktop`).
    pub id: String,
    /// The file it was read from.
    pub path: PathBuf,
    /// `Name`, translated for the locale when the entry has a translation.
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    /// `Icon`: a theme icon name or an absolute path.
    pub icon: Option<String>,
    /// `Exec`, unescaped but not yet split; `None` only for D-Bus-activatable entries.
    pub exec: Option<String>,
    pub try_exec: Option<String>,
    /// `Path`: the working directory to start in.
    pub working_dir: Option<PathBuf>,
    /// `Terminal=true`: runs inside a terminal (TRD CTX-10).
    pub terminal: bool,
    /// `NoDisplay=true`: not listed in menus, but still usable for opening files.
    pub no_display: bool,
    /// `Hidden=true`: the entry counts as deleted and hides entries with the same ID in less
    /// important directories.
    pub hidden: bool,
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    /// `MimeType`.
    pub mime_types: Vec<String>,
    /// `DBusActivatable=true`: started over `org.freedesktop.Application`.
    pub dbus_activatable: bool,
}

/// Why a desktop file gave no application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EntryError {
    /// The file breaks the format; the text says how.
    Malformed(String),
    /// A valid entry of another type (Link, Directory).
    NotApplication,
}

impl AppInfo {
    /// Parses a desktop entry's text. `id` and `path` are recorded as given; `locale` picks
    /// translations of `Name`, `GenericName` and `Comment`.
    pub fn parse(
        text: &str,
        id: &str,
        path: &Path,
        locale: Option<&str>,
    ) -> Result<AppInfo, EntryError> {
        let kf = keyfile::parse(text, true).map_err(EntryError::Malformed)?;
        let g: &Group = kf
            .group("Desktop Entry")
            .ok_or_else(|| EntryError::Malformed("no [Desktop Entry] group".into()))?;
        match g.string("Type").as_deref() {
            Some("Application") => {}
            Some(_) => return Err(EntryError::NotApplication),
            None => return Err(EntryError::Malformed("no Type key".into())),
        }
        let name = g
            .localised("Name", locale)
            .filter(|n| !n.trim().is_empty())
            .ok_or_else(|| EntryError::Malformed("no Name key".into()))?;
        let dbus_activatable = g.boolean("DBusActivatable").unwrap_or(false);
        let exec = g.string("Exec").filter(|e| !e.trim().is_empty());
        match &exec {
            Some(e) => {
                let argv =
                    split_exec(e).map_err(|m| EntryError::Malformed(format!("Exec: {m}")))?;
                if argv
                    .first()
                    .is_none_or(|p| p.is_empty() || p.starts_with('%'))
                {
                    return Err(EntryError::Malformed("Exec names no program".into()));
                }
            }
            None if !dbus_activatable => {
                return Err(EntryError::Malformed("no Exec key".into()));
            }
            None => {}
        }
        let nonempty = |s: Option<String>| s.filter(|v| !v.trim().is_empty());
        Ok(AppInfo {
            id: id.to_string(),
            path: path.to_path_buf(),
            name,
            generic_name: nonempty(g.localised("GenericName", locale)),
            comment: nonempty(g.localised("Comment", locale)),
            icon: nonempty(g.string("Icon")),
            exec,
            try_exec: nonempty(g.string("TryExec")),
            working_dir: nonempty(g.string("Path")).map(PathBuf::from),
            terminal: g.boolean("Terminal").unwrap_or(false),
            no_display: g.boolean("NoDisplay").unwrap_or(false),
            hidden: g.boolean("Hidden").unwrap_or(false),
            only_show_in: g.list("OnlyShowIn"),
            not_show_in: g.list("NotShowIn"),
            mime_types: g.list("MimeType"),
            dbus_activatable,
        })
    }

    /// Whether `OnlyShowIn`/`NotShowIn` allow the entry in a session whose
    /// `XDG_CURRENT_DESKTOP` is `desktops`: the first name found in either list decides,
    /// otherwise the entry shows unless it has an `OnlyShowIn` list.
    pub fn shown_in(&self, desktops: &[String]) -> bool {
        for d in desktops {
            if self.only_show_in.iter().any(|x| x == d) {
                return true;
            }
            if self.not_show_in.iter().any(|x| x == d) {
                return false;
            }
        }
        self.only_show_in.is_empty()
    }

    /// Whether the entry belongs in lists of all applications ("Choose another app"): not
    /// `NoDisplay`, not `Hidden` and shown in this desktop.
    pub fn should_show(&self, desktops: &[String]) -> bool {
        !self.no_display && !self.hidden && self.shown_in(desktops)
    }

    /// Whether the entry lists `mime` in `MimeType` (case-insensitive, as MIME types are).
    pub fn handles(&self, mime: &str) -> bool {
        self.mime_types.iter().any(|m| m.eq_ignore_ascii_case(mime))
    }

    /// The well-known D-Bus name for a D-Bus-activatable entry: the ID without `.desktop`,
    /// when that is a valid bus name.
    pub fn dbus_name(&self) -> Option<&str> {
        let name = self.id.strip_suffix(".desktop")?;
        valid_bus_name(name).then_some(name)
    }
}

/// A well-known bus name: two or more dot-separated elements of `[A-Za-z0-9_-]`, none empty
/// or starting with a digit, at most 255 bytes.
pub fn valid_bus_name(name: &str) -> bool {
    let parts: Vec<&str> = name.split('.').collect();
    name.len() <= 255
        && parts.len() >= 2
        && parts.iter().all(|p| {
            !p.is_empty()
                && !p.starts_with(|c: char| c.is_ascii_digit())
                && p.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        })
}

/// The object path for an application ID, as `org.freedesktop.Application` specifies:
/// `/` plus the name with `.` as `/` and `-` as `_` (`org.gnome.Text-Editor` becomes
/// `/org/gnome/Text_Editor`).
pub fn dbus_object_path(bus_name: &str) -> String {
    let mut s = String::with_capacity(bus_name.len() + 1);
    s.push('/');
    for c in bus_name.chars() {
        s.push(match c {
            '.' => '/',
            '-' => '_',
            o => o,
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> Result<AppInfo, EntryError> {
        AppInfo::parse(
            text,
            "x.desktop",
            Path::new("/a/x.desktop"),
            Some("de_DE.UTF-8"),
        )
    }

    #[test]
    fn reads_the_keys() {
        let a = parse(
            "[Desktop Entry]\nType=Application\nName=Editor\nName[de]=Bearbeiter\n\
             GenericName=Text Editor\nIcon=ed\nExec=ed %F\nTryExec=ed\nPath=/tmp\n\
             Terminal=true\nNoDisplay=true\nOnlyShowIn=COSMIC;GNOME;\nMimeType=text/plain;text/x-c;\n\
             [Desktop Action new]\nName=New\nExec=ed --new\n",
        )
        .unwrap();
        assert_eq!(a.name, "Bearbeiter");
        assert_eq!(a.generic_name.as_deref(), Some("Text Editor"));
        assert_eq!(a.icon.as_deref(), Some("ed"));
        assert_eq!(a.exec.as_deref(), Some("ed %F"));
        assert_eq!(a.try_exec.as_deref(), Some("ed"));
        assert_eq!(a.working_dir, Some(PathBuf::from("/tmp")));
        assert!(a.terminal && a.no_display && !a.hidden && !a.dbus_activatable);
        assert_eq!(a.mime_types, vec!["text/plain", "text/x-c"]);
        assert!(a.handles("TEXT/PLAIN"));
        assert!(a.shown_in(&["COSMIC".into()]));
        assert!(!a.shown_in(&["KDE".into()]));
        assert!(!a.shown_in(&[]));
        assert!(!a.should_show(&["COSMIC".into()]));
    }

    #[test]
    fn not_show_in() {
        let a =
            parse("[Desktop Entry]\nType=Application\nName=A\nExec=a\nNotShowIn=KDE;\n").unwrap();
        assert!(a.shown_in(&[]));
        assert!(a.shown_in(&["COSMIC".into()]));
        assert!(!a.shown_in(&["KDE".into()]));
        assert!(a.should_show(&["COSMIC".into()]));
    }

    #[test]
    fn rejects_malformed_and_other_types() {
        let bad = [
            "",
            "garbage",
            "[Desktop Entry]\nName=A\nExec=a\n",
            "[Desktop Entry]\nType=Application\nExec=a\n",
            "[Desktop Entry]\nType=Application\nName=A\n",
            "[Desktop Entry]\nType=Application\nName=A\nExec=\"a\n",
            "[Desktop Entry]\nType=Application\nName=A\nExec=%f\n",
            "[Desktop Entry]\nType=Application\nName=A\nExec=a\nthis line is junk\n",
            "[Other]\nType=Application\nName=A\nExec=a\n",
        ];
        for b in bad {
            assert!(matches!(parse(b), Err(EntryError::Malformed(_))), "{b:?}");
        }
        assert_eq!(
            parse("[Desktop Entry]\nType=Link\nName=A\nURL=http://x\n"),
            Err(EntryError::NotApplication)
        );
    }

    #[test]
    fn dbus_activatable_without_exec() {
        let a = AppInfo::parse(
            "[Desktop Entry]\nType=Application\nName=A\nDBusActivatable=true\n",
            "org.example.App-One.desktop",
            Path::new("/a"),
            None,
        )
        .unwrap();
        assert!(a.dbus_activatable && a.exec.is_none());
        assert_eq!(a.dbus_name(), Some("org.example.App-One"));
        assert_eq!(
            dbus_object_path("org.example.App-One"),
            "/org/example/App_One"
        );
        assert!(!valid_bus_name("kde-foo"));
        assert!(!valid_bus_name("org.1x"));
        assert!(!valid_bus_name("org..x"));
    }
}
