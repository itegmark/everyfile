//! The `org.freedesktop.FileManager1` service on the session bus (TRD CLI-6, 7.7).
//!
//! Browsers, IDEs and portals call `ShowItems` for "Show in folder", `ShowFolders` to open
//! folders and `ShowItemProperties` for properties. Each takes a list of URIs and a startup
//! ID, which the app uses as its `XDG_ACTIVATION_TOKEN` to raise its window (CLI-3).
//!
//! The name has no "default application": whoever holds it gets the calls, and a desktop's
//! own file manager may take it at login (COSMIC's helper `cosmic-files-applet` does). How
//! this service asks for the name is a [`Claim`]:
//! - [`Claim::IfFree`] takes it only when nobody holds it.
//! - [`Claim::Replace`] is for the file manager the user chose: it takes the name also from
//!   an owner that allows replacement (a program that asks with zbus's default flags does,
//!   COSMIC's among them), waits in the bus's queue behind an owner that does not, and
//!   does not let a later request take the name away.
//!
//! [`FileManager1::name_acquired`] says what happened at the start and
//! [`FileManager1::owns_name`] what holds now. The object is served either way, on the
//! connection's unique name. [`hold`] is the whole background service built on this: it
//! serves until it is asked to quit or the session's bus goes away.
//!
//! Calls come from other programs and are validated (ROB-3): only `file://` URIs with an
//! absolute path are kept, percent-decoded; anything else is ignored with a log line. At
//! most [`MAX_URIS`] URIs are taken from one call, and a startup ID that is too long or
//! holds control characters is dropped. A call with no usable URI is answered with
//! `InvalidArgs` and not passed on.

use std::path::PathBuf;
use std::sync::mpsc;
use std::time::Duration;

pub use zbus::blocking::Connection;
use zbus::blocking::fdo::DBusProxy;
use zbus::fdo::{RequestNameFlags, RequestNameReply};

use crate::error::Result;

pub const BUS_NAME: &str = "org.freedesktop.FileManager1";
pub const OBJECT_PATH: &str = "/org/freedesktop/FileManager1";
/// Everyfile's own interface on the same object, served by [`hold`] only: `Quit` ends the
/// background service.
pub const CONTROL_INTERFACE: &str = "io.github.itegmark.Everyfile.Service1";

/// How long a call this crate makes on these connections may wait for its reply.
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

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

/// The background service's own interface: see [`CONTROL_INTERFACE`].
struct Control {
    on_quit: Box<dyn Fn() + Send + Sync>,
}

#[zbus::interface(name = "io.github.itegmark.Everyfile.Service1")]
impl Control {
    fn quit(&self) {
        (self.on_quit)();
    }
}

/// How the well-known name is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Claim {
    /// Take the name only if nobody holds it now: no waiting, no replacing.
    IfFree,
    /// Take the name, also from an owner that allows replacement; wait in the bus's queue
    /// behind an owner that does not; once held, do not allow replacement.
    Replace,
}

/// A program that holds the name on a bus or waits for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Owner {
    pub pid: u32,
    /// The file name of its executable (`cosmic-files-applet`, `everyfile`); empty when it
    /// cannot be read.
    pub program: String,
    /// Its unique name on the bus (`:1.42`).
    pub bus_name: String,
}

/// The file name of a process's executable. The link's target, not `comm`, which the
/// kernel cuts to 15 bytes; a binary replaced by an upgrade keeps its name.
fn program_of(pid: u32) -> String {
    std::fs::read_link(format!("/proc/{pid}/exe"))
        .ok()
        .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
        .map(|n| n.trim_end_matches(" (deleted)").to_string())
        .unwrap_or_default()
}

/// This process's name as [`Owner::program`] gives it for others.
pub fn own_program() -> String {
    program_of(std::process::id())
}

fn claimant(dbus: &DBusProxy<'_>, bus_name: &str) -> Option<Owner> {
    let pid = dbus
        .get_connection_unix_process_id(bus_name.try_into().ok()?)
        .ok()?;
    Some(Owner {
        pid,
        program: program_of(pid),
        bus_name: bus_name.to_string(),
    })
}

/// A new connection to the session bus. A bus round trip: not for the UI thread.
pub fn session_bus() -> Result<Connection> {
    Ok(zbus::blocking::connection::Builder::session()?
        .method_timeout(CALL_TIMEOUT)
        .build()?)
}

/// A connection to the bus at a D-Bus address, such as a private test bus.
pub fn bus_at(address: &str) -> Result<Connection> {
    Ok(zbus::blocking::connection::Builder::address(address)?
        .method_timeout(CALL_TIMEOUT)
        .build()?)
}

/// Who owns `org.freedesktop.FileManager1` on this bus now; `None` when nobody does.
pub fn owner_on(conn: &Connection) -> Option<Owner> {
    let dbus = DBusProxy::new(conn).ok()?;
    let owner = dbus.get_name_owner(BUS_NAME.try_into().ok()?).ok()?;
    claimant(&dbus, owner.as_str())
}

/// The owner of the name and then those waiting for it, in the bus's order; empty when
/// nobody holds it.
pub fn claimants_on(conn: &Connection) -> Vec<Owner> {
    let Ok(dbus) = DBusProxy::new(conn) else {
        return Vec::new();
    };
    let Ok(name) = BUS_NAME.try_into() else {
        return Vec::new();
    };
    dbus.list_queued_owners(name)
        .unwrap_or_default()
        .iter()
        .filter_map(|n| claimant(&dbus, n.as_str()))
        .collect()
}

/// Asks every background service of `program` that holds or waits for the name to end
/// ([`CONTROL_INTERFACE`]). Other programs are not called. Returns how many were asked.
pub fn ask_to_quit(conn: &Connection, program: &str) -> usize {
    if program.is_empty() {
        return 0;
    }
    claimants_on(conn)
        .iter()
        .filter(|o| o.program == program)
        .filter(|o| {
            conn.call_method(
                Some(o.bus_name.as_str()),
                OBJECT_PATH,
                Some(CONTROL_INTERFACE),
                "Quit",
                &(),
            )
            .is_ok()
        })
        .count()
}

/// Has the bus read its service files again, so one that was just written or removed
/// counts for starting a program on demand.
pub fn reload_service_files(conn: &Connection) -> Result<()> {
    DBusProxy::new(conn)?.reload_config()?;
    Ok(())
}

/// The running service. Dropping it removes the object and gives the name (or the place
/// in the queue) back.
pub struct FileManager1 {
    conn: Connection,
    acquired: bool,
}

impl FileManager1 {
    /// Serves on the session bus. `on_request` runs on zbus's own thread for each valid
    /// call; it should only send the request into the app's channel and return.
    pub fn session(
        claim: Claim,
        on_request: impl Fn(FmRequest) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_connection(session_bus()?, claim, on_request)
    }

    /// Serves on the bus at a D-Bus address, such as a private test bus.
    pub fn at_address(
        address: &str,
        claim: Claim,
        on_request: impl Fn(FmRequest) + Send + Sync + 'static,
    ) -> Result<Self> {
        Self::with_connection(bus_at(address)?, claim, on_request)
    }

    /// Serves on an existing bus connection, which the service keeps.
    pub fn with_connection(
        conn: Connection,
        claim: Claim,
        on_request: impl Fn(FmRequest) + Send + Sync + 'static,
    ) -> Result<Self> {
        // The object first: a call that started this program is delivered the moment the
        // name is ours.
        conn.object_server().at(
            OBJECT_PATH,
            Service {
                on_request: Box::new(on_request),
            },
        )?;
        // Always spelled out: zbus's default set is `AllowReplacement | ReplaceExisting |
        // DoNotQueue`, which is neither claim.
        let flags = match claim {
            Claim::IfFree => RequestNameFlags::DoNotQueue.into(),
            Claim::Replace => RequestNameFlags::ReplaceExisting.into(),
        };
        // zbus reports the bus's "Exists" reply as `NameTaken`.
        let acquired = match conn.request_name_with_flags(BUS_NAME, flags) {
            Ok(RequestNameReply::PrimaryOwner | RequestNameReply::AlreadyOwner) => true,
            Ok(RequestNameReply::Exists | RequestNameReply::InQueue) => false,
            Err(zbus::Error::NameTaken) => false,
            Err(e) => return Err(e.into()),
        };
        if !acquired {
            match claim {
                Claim::IfFree => {
                    log::info!("{BUS_NAME} is owned by another program; not replacing it")
                }
                Claim::Replace => log::info!(
                    "{BUS_NAME} is owned by a program that does not allow replacement; waiting"
                ),
            }
        }
        Ok(FileManager1 { conn, acquired })
    }

    /// Whether this connection got `org.freedesktop.FileManager1` when it asked.
    pub fn name_acquired(&self) -> bool {
        self.acquired
    }

    /// Whether this connection owns the name right now (a bus round trip). After a
    /// [`Claim::Replace`] that had to wait, this turns true when the earlier owner goes.
    pub fn owns_name(&self) -> bool {
        match (owner_on(&self.conn), self.conn.unique_name()) {
            (Some(owner), Some(me)) => owner.bus_name == me.as_str(),
            _ => false,
        }
    }

    /// Also serves [`CONTROL_INTERFACE`]: `on_quit` runs on zbus's own thread when another
    /// process of the app asks this service to end.
    pub fn on_quit(&self, on_quit: impl Fn() + Send + Sync + 'static) -> Result<()> {
        self.conn.object_server().at(
            OBJECT_PATH,
            Control {
                on_quit: Box::new(on_quit),
            },
        )?;
        Ok(())
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}

impl Drop for FileManager1 {
    fn drop(&mut self) {
        // Gives back the name, or the place in the queue; harmless when it has neither.
        let _ = self.conn.release_name(BUS_NAME);
        let _ = self.conn.object_server().remove::<Service, _>(OBJECT_PATH);
        let _ = self.conn.object_server().remove::<Control, _>(OBJECT_PATH);
    }
}

/// Why [`hold`] returned.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoldEnd {
    /// Another process of the app asked it to end ([`ask_to_quit`]).
    Quit,
    /// The connection to the bus ended: the session is over.
    BusGone,
    /// Another process of the same program already holds the name or waits ahead of this
    /// one; this one is not needed.
    AnotherServes,
}

/// The background service (`everyfile --dbus-service`): serves the name on `conn` with
/// [`Claim::Replace`] and returns when it is asked to quit or the bus goes away. `program`
/// is this program's name as [`own_program`] gives it, so that of two started at the same
/// moment only the first stays. `on_request` is as for [`FileManager1::session`].
pub fn hold(
    conn: Connection,
    program: &str,
    on_request: impl Fn(FmRequest) + Send + Sync + 'static,
) -> Result<HoldEnd> {
    let (tx, rx) = mpsc::channel();
    let fm = FileManager1::with_connection(conn, Claim::Replace, on_request)?;
    let quit = tx.clone();
    fm.on_quit(move || {
        let _ = quit.send(HoldEnd::Quit);
    })?;
    let me = fm.conn.unique_name().map(|n| n.to_string());
    let ahead_of_me = claimants_on(&fm.conn)
        .into_iter()
        .take_while(|o| Some(&o.bus_name) != me.as_ref())
        .any(|o| !program.is_empty() && o.program == program);
    if ahead_of_me {
        return Ok(HoldEnd::AnotherServes);
    }
    // Every message that arrives passes this iterator too; it ends with the connection.
    let watched = fm.conn.clone();
    std::thread::Builder::new()
        .name("everyfile-bus-watch".into())
        .spawn(move || {
            for message in zbus::blocking::MessageIterator::from(watched) {
                if message.is_err() {
                    break;
                }
            }
            let _ = tx.send(HoldEnd::BusGone);
        })
        .map_err(|e| crate::error::Error::Bus {
            message: e.to_string(),
        })?;
    Ok(rx.recv().unwrap_or(HoldEnd::BusGone))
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
