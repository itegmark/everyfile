//! Everyfile's optional privileged change watcher (TRD 7.6, IDX-6, SEC-3, SEC-5, R8).
//!
//! A system service watches whole file systems with fanotify and tells each app which of
//! the directories it registered changed, so the app can re-read them and update its index
//! (ENG-5) without rescanning the disk. Names and paths never leave the service.
//!
//! - [`protocol`]: the messages on the Unix socket.
//! - [`handle`]: file handles of directories (`name_to_handle_at`).
//! - [`client`]: what the app links: [`client::Watcher`].
//! - [`service`]: the service itself, used by the `everyfile-watchd` binary; its event
//!   source is a trait so tests can run it without privileges.

pub mod client;
pub mod handle;
pub mod protocol;
pub mod service;

pub use client::{ConnectError, Connection, WatchEvent, Watcher, WatcherOptions};
pub use protocol::DEFAULT_SOCKET;
