//! "Make Everyfile the default file manager" in Settings (TRD CLI-4, CLI-6), and its undo.
//! The app never does this by itself.
//!
//! Making it the default does two things:
//! - `inode/directory=io.github.itegmark.Everyfile.desktop;` in `$XDG_CONFIG_HOME/mimeapps.list`, so folders
//!   open in Everyfile;
//! - a D-Bus session service file,
//!   `$XDG_DATA_HOME/dbus-1/services/org.freedesktop.FileManager1.service`, whose `Exec` is
//!   `<binary> --dbus-service`, so "Show in folder" from other apps starts Everyfile when no
//!   file manager owns the name. `--dbus-service` is Everyfile's flag for "started by the bus
//!   to serve `org.freedesktop.FileManager1`" (the role of GLib's `--gapplication-service`).
//!
//! Undo removes each part only when it is Everyfile's: the service file only if it carries
//! [`SERVICE_MARKER`], and only `io.github.itegmark.Everyfile.desktop` from the `inode/directory` default.

use std::io;
use std::path::{Path, PathBuf};

use crate::apps::{AppDb, OverrideWarning};
use crate::dirs::Dirs;
use crate::mimeapps::{self, MimeAppsList};

/// Everyfile's desktop file ID (`packaging/io.github.itegmark.Everyfile.desktop`).
pub const APP_ID: &str = "io.github.itegmark.Everyfile.desktop";
/// The type file managers are the default for.
pub const FOLDER_MIME: &str = "inode/directory";
/// The bus name of CLI-6.
pub const FILE_MANAGER_BUS_NAME: &str = "org.freedesktop.FileManager1";
/// The flag the service file passes to the binary.
pub const DBUS_SERVICE_FLAG: &str = "--dbus-service";
/// The comment line that marks a service file as written by Everyfile.
pub const SERVICE_MARKER: &str = "# Written by Everyfile (Settings, make default file manager).";

/// `$XDG_DATA_HOME/dbus-1/services/org.freedesktop.FileManager1.service`.
pub fn service_file_path(dirs: &Dirs) -> PathBuf {
    dirs.data_home
        .join("dbus-1/services")
        .join(format!("{FILE_MANAGER_BUS_NAME}.service"))
}

/// Quotes one argument for the `Exec` line of a D-Bus service file, which the bus splits
/// like a shell: plain when it holds only safe characters, else in single quotes.
fn quote_arg(s: &str) -> String {
    if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@%=".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// The text of the service file for `binary`.
pub fn service_file_text(binary: &Path) -> io::Result<String> {
    let bin = binary.to_str().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "the binary's path is not UTF-8",
        )
    })?;
    if !binary.is_absolute() || bin.contains(['\n', '\r', '\0']) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the binary's path must be absolute and on one line",
        ));
    }
    Ok(format!(
        "{SERVICE_MARKER}\n[D-BUS Service]\nName={FILE_MANAGER_BUS_NAME}\nExec={} {DBUS_SERVICE_FLAG}\n",
        quote_arg(bin)
    ))
}

/// Whether the service file at `path` is one Everyfile wrote.
fn service_is_ours(path: &Path) -> bool {
    std::fs::read(path).is_ok_and(|b| {
        let text = String::from_utf8_lossy(&b);
        text.lines().any(|l| l.trim() == SERVICE_MARKER)
    })
}

/// Makes Everyfile the default file manager for this user (TRD CLI-4): sets the folder
/// default and installs the service file for `binary` (an absolute path to the `everyfile`
/// executable). A service file of the same name that Everyfile did not write is left alone
/// and reported as `AlreadyExists` before anything changes. Returns a warning when a
/// desktop-specific `mimeapps.list` still names another folder handler.
pub fn make_default_file_manager(
    dirs: &Dirs,
    binary: &Path,
) -> io::Result<Option<OverrideWarning>> {
    let text = service_file_text(binary)?;
    let service = service_file_path(dirs);
    if std::fs::symlink_metadata(&service).is_ok() && !service_is_ours(&service) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} exists and was not written by Everyfile",
                service.display()
            ),
        ));
    }
    let mut db = AppDb::load(dirs);
    let warning = db.set_default(FOLDER_MIME, APP_ID)?;
    mimeapps::write_atomic(&service, text.as_bytes())?;
    Ok(warning)
}

/// Undoes [`make_default_file_manager`]: removes the service file if it is Everyfile's and
/// takes `io.github.itegmark.Everyfile.desktop` out of the `inode/directory` default in the user's
/// `mimeapps.list`. Returns whether anything changed.
pub fn undo_default_file_manager(dirs: &Dirs) -> io::Result<bool> {
    let service = service_file_path(dirs);
    let mut changed = false;
    if service_is_ours(&service) {
        std::fs::remove_file(&service)?;
        changed = true;
    }
    changed |= mimeapps::remove_default(dirs, FOLDER_MIME, APP_ID)?;
    Ok(changed)
}

/// Where Everyfile stands as the folder handler.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileManagerStatus {
    /// The user's `mimeapps.list` makes `io.github.itegmark.Everyfile.desktop` the `inode/directory` default.
    pub default_in_user_list: bool,
    /// The effective default for folders, all files considered, is `io.github.itegmark.Everyfile.desktop`.
    /// This needs the desktop entry to be installed.
    pub effective_default: bool,
    /// Everyfile's FileManager1 service file is installed.
    pub service_installed: bool,
    /// A more important file names another folder handler.
    pub overridden: Option<OverrideWarning>,
}

/// Reads the current state for the Settings page.
pub fn file_manager_status(dirs: &Dirs) -> FileManagerStatus {
    let user = MimeAppsList::read(&mimeapps::user_list_path(dirs));
    let default_in_user_list = user
        .as_ref()
        .and_then(|l| l.default.get(FOLDER_MIME))
        .and_then(|v| v.first())
        .is_some_and(|id| id == APP_ID);
    let db = AppDb::load(dirs);
    FileManagerStatus {
        default_in_user_list,
        effective_default: db.default_for(FOLDER_MIME).is_some_and(|a| a.id == APP_ID),
        service_installed: service_is_ours(&service_file_path(dirs)),
        overridden: db.override_of(FOLDER_MIME, APP_ID),
    }
}

/// Whether Everyfile is the default file manager: the user's `mimeapps.list` names it first
/// for folders, no desktop-specific file overrides that, and its service file is installed.
pub fn is_default_file_manager(dirs: &Dirs) -> bool {
    let s = file_manager_status(dirs);
    s.default_in_user_list && s.overridden.is_none() && s.service_installed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Dirs) {
        let t = tempfile::tempdir().unwrap();
        let mut d = Dirs::under(t.path());
        d.desktops = vec!["COSMIC".into()];
        let apps = d.data_dirs[0].join("applications");
        std::fs::create_dir_all(&apps).unwrap();
        std::fs::write(
            apps.join("io.github.itegmark.Everyfile.desktop"),
            "[Desktop Entry]\nType=Application\nName=Everyfile\nExec=/bin/true %U\nMimeType=inode/directory;\n",
        )
        .unwrap();
        std::fs::write(
            apps.join("other-files.desktop"),
            "[Desktop Entry]\nType=Application\nName=Files\nExec=/bin/true %U\nMimeType=inode/directory;\n",
        )
        .unwrap();
        (t, d)
    }

    #[test]
    fn make_and_undo() {
        let (_t, d) = setup();
        assert!(!is_default_file_manager(&d));
        let bin = Path::new("/opt/Every where/everyfile");
        assert_eq!(make_default_file_manager(&d, bin).unwrap(), None);
        let text = std::fs::read_to_string(service_file_path(&d)).unwrap();
        assert!(text.contains("Name=org.freedesktop.FileManager1\n"));
        assert!(text.contains("Exec='/opt/Every where/everyfile' --dbus-service\n"));
        assert!(is_default_file_manager(&d));
        let s = file_manager_status(&d);
        assert!(s.effective_default && s.default_in_user_list && s.service_installed);

        assert!(undo_default_file_manager(&d).unwrap());
        assert!(!service_file_path(&d).exists());
        assert!(!is_default_file_manager(&d));
        assert!(!undo_default_file_manager(&d).unwrap());
        // The user's file keeps its other content.
        let l = MimeAppsList::read(&mimeapps::user_list_path(&d)).unwrap();
        assert!(!l.default.contains_key(FOLDER_MIME));
    }

    #[test]
    fn leaves_foreign_files_alone() {
        let (_t, d) = setup();
        let service = service_file_path(&d);
        std::fs::create_dir_all(service.parent().unwrap()).unwrap();
        std::fs::write(
            &service,
            "[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=/usr/bin/dolphin\n",
        )
        .unwrap();
        let e = make_default_file_manager(&d, Path::new("/usr/bin/everyfile")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert!(!mimeapps::user_list_path(&d).exists());
        assert!(!undo_default_file_manager(&d).unwrap());
        assert!(service.exists());

        // Another app as the folder default is not removed by undo.
        std::fs::remove_file(&service).unwrap();
        mimeapps::write_default(&d, FOLDER_MIME, "other-files.desktop").unwrap();
        assert!(!undo_default_file_manager(&d).unwrap());
        let l = MimeAppsList::read(&mimeapps::user_list_path(&d)).unwrap();
        assert_eq!(l.default[FOLDER_MIME], vec!["other-files.desktop"]);
    }

    #[test]
    fn warns_about_desktop_specific_override() {
        let (_t, d) = setup();
        std::fs::create_dir_all(&d.config_home).unwrap();
        std::fs::write(
            d.config_home.join("cosmic-mimeapps.list"),
            "[Default Applications]\ninode/directory=other-files.desktop\n",
        )
        .unwrap();
        let w = make_default_file_manager(&d, Path::new("/usr/bin/everyfile"))
            .unwrap()
            .unwrap();
        assert_eq!(w.app_id, "other-files.desktop");
        assert!(!is_default_file_manager(&d));
        assert!(file_manager_status(&d).default_in_user_list);
    }

    #[test]
    fn rejects_bad_binary_paths() {
        assert!(service_file_text(Path::new("everyfile")).is_err());
        assert!(service_file_text(Path::new("/a\nb")).is_err());
        assert_eq!(
            service_file_text(Path::new("/usr/bin/everyfile")).unwrap(),
            format!(
                "{SERVICE_MARKER}\n[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=/usr/bin/everyfile --dbus-service\n"
            )
        );
        assert_eq!(quote_arg("/a'b c"), r"'/a'\''b c'");
    }
}
