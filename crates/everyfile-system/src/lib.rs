//! Everyfile's system services. Nothing here depends on the GUI toolkit (TRD DEP-3), and
//! nothing pulls tokio: D-Bus goes through zbus 5 with its async-io backend (TRD 7.5).
//!
//! - [`mountwatch`]: wakes the app when the mount table changes, through `poll` on
//!   `/proc/self/mountinfo`, with no timer (DEV-2).
//! - [`udisks`]: drives and file systems from UDisks2 on the system bus: list, mount,
//!   unmount, eject and power off, and change notifications (DEV-2 to DEV-5).
//! - [`filemanager1`]: the `org.freedesktop.FileManager1` service on the session bus, so
//!   other apps can show folders and files in Everyfile (CLI-6).
//! - [`scope`]: a systemd scope of its own for a program the app started.
//!
//! Every call here may block (a D-Bus round trip, a polkit prompt). The app calls them on
//! threads it owns, never on the UI thread or on GPUI's executors (ROB-1). Notifications
//! come through callbacks that run on this crate's own threads; the app forwards them into
//! a channel its UI task reads.

pub mod error;
pub mod filemanager1;
pub mod mountwatch;
pub mod scope;
pub mod udisks;

pub use error::{Error, Result};
pub use filemanager1::{Claim, FileManager1, FmRequest, HoldEnd, Owner};
pub use mountwatch::MountWatcher;
pub use udisks::{BlockInfo, DeviceEntry, DriveInfo, Udisks, UdisksWatcher};
