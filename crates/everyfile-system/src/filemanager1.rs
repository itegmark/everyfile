//! The `org.freedesktop.FileManager1` service on the session bus (TRD CLI-6, 7.7).
//!
//! Browsers, IDEs and portals call `ShowItems` for "Show in folder", `ShowFolders` to open
//! folders and `ShowItemProperties` for properties. Each takes a list of URIs and a startup
//! ID, which the app uses as its `XDG_ACTIVATION_TOKEN` to raise its window (CLI-3).
//!
//! The service takes the well-known name only when nobody holds it: no `ReplaceExisting`,
//! and `DoNotQueue`, so another file manager that owns the name keeps it.
//! [`FileManager1::name_acquired`] says which happened. The object is served either way,
//! on the connection's unique name.
//!
//! Calls come from other programs and are validated (ROB-3): only `file://` URIs with an
//! absolute path are kept, percent-decoded; anything else is ignored with a log line. At
//! most [`MAX_URIS`] URIs are taken from one call, and a startup ID that is too long or
//! holds control characters is dropped. A call with no usable URI is answered with
//! `InvalidArgs` and not passed on.

use std::path::PathBuf;

use zbus::blocking::Connection;
use zbus::fdo::{RequestNameFlags, RequestNameReply};

use crate::error::Result;

pub const BUS_NAME: &str = "org.freedesktop.FileManager1";
pub const OBJECT_PATH: &str = "/org/freedesktop/FileManager1";

/// URIs taken from one call; the rest are ignored.
pub const MAX_URIS: usize = 1000;

/// Startup IDs longer than this are dropped. Real tokens are well under 200 bytes.
const MAX_STARTUP_ID: usize = 1024;

/// A request from another program, with validated absolute paths.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FmRequest {
    /// Open each folder.
    ShowFolders {
        paths: Vec<PathBuf>,
        startup_id: String,
    },
    /// Open each item's folder with the item selected.
    ShowItems {
        paths: Vec<PathBuf>,
        startup_id: String,
    },
    /// Show the properties of the items.
    ShowItemProperties {
        paths: Vec<PathBuf>,
        startup_id: String,
    },
}

impl FmRequest {
    pub fn paths(&self) -> &[PathBuf] {
        match self {
            FmRequest::ShowFolders { paths, .. }
            | FmRequest::ShowItems { paths, .. }
            | FmRequest::ShowItemProperties { paths, .. } => paths,
        }
    }

    /// The activation token to raise the window with; empty when the caller gave none.
    pub fn startup_id(&self) -> &str {
        match self {
            FmRequest::ShowFolders { startup_id, .. }
            | FmRequest::ShowItems { startup_id, .. }
            | FmRequest::ShowItemProperties { startup_id, .. } => startup_id,
        }
    }
}

/// Keeps the `file://` URIs with an absolute path, percent-decoded, up to [`MAX_URIS`].
pub fn validate_uris(method: &str, uris: &[String]) -> Vec<PathBuf> {
    if uris.len() > MAX_URIS {
        log::warn!(
            "FileManager1.{method}: {} URIs, only the first {MAX_URIS} are used",
            uris.len()
        );
    }
    let mut out = Vec::new();
    for uri in uris.iter().take(MAX_URIS) {
        match everyfile_fs::address::uri_to_path(uri) {
            Some(p) if !everyfile_fs::path_bytes(&p).contains(&0) => out.push(p),
            _ => {
                // Log the scheme only: the rest may be a private file name.
                let scheme = uri.split_once(':').map_or("", |(s, _)| s);
                let scheme: String = scheme.chars().take(16).collect();
                log::info!("FileManager1.{method}: ignored a URI (scheme {scheme:?})");
            }
        }
    }
    out
}

/// The startup ID if it looks like one (printable ASCII, not too long), else empty.
pub fn validate_startup_id(id: &str) -> String {
    if id.len() <= MAX_STARTUP_ID && id.bytes().all(|b| (0x21..0x7f).contains(&b)) {
        id.to_string()
    } else {
        log::info!("FileManager1: ignored a malformed startup ID");
        String::new()
    }
}

struct Service {
    on_request: Box<dyn Fn(FmRequest) + Send + Sync>,
}

impl Service {
    fn handle(
        &self,
        method: &str,
        uris: Vec<String>,
        startup_id: String,
        make: fn(Vec<PathBuf>, String) -> FmRequest,
    ) -> zbus::fdo::Result<()> {
        let paths = validate_uris(method, &uris);
        if paths.is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs(
                "no file:// URI with an absolute path".into(),
            ));
        }
        (self.on_request)(make(paths, validate_startup_id(&startup_id)));
        Ok(())
    }
}

#[zbus::interface(name = "org.freedesktop.FileManager1")]
impl Service {
    fn show_folders(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.handle("ShowFolders", uris, startup_id, |paths, startup_id| {
            FmRequest::ShowFolders { paths, startup_id }
        })
    }

    fn show_items(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.handle("ShowItems", uris, startup_id, |paths, startup_id| {
            FmRequest::ShowItems { paths, startup_id }
        })
    }

    fn show_item_properties(&self, uris: Vec<String>, startup_id: String) -> zbus::fdo::Result<()> {
        self.handle(
            "ShowItemProperties",
            uris,
            startup_id,
            |paths, startup_id| FmRequest::ShowItemProperties { paths, startup_id },
        )
    }
}

/// The running service. Dropping it removes the object and gives the name back.
pub struct FileManager1 {
    conn: Connection,
    acquired: bool,
}

impl FileManager1 {
    /// Serves on the session bus. `on_request` runs on zbus's own thread for each valid
    /// call; it should only send the request into the app's channel and return.
    pub fn session(on_request: impl Fn(FmRequest) + Send + Sync + 'static) -> Result<Self> {
        Self::with_connection(Connection::session()?, on_request)
    }

    /// Serves on the bus at a D-Bus address, such as a private test bus.
    pub fn at_address(
        address: &str,
        on_request: impl Fn(FmRequest) + Send + Sync + 'static,
    ) -> Result<Self> {
        let conn = zbus::blocking::connection::Builder::address(address)?.build()?;
        Self::with_connection(conn, on_request)
    }

    /// Serves on an existing bus connection, which the service keeps.
    pub fn with_connection(
        conn: Connection,
        on_request: impl Fn(FmRequest) + Send + Sync + 'static,
    ) -> Result<Self> {
        conn.object_server().at(
            OBJECT_PATH,
            Service {
                on_request: Box::new(on_request),
            },
        )?;
        // zbus reports the bus's "Exists" reply as `NameTaken`.
        let acquired =
            match conn.request_name_with_flags(BUS_NAME, RequestNameFlags::DoNotQueue.into()) {
                Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
                Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => false,
                Err(zbus::Error::NameTaken) => false,
                Err(e) => return Err(e.into()),
            };
        if !acquired {
            log::info!("{BUS_NAME} is owned by another program; not replacing it");
        }
        Ok(FileManager1 { conn, acquired })
    }

    /// Whether this process now owns `org.freedesktop.FileManager1`.
    pub fn name_acquired(&self) -> bool {
        self.acquired
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

impl Drop for FileManager1 {
    fn drop(&mut self) {
        if self.acquired {
            let _ = self.conn.release_name(BUS_NAME);
        }
        let _ = self.conn.object_server().remove::<Service, _>(OBJECT_PATH);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_only_file_uris() {
        let uris: Vec<String> = [
            "file:///home/a/My%20File.txt",
            "file://localhost/etc/hosts",
            "https://example.com/x",
            "file://otherhost/x",
            "file:relative",
            "file:///bad%00nul",
            "",
            "not a uri",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(
            validate_uris("ShowItems", &uris),
            vec![
                PathBuf::from("/home/a/My File.txt"),
                PathBuf::from("/etc/hosts")
            ]
        );
    }

    #[test]
    fn caps_the_count() {
        let uris: Vec<String> = (0..MAX_URIS + 500)
            .map(|i| format!("file:///f{i}"))
            .collect();
        let paths = validate_uris("ShowFolders", &uris);
        assert_eq!(paths.len(), MAX_URIS);
        assert_eq!(paths[0], PathBuf::from("/f0"));
    }

    #[test]
    fn checks_startup_ids() {
        assert_eq!(validate_startup_id("kwin-123_TIME456"), "kwin-123_TIME456");
        assert_eq!(validate_startup_id(""), "");
        assert_eq!(validate_startup_id("a b"), "");
        assert_eq!(validate_startup_id("a\nb"), "");
        assert_eq!(validate_startup_id("é"), "");
        assert_eq!(validate_startup_id(&"x".repeat(5000)), "");
    }
}
