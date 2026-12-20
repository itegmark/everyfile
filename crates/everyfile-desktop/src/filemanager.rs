//! "Make Everyfile the default file manager" in Settings (TRD CLI-4, CLI-6), and its undo.
//! The app never does this by itself.
//!
//! Making it the default does three things:
//! - `inode/directory=io.github.itegmark.Everyfile.desktop;` in `$XDG_CONFIG_HOME/mimeapps.list`, so folders
//!   open in Everyfile;
//! - a login entry, `$XDG_CONFIG_HOME/autostart/io.github.itegmark.Everyfile.FileManager1.desktop`,
//!   which starts `<binary> --dbus-service` with the session. That background service holds
//!   `org.freedesktop.FileManager1`, so "Show in folder" in other apps opens Everyfile, also
//!   on a desktop whose own file manager takes that name at login (COSMIC);
//! - a D-Bus session service file,
//!   `$XDG_DATA_HOME/dbus-1/services/org.freedesktop.FileManager1.service`, with the same
//!   `Exec`, so the bus starts that service on demand when nothing holds the name.
//!
//! Undo removes each part only when it is Everyfile's: the service file only if it carries
//! [`SERVICE_MARKER`], the login entry by its name, and only `io.github.itegmark.Everyfile.desktop` from the
//! `inode/directory` default.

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

/// The file name of the login entry. It is in Everyfile's own name space, so a file of this
/// name is Everyfile's whatever it holds.
pub const LOGIN_ENTRY_FILE: &str = "io.github.itegmark.Everyfile.FileManager1.desktop";

/// `$XDG_CONFIG_HOME/autostart/io.github.itegmark.Everyfile.FileManager1.desktop`.
pub fn login_entry_path(dirs: &Dirs) -> PathBuf {
    dirs.config_home.join("autostart").join(LOGIN_ENTRY_FILE)
}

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

/// The binary's path as text: absolute, UTF-8 and on one line, or an error.
fn binary_text(binary: &Path) -> io::Result<&str> {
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
    Ok(bin)
}

/// The text of the service file for `binary`.
pub fn service_file_text(binary: &Path) -> io::Result<String> {
    Ok(format!(
        "{SERVICE_MARKER}\n[D-BUS Service]\nName={FILE_MANAGER_BUS_NAME}\nExec={} {DBUS_SERVICE_FLAG}\n",
        quote_arg(binary_text(binary)?)
    ))
}

/// One argument for the `Exec` key of a desktop entry (the Desktop Entry specification,
/// "The Exec key"): plain when it holds only safe characters, else in double quotes with
/// `"`, `` ` ``, `$` and `\` escaped. Then every backslash is doubled, as for any string
/// value of a desktop entry, and `%` is written `%%`.
fn desktop_exec_arg(s: &str) -> String {
    let quoted = if !s.is_empty()
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-+,:@%=".contains(c))
    {
        s.to_string()
    } else {
        let mut q = String::from("\"");
        for c in s.chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                q.push('\\');
            }
            q.push(c);
        }
        q.push('"');
        q
    };
    quoted.replace('\\', "\\\\").replace('%', "%%")
}

/// The text of the login entry for `binary`.
pub fn login_entry_text(binary: &Path) -> io::Result<String> {
    Ok(format!(
        "{SERVICE_MARKER}\n[Desktop Entry]\nType=Application\nName=Everyfile (Show in folder)\nComment=Opens other apps' \"Show in folder\" requests in Everyfile\nIcon=io.github.itegmark.Everyfile\nExec={} {DBUS_SERVICE_FLAG}\n",
        desktop_exec_arg(binary_text(binary)?)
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
/// default and installs the login entry and the service file for `binary` (an absolute path
/// to the `everyfile` executable). A service file of the same name that Everyfile did not
/// write is left alone and reported as `AlreadyExists` before anything changes. Returns a
/// warning when a desktop-specific `mimeapps.list` still names another folder handler.
pub fn make_default_file_manager(
    dirs: &Dirs,
    binary: &Path,
) -> io::Result<Option<OverrideWarning>> {
    let text = service_file_text(binary)?;
    let login = login_entry_text(binary)?;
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
    mimeapps::write_atomic(&login_entry_path(dirs), login.as_bytes())?;
    Ok(warning)
}

/// Adds the login entry where Everyfile is the default file manager and has none: a default
/// set by a version that had no login entry is completed at the next start. An entry that
/// exists is left as it is, also one the user switched off (`Hidden=true`). Returns whether
/// the entry was written.
pub fn ensure_login_entry(dirs: &Dirs, binary: &Path) -> io::Result<bool> {
    let path = login_entry_path(dirs);
    if !is_default_file_manager(dirs) || std::fs::symlink_metadata(&path).is_ok() {
        return Ok(false);
    }
    mimeapps::write_atomic(&path, login_entry_text(binary)?.as_bytes())?;
    Ok(true)
}

/// Undoes [`make_default_file_manager`]: removes the service file if it is Everyfile's, the
/// login entry, and `io.github.itegmark.Everyfile.desktop` from the `inode/directory` default in the user's
/// `mimeapps.list`. Returns whether anything changed.
pub fn undo_default_file_manager(dirs: &Dirs) -> io::Result<bool> {
    let service = service_file_path(dirs);
    let mut changed = false;
    if service_is_ours(&service) {
        std::fs::remove_file(&service)?;
        changed = true;
    }
    let login = login_entry_path(dirs);
    if std::fs::symlink_metadata(&login).is_ok() {
        std::fs::remove_file(&login)?;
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
    /// The login entry that starts the background service exists.
    pub login_entry: bool,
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
        login_entry: std::fs::symlink_metadata(login_entry_path(dirs)).is_ok(),
        overridden: db.override_of(FOLDER_MIME, APP_ID),
    }
}

/// Whether Everyfile is the default file manager: the user's `mimeapps.list` names it first
/// for folders, no desktop-specific file overrides that, and its service file is installed.
/// While this holds, Everyfile answers "Show in folder" for other apps (CLI-6).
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
        let login = std::fs::read_to_string(login_entry_path(&d)).unwrap();
        assert!(login.contains("Exec=\"/opt/Every where/everyfile\" --dbus-service\n"));
        assert!(is_default_file_manager(&d));
        let s = file_manager_status(&d);
        assert!(s.effective_default && s.default_in_user_list && s.service_installed);
        assert!(s.login_entry);
        // Nothing to complete.
        assert!(!ensure_login_entry(&d, bin).unwrap());

        assert!(undo_default_file_manager(&d).unwrap());
        assert!(!service_file_path(&d).exists());
        assert!(!login_entry_path(&d).exists());
        assert!(!file_manager_status(&d).login_entry);
        assert!(!is_default_file_manager(&d));
        assert!(!undo_default_file_manager(&d).unwrap());
        // The user's file keeps its other content.
        let l = MimeAppsList::read(&mimeapps::user_list_path(&d)).unwrap();
        assert!(!l.default.contains_key(FOLDER_MIME));
    }

    #[test]
    fn completes_a_default_set_without_a_login_entry() {
        let (_t, d) = setup();
        let bin = Path::new("/usr/bin/everyfile");
        // Not the default: nothing is written.
        assert!(!ensure_login_entry(&d, bin).unwrap());
        assert!(!login_entry_path(&d).exists());

        // The default as an earlier version set it: no login entry.
        make_default_file_manager(&d, bin).unwrap();
        std::fs::remove_file(login_entry_path(&d)).unwrap();
        assert!(is_default_file_manager(&d));
        assert!(ensure_login_entry(&d, bin).unwrap());
        assert_eq!(
            std::fs::read_to_string(login_entry_path(&d)).unwrap(),
            login_entry_text(bin).unwrap()
        );

        // An entry the user changed (switched off here) is left as it is.
        std::fs::write(login_entry_path(&d), "[Desktop Entry]\nHidden=true\n").unwrap();
        assert!(!ensure_login_entry(&d, bin).unwrap());
        assert_eq!(
            std::fs::read_to_string(login_entry_path(&d)).unwrap(),
            "[Desktop Entry]\nHidden=true\n"
        );
        // The button writes it anew, and undo removes it whatever it holds.
        make_default_file_manager(&d, bin).unwrap();
        assert!(
            std::fs::read_to_string(login_entry_path(&d))
                .unwrap()
                .contains("Exec=")
        );
        std::fs::write(login_entry_path(&d), "[Desktop Entry]\nHidden=true\n").unwrap();
        assert!(undo_default_file_manager(&d).unwrap());
        assert!(!login_entry_path(&d).exists());
    }

    #[test]
    fn login_entry_is_a_desktop_entry_that_parses_back() {
        use crate::exec::{ExecContext, expand, split_exec};
        for bin in [
            "/usr/bin/everyfile",
            "/opt/Every where/everyfile",
            r#"/odd/a"b`c$d\e 100%/everyfile"#,
        ] {
            let text = login_entry_text(Path::new(bin)).unwrap();
            assert!(text.starts_with(SERVICE_MARKER));
            let file = crate::keyfile::parse(&text, true).unwrap();
            let entry = file.group("Desktop Entry").unwrap();
            assert_eq!(entry.string("Type").as_deref(), Some("Application"));
            let exec = entry.string("Exec").unwrap();
            let args = expand(&split_exec(&exec).unwrap(), &[], &ExecContext::default());
            assert_eq!(
                args,
                vec![vec![
                    std::ffi::OsString::from(bin),
                    std::ffi::OsString::from("--dbus-service")
                ]],
                "{exec}"
            );
        }
        assert!(login_entry_text(Path::new("everyfile")).is_err());
        assert!(login_entry_text(Path::new("/a\nb")).is_err());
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
        assert!(!login_entry_path(&d).exists());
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
