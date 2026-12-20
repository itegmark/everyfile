//! Everyfile's desktop applications layer (TRD 7.7), with no GUI code (TRD DEP-3):
//!
//! - desktop entries and the applications they describe ([`AppInfo`], [`AppDb`]);
//! - default and candidate applications per the XDG MIME Applications specification
//!   (TRD OPN-2): [`AppDb::apps_for`], [`AppDb::default_for`], [`AppDb::set_default`];
//! - starting applications without a shell, detached, over D-Bus when they ask for it
//!   (TRD OPN-3, OPN-6, OPN-7): [`launch()`];
//! - the terminal for "Open in terminal" (TRD CTX-10): [`terminal_command`],
//!   [`open_terminal`];
//! - "Make Everyfile the default file manager" (TRD CLI-4, CLI-6):
//!   [`make_default_file_manager`], [`undo_default_file_manager`],
//!   [`is_default_file_manager`].
//!
//! All paths come from a [`Dirs`] value, so tests never touch the real home (TRD TEST-8).

pub mod apps;
pub mod dirs;
pub mod entry;
pub mod exec;
pub mod filemanager;
pub mod keyfile;
pub mod launch;
pub mod mimeapps;
pub mod terminal;

pub use apps::{AppDb, OverrideWarning};
pub use dirs::Dirs;
pub use entry::{AppInfo, EntryError};
pub use filemanager::{
    FileManagerStatus, ensure_login_entry, file_manager_status, is_default_file_manager,
    make_default_file_manager, undo_default_file_manager,
};
pub use launch::{LaunchOptions, launch, open_terminal, plan, spawn_detached, spawn_service};
pub use terminal::{Plan, terminal_command, terminal_run_command};

/// The applications for `mime`, default first (loads an [`AppDb`]; keep one around when
/// asking several times).
pub fn apps_for(dirs: &Dirs, mime: &str) -> Vec<AppInfo> {
    AppDb::load(dirs).apps_for(mime)
}

/// The default application for `mime` (loads an [`AppDb`]).
pub fn default_for(dirs: &Dirs, mime: &str) -> Option<AppInfo> {
    AppDb::load(dirs).default_for(mime)
}

/// "Always use this app": see [`AppDb::set_default`].
pub fn set_default(
    dirs: &Dirs,
    mime: &str,
    app_id: &str,
) -> std::io::Result<Option<OverrideWarning>> {
    AppDb::load(dirs).set_default(mime, app_id)
}
