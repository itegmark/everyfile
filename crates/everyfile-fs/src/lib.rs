//! Everyfile's file-system layer. Nothing here depends on the GUI toolkit (TRD DEP-3), so
//! all of it is testable without a window.
//!
//! - [`listing`]: reads one folder, names first and metadata second, without following
//!   links or triggering automounts.
//! - [`natural`]: the name order of the file list (case-insensitive, digit runs as numbers).
//! - [`mime`]: readable file types and icon categories from the shared MIME database.
//! - [`places`]: the home folder, the XDG user folders and the trash folders.
//! - [`devices`]: the volumes the navigation pane lists, and free space.
//! - [`watch`]: inotify watches on the folders that are on screen.
//! - [`address`]: what text typed into the address bar means.
//! - [`ops`]: file operations as jobs, with conflicts, errors and undo.
//! - [`trash`]: the FreeDesktop trash.

pub mod address;
pub mod devices;
pub mod listing;
pub mod mime;
pub mod natural;
pub mod ops;
pub mod places;
pub mod trash;
pub mod watch;

use std::ffi::OsStr;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// A path from raw bytes.
pub fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(bytes))
}

/// The raw bytes of a path.
pub fn path_bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

/// Bytes shown as text: invalid UTF-8 becomes U+FFFD (TRD LST-12).
pub fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}
