//! Drives and file systems through UDisks2 on the system bus (TRD DEV-2 to DEV-5, 7.7).
//!
//! The mount table (`everyfile_fs::devices`) lists what is mounted. UDisks adds what the
//! kernel table cannot say: unmounted partitions of removable drives (DEV-3), which drive a
//! volume lives on, and whether that drive can be ejected or powered off (DEV-4). It also
//! does the privileged work: mounting, unmounting, ejecting and powering off, each checked
//! by polkit, which may ask the user for a password.
//!
//! Every method of [`Udisks`] is a blocking D-Bus round trip and can wait for a polkit
//! prompt for as long as the user takes. The app calls them on its own threads, never on
//! the UI thread or GPUI's executors (ROB-1).
//!
//! Replies are validated: a property with an unexpected type reads as empty, and an object
//! that lacks an expected interface is skipped (ROB-3). Nothing here panics on a malformed
//! reply.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::thread::JoinHandle;
use std::time::Duration;

use everyfile_fs::devices::Volume;
use zbus::blocking::Connection;
use zbus::fdo::ManagedObjects;
use zbus::message::Type as MessageType;
use zbus::proxy::{CacheProperties, MethodFlags};
use zbus::zvariant::{OwnedValue, Value};
use zbus::{MatchRule, MessageStream};

use crate::error::{Error, Result};

const SERVICE: &str = "org.freedesktop.UDisks2";
const ROOT: &str = "/org/freedesktop/UDisks2";
const IF_BLOCK: &str = "org.freedesktop.UDisks2.Block";
const IF_FILESYSTEM: &str = "org.freedesktop.UDisks2.Filesystem";
const IF_PARTITION: &str = "org.freedesktop.UDisks2.Partition";
const IF_DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const IF_ENCRYPTED: &str = "org.freedesktop.UDisks2.Encrypted";

/// A drive: a USB stick, an SD card reader, a disk.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DriveInfo {
    /// The D-Bus object path, passed to [`Udisks::eject`].
    pub object_path: String,
    pub vendor: String,
    pub model: String,
    /// `usb`, `sdio`, `ieee1394` or empty.
    pub connection_bus: String,
    /// The drive or its media can be removed (UDisks' `Removable`).
    pub removable: bool,
    /// The media can be taken out of the drive (card readers, optical drives).
    pub media_removable: bool,
    /// The media can be ejected by software.
    pub ejectable: bool,
    /// The drive can be powered off by software, so it is safe to pull.
    pub can_power_off: bool,
}

impl DriveInfo {
    /// Removable in the sense of the navigation pane: a USB stick, a card, a disc.
    pub fn is_removable(&self) -> bool {
        self.removable || self.media_removable
    }

    /// Whether the navigation pane offers an eject button (NAV-4, DEV-4).
    pub fn can_eject(&self) -> bool {
        self.ejectable || self.can_power_off
    }
}

/// A block device that holds a file system.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct BlockInfo {
    /// The D-Bus object path, passed to [`Udisks::mount`] and [`Udisks::unmount`].
    pub object_path: String,
    /// The device node, such as `/dev/sdb1`.
    pub device: PathBuf,
    pub label: String,
    pub uuid: String,
    /// Size in bytes.
    pub size: u64,
    /// The file system type, such as `vfat`, `exfat`, `ext4`.
    pub id_type: String,
    /// Where it is mounted now; empty when not mounted.
    pub mount_points: Vec<PathBuf>,
    pub read_only: bool,
    /// UDisks advises not to show this device.
    pub hint_ignore: bool,
    /// UDisks considers this a system device (mounting needs an administrator).
    pub hint_system: bool,
    /// UDisks advises mounting this device automatically.
    pub hint_auto: bool,
    /// A name set by a udev rule, shown when there is no label.
    pub hint_name: String,
    /// The device is a partition, not a whole disk.
    pub is_partition: bool,
    /// The device is the unlocked side of an encrypted device.
    pub is_cleartext: bool,
    /// The drive it lives on, through the encrypted device for unlocked volumes.
    pub drive: Option<DriveInfo>,
}

impl BlockInfo {
    pub fn is_mounted(&self) -> bool {
        !self.mount_points.is_empty()
    }

    /// The device lives on a removable drive.
    pub fn on_removable_drive(&self) -> bool {
        self.drive.as_ref().is_some_and(DriveInfo::is_removable)
    }

    /// A partition of a removable drive (DEV-3).
    pub fn is_removable_partition(&self) -> bool {
        self.is_partition && self.on_removable_drive()
    }

    /// The drive can be ejected or powered off (DEV-4).
    pub fn can_eject(&self) -> bool {
        self.drive.as_ref().is_some_and(DriveInfo::can_eject)
    }

    /// The name to show: the label, the udev hint, or the size ("16 GB volume").
    pub fn display_name(&self) -> String {
        if !self.label.trim().is_empty() {
            self.label.clone()
        } else if !self.hint_name.trim().is_empty() {
            self.hint_name.clone()
        } else if self.size > 0 {
            format!("{} volume", decimal_size(self.size))
        } else {
            self.device.to_string_lossy().into_owned()
        }
    }
}

/// A size in decimal units, as drives are sold: "16 GB", "500 MB".
fn decimal_size(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["bytes", "kB", "MB", "GB", "TB", "PB"];
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1000.0 && unit < UNITS.len() - 1 {
        v /= 1000.0;
        unit += 1;
    }
    if unit == 0 || v >= 10.0 {
        format!("{v:.0} {}", UNITS[unit])
    } else {
        format!("{v:.1} {}", UNITS[unit])
    }
}

/// One row of the Devices list: a mounted volume from the mount table, an unmounted
/// file system UDisks offers to mount, or both joined (DEV-1, DEV-3, NAV-4).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeviceEntry {
    /// The mounted volume, when it is mounted and the mount table shows it.
    pub volume: Option<Volume>,
    /// What UDisks knows about it; `None` for network and FUSE mounts.
    pub block: Option<BlockInfo>,
}

impl DeviceEntry {
    pub fn is_mounted(&self) -> bool {
        self.volume.is_some()
    }
}

/// Joins the mount table's volumes with UDisks' file systems: each volume gets its block
/// device where one is mounted there, and unmounted file systems on removable drives are
/// added after the volumes, in device order (DEV-3). Devices UDisks says to hide are left
/// out.
pub fn merge_devices(volumes: &[Volume], blocks: &[BlockInfo]) -> Vec<DeviceEntry> {
    let mut out: Vec<DeviceEntry> = volumes
        .iter()
        .map(|v| DeviceEntry {
            volume: Some(v.clone()),
            block: blocks
                .iter()
                .find(|b| b.mount_points.contains(&v.mount_point))
                .cloned(),
        })
        .collect();
    let mut unmounted: Vec<&BlockInfo> = blocks
        .iter()
        .filter(|b| !b.is_mounted() && !b.hint_ignore && b.on_removable_drive())
        .collect();
    unmounted.sort_by(|a, b| a.device.cmp(&b.device));
    out.extend(unmounted.into_iter().map(|b| DeviceEntry {
        volume: None,
        block: Some(b.clone()),
    }));
    out
}

/// The UDisks file system that holds `path`, if any: the kernel mount point closest above
/// `path` (from `mount_points`, the full kernel table), matched to the block device
/// mounted there. A path on a mount UDisks does not manage (a network share, a bind
/// mount over a folder of the volume) gives `None`.
pub fn block_for_path<'a>(
    blocks: &'a [BlockInfo],
    mount_points: &[PathBuf],
    path: &Path,
) -> Option<&'a BlockInfo> {
    if !path.is_absolute() {
        return None;
    }
    let mp = mount_points
        .iter()
        .filter(|m| path.starts_with(m))
        .max_by_key(|m| m.components().count())?;
    blocks
        .iter()
        .find(|b| b.mount_points.iter().any(|p| p == mp))
}

// ---- Reading properties without trusting their types (ROB-3) ----

type Props = HashMap<String, OwnedValue>;

fn prop<'a>(props: &'a Props, key: &str) -> Option<&'a Value<'static>> {
    let mut v: &Value<'static> = props.get(key)?;
    while let Value::Value(inner) = v {
        v = inner;
    }
    Some(v)
}

fn str_prop(props: &Props, key: &str) -> String {
    match prop(props, key) {
        Some(Value::Str(s)) => s.to_string(),
        _ => String::new(),
    }
}

fn bool_prop(props: &Props, key: &str) -> bool {
    matches!(prop(props, key), Some(Value::Bool(true)))
}

fn u64_prop(props: &Props, key: &str) -> u64 {
    match prop(props, key) {
        Some(Value::U64(n)) => *n,
        _ => 0,
    }
}

/// An object path property; `/` (UDisks' "none") reads as `None`.
fn path_prop(props: &Props, key: &str) -> Option<String> {
    match prop(props, key) {
        Some(Value::ObjectPath(p)) if p.as_str() != "/" => Some(p.as_str().to_string()),
        _ => None,
    }
}

/// `ay` as bytes, without the trailing NUL UDisks adds.
fn bytes_of(v: &Value<'_>) -> Option<Vec<u8>> {
    let mut v = v;
    while let Value::Value(inner) = v {
        v = inner;
    }
    let Value::Array(a) = v else { return None };
    let mut out: Vec<u8> = a
        .inner()
        .iter()
        .map(|x| match x {
            Value::U8(b) => Some(*b),
            _ => None,
        })
        .collect::<Option<_>>()?;
    while out.last() == Some(&0) {
        out.pop();
    }
    Some(out)
}

fn bytes_prop(props: &Props, key: &str) -> Vec<u8> {
    prop(props, key).and_then(bytes_of).unwrap_or_default()
}

/// `aay` as absolute paths; anything else is dropped.
fn paths_prop(props: &Props, key: &str) -> Vec<PathBuf> {
    let Some(Value::Array(a)) = prop(props, key) else {
        return Vec::new();
    };
    a.inner()
        .iter()
        .filter_map(bytes_of)
        .filter(|b| b.first() == Some(&b'/') && !b.contains(&0))
        .map(|b| everyfile_fs::path_from_bytes(&b))
        .collect()
}

/// The managed objects by path and interface name, in path order.
struct Objects<'a> {
    by_path: BTreeMap<&'a str, HashMap<&'a str, &'a Props>>,
}

impl<'a> Objects<'a> {
    fn new(objects: &'a ManagedObjects) -> Self {
        let by_path = objects
            .iter()
            .map(|(path, ifaces)| {
                (
                    path.as_str(),
                    ifaces.iter().map(|(n, p)| (n.as_str(), p)).collect(),
                )
            })
            .collect();
        Objects { by_path }
    }

    fn iface(&self, path: &str, iface: &str) -> Option<&'a Props> {
        self.by_path.get(path)?.get(iface).copied()
    }

    fn drive(&self, path: &str) -> Option<DriveInfo> {
        let p = self.iface(path, IF_DRIVE)?;
        Some(DriveInfo {
            object_path: path.to_string(),
            vendor: str_prop(p, "Vendor").trim().to_string(),
            model: str_prop(p, "Model").trim().to_string(),
            connection_bus: str_prop(p, "ConnectionBus"),
            removable: bool_prop(p, "Removable"),
            media_removable: bool_prop(p, "MediaRemovable"),
            ejectable: bool_prop(p, "Ejectable"),
            can_power_off: bool_prop(p, "CanPowerOff"),
        })
    }

    /// The drive object of a block, through its encrypted backing device when it is the
    /// cleartext side of one (one level deep, as UDisks reports it).
    fn drive_path_of_block(&self, block: &Props) -> Option<String> {
        path_prop(block, "Drive").or_else(|| {
            let backing = path_prop(block, "CryptoBackingDevice")?;
            path_prop(self.iface(&backing, IF_BLOCK)?, "Drive")
        })
    }

    fn drives(&self) -> Vec<DriveInfo> {
        self.by_path.keys().filter_map(|p| self.drive(p)).collect()
    }

    fn blocks(&self) -> Vec<BlockInfo> {
        let mut out = Vec::new();
        for (path, ifaces) in &self.by_path {
            let (Some(b), Some(fs)) = (ifaces.get(IF_BLOCK), ifaces.get(IF_FILESYSTEM)) else {
                continue;
            };
            let device = bytes_prop(b, "PreferredDevice");
            let device = if device.is_empty() {
                bytes_prop(b, "Device")
            } else {
                device
            };
            out.push(BlockInfo {
                object_path: path.to_string(),
                device: everyfile_fs::path_from_bytes(&device),
                label: str_prop(b, "IdLabel"),
                uuid: str_prop(b, "IdUUID"),
                size: u64_prop(b, "Size"),
                id_type: str_prop(b, "IdType"),
                mount_points: paths_prop(fs, "MountPoints"),
                read_only: bool_prop(b, "ReadOnly"),
                hint_ignore: bool_prop(b, "HintIgnore"),
                hint_system: bool_prop(b, "HintSystem"),
                hint_auto: bool_prop(b, "HintAuto"),
                hint_name: str_prop(b, "HintName"),
                is_partition: ifaces.contains_key(IF_PARTITION),
                is_cleartext: path_prop(b, "CryptoBackingDevice").is_some(),
                drive: self.drive_path_of_block(b).and_then(|d| self.drive(&d)),
            });
        }
        out.sort_by(|a, b| a.device.cmp(&b.device));
        out
    }

    /// What ejecting a drive takes: unmount its file systems, lock its unlocked encrypted
    /// devices, then eject and power off as the drive allows.
    fn eject_plan(&self, drive: &str) -> Result<EjectPlan> {
        let d = self.drive(drive).ok_or_else(|| Error::NotFound {
            message: format!("no drive at {drive}"),
        })?;
        let mut plan = EjectPlan {
            unmount: Vec::new(),
            lock: Vec::new(),
            eject: d.ejectable,
            power_off: d.can_power_off,
        };
        for (path, ifaces) in &self.by_path {
            let Some(b) = ifaces.get(IF_BLOCK) else {
                continue;
            };
            if self.drive_path_of_block(b).as_deref() != Some(drive) {
                continue;
            }
            if let Some(fs) = ifaces.get(IF_FILESYSTEM)
                && !paths_prop(fs, "MountPoints").is_empty()
            {
                plan.unmount.push(path.to_string());
            }
            if let Some(enc) = ifaces.get(IF_ENCRYPTED)
                && path_prop(enc, "CleartextDevice").is_some()
            {
                plan.lock.push(path.to_string());
            }
        }
        Ok(plan)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct EjectPlan {
    unmount: Vec<String>,
    lock: Vec<String>,
    eject: bool,
    power_off: bool,
}

/// Accepts only UDisks object paths, so a stray string from the UI never reaches the bus.
fn check_object_path(path: &str) -> Result<()> {
    let ok = path
        .strip_prefix(ROOT)
        .is_some_and(|rest| rest.starts_with('/'))
        && zbus::zvariant::ObjectPath::try_from(path).is_ok();
    if ok {
        Ok(())
    } else {
        Err(Error::NotFound {
            message: format!("not a UDisks object: {path:?}"),
        })
    }
}

/// A client of UDisks2. Cheap to clone; clones share one bus connection.
#[derive(Clone)]
pub struct Udisks {
    conn: Connection,
}

impl Udisks {
    /// Connects to the system bus, where UDisks2 lives.
    pub fn system() -> Result<Udisks> {
        Ok(Udisks {
            conn: Connection::system()?,
        })
    }

    /// Connects to the bus at a D-Bus address, such as a private test bus.
    pub fn at_address(address: &str) -> Result<Udisks> {
        let conn = zbus::blocking::connection::Builder::address(address)?.build()?;
        Ok(Udisks { conn })
    }

    /// Uses an existing connection.
    pub fn with_connection(conn: Connection) -> Udisks {
        Udisks { conn }
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    fn proxy(&self, path: &str, iface: &str) -> Result<zbus::blocking::Proxy<'static>> {
        Ok(zbus::blocking::proxy::Builder::new(&self.conn)
            .destination(SERVICE)?
            .path(path.to_string())?
            .interface(iface.to_string())?
            .cache_properties(CacheProperties::No)
            .build()?)
    }

    fn managed_objects(&self) -> Result<ManagedObjects> {
        let p = self.proxy(ROOT, "org.freedesktop.DBus.ObjectManager")?;
        Ok(p.call("GetManagedObjects", &())?)
    }

    /// Calls a UDisks method that takes only an options dictionary. Polkit may prompt the
    /// user (`auth.no_user_interaction` false and the interactive-authorization flag).
    fn call_with_options<R>(&self, path: &str, iface: &str, method: &str) -> Result<R>
    where
        R: for<'d> zbus::zvariant::DynamicDeserialize<'d>,
    {
        check_object_path(path)?;
        let mut options: HashMap<&str, Value<'_>> = HashMap::new();
        options.insert("auth.no_user_interaction", Value::Bool(false));
        let p = self.proxy(path, iface)?;
        p.call_with_flags(
            method,
            MethodFlags::AllowInteractiveAuth.into(),
            &(options,),
        )?
        .ok_or_else(|| Error::Bus {
            message: format!("no reply to {method}"),
        })
    }

    /// File systems known to UDisks, with their drives, in device order (DEV-3, DEV-5).
    /// Read-only.
    pub fn list(&self) -> Result<Vec<BlockInfo>> {
        let objects = self.managed_objects()?;
        Ok(Objects::new(&objects).blocks())
    }

    /// Drives known to UDisks, in object-path order. Read-only.
    pub fn drives(&self) -> Result<Vec<DriveInfo>> {
        let objects = self.managed_objects()?;
        Ok(Objects::new(&objects).drives())
    }

    /// The UDisks file system holding `path` and its drive, for an eject button on a
    /// navigation-pane entry (DEV-4). Read-only. See [`block_for_path`].
    pub fn block_for_mount_point(&self, path: &Path) -> Result<Option<BlockInfo>> {
        let blocks = self.list()?;
        let mount_points = everyfile_fs::devices::mount_points();
        Ok(block_for_path(&blocks, &mount_points, path).cloned())
    }

    /// Mounts a file system and returns where (DEV-3). Polkit may ask for a password. If
    /// it is mounted already, returns its current mount point.
    pub fn mount(&self, block: &str) -> Result<PathBuf> {
        match self.call_with_options::<String>(block, IF_FILESYSTEM, "Mount") {
            Ok(at) if at.starts_with('/') && !at.contains('\0') => Ok(PathBuf::from(at)),
            Ok(at) => Err(Error::Bus {
                message: format!("UDisks returned a malformed mount point: {at:?}"),
            }),
            Err(Error::Failed { name, message }) if name.ends_with(".AlreadyMounted") => self
                .list()?
                .into_iter()
                .find(|b| b.object_path == block)
                .and_then(|b| b.mount_points.into_iter().next())
                .ok_or(Error::Failed { name, message }),
            Err(e) => Err(e),
        }
    }

    /// Unmounts a file system. A file system in use gives [`Error::Busy`] with UDisks'
    /// message (DEV-4).
    pub fn unmount(&self, block: &str) -> Result<()> {
        self.call_with_options::<()>(block, IF_FILESYSTEM, "Unmount")
    }

    /// Ejects a drive (DEV-4): unmounts every file system on it, locks its unlocked
    /// encrypted devices, ejects the media when the drive supports that, and powers the
    /// drive off when it can. The first failing unmount stops the eject and is returned
    /// (an in-use volume gives [`Error::Busy`]). A failed media eject is not reported when
    /// the drive is powered off after it; a failed power-off after a good eject is logged
    /// only, because the volume is already safe to remove.
    pub fn eject(&self, drive: &str) -> Result<()> {
        check_object_path(drive)?;
        let objects = self.managed_objects()?;
        let plan = Objects::new(&objects).eject_plan(drive)?;
        for b in &plan.unmount {
            self.unmount(b)?;
        }
        for b in &plan.lock {
            self.call_with_options::<()>(b, IF_ENCRYPTED, "Lock")?;
        }
        let mut ejected = false;
        if plan.eject {
            match self.call_with_options::<()>(drive, IF_DRIVE, "Eject") {
                Ok(()) => ejected = true,
                Err(e @ (Error::Cancelled { .. } | Error::NotAuthorized { .. })) => return Err(e),
                Err(e) if plan.power_off => {
                    log::info!("eject of {drive} failed: {e}; powering off")
                }
                Err(e) => return Err(e),
            }
        }
        if plan.power_off {
            match self.call_with_options::<()>(drive, IF_DRIVE, "PowerOff") {
                Ok(()) => {}
                Err(e) if ejected => log::info!("power off of {drive} failed: {e}"),
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    /// Calls `on_change` on its own thread whenever UDisks reports a change: an object
    /// added or removed (a drive plugged in or pulled), a property changed (mounted,
    /// unmounted, media inserted), or the daemon restarted (DEV-2). Changes that arrive
    /// within 50 ms of each other give one call. The callback should only send a message
    /// and return: it must not call back into this client (the signal queue of the shared
    /// connection is not drained while it runs; call [`Udisks::list`] from the thread that
    /// receives the message instead). Dropping the
    /// returned [`UdisksWatcher`] stops the thread.
    pub fn watch(&self, on_change: impl Fn() + Send + 'static) -> Result<UdisksWatcher> {
        let conn = self.conn.inner().clone();
        let rules = [
            MatchRule::builder()
                .msg_type(MessageType::Signal)
                .interface("org.freedesktop.DBus.ObjectManager")?
                .path_namespace(ROOT)?
                .build(),
            MatchRule::builder()
                .msg_type(MessageType::Signal)
                .interface("org.freedesktop.DBus.Properties")?
                .member("PropertiesChanged")?
                .path_namespace(ROOT)?
                .build(),
            MatchRule::builder()
                .msg_type(MessageType::Signal)
                .sender("org.freedesktop.DBus")?
                .interface("org.freedesktop.DBus")?
                .member("NameOwnerChanged")?
                .arg(0, SERVICE)?
                .build(),
        ];
        let streams = async_io::block_on(async {
            let [a, b, c] = rules;
            Ok::<_, zbus::Error>([
                MessageStream::for_match_rule(a, &conn, None).await?,
                MessageStream::for_match_rule(b, &conn, None).await?,
                MessageStream::for_match_rule(c, &conn, None).await?,
            ])
        })?;
        let (stop_tx, stop_rx) = async_channel::bounded::<()>(1);
        let thread = std::thread::Builder::new()
            .name("udisks-watch".into())
            .spawn(move || async_io::block_on(watch_loop(streams, stop_rx, on_change)))
            .map_err(|e| Error::Bus {
                message: e.to_string(),
            })?;
        Ok(UdisksWatcher {
            stop: Some(stop_tx),
            thread: Some(thread),
        })
    }
}

/// Resolves when the stop channel closes, which happens when the watcher is dropped.
async fn until_stopped<T>(stop: &async_channel::Receiver<()>) -> Option<T> {
    let _ = stop.recv().await;
    None
}

async fn watch_loop(
    streams: [MessageStream; 3],
    stop: async_channel::Receiver<()>,
    on_change: impl Fn(),
) {
    use futures_lite::{StreamExt, future, stream};
    let [a, b, c] = streams;
    let mut merged = stream::race(a, stream::race(b, c));
    loop {
        let first = future::or(async { Some(merged.next().await) }, until_stopped(&stop)).await;
        match first {
            None | Some(None) => return,
            Some(Some(Err(e))) => {
                log::warn!("UDisks signal stream: {e}");
                continue;
            }
            Some(Some(Ok(_))) => {}
        }
        // Coalesce a burst (one plug-in sends a dozen signals).
        let deadline = std::time::Instant::now() + Duration::from_millis(50);
        loop {
            let next = future::or(async { merged.next().await.map(|_| ()) }, async {
                async_io::Timer::at(deadline).await;
                None
            })
            .await;
            if next.is_none() {
                break;
            }
        }
        on_change();
    }
}

/// A running UDisks change watch. Dropping it stops the thread and waits for it to end.
pub struct UdisksWatcher {
    stop: Option<async_channel::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for UdisksWatcher {
    fn drop(&mut self) {
        drop(self.stop.take()); // Closing the channel ends the loop.
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use everyfile_fs::devices::VolumeKind;
    use zbus::names::OwnedInterfaceName;
    use zbus::zvariant::{ObjectPath, OwnedObjectPath};

    fn ov(v: Value<'_>) -> OwnedValue {
        OwnedValue::try_from(v).unwrap()
    }

    fn bytes(s: &str) -> Value<'static> {
        let mut b = s.as_bytes().to_vec();
        b.push(0);
        Value::from(b)
    }

    fn opath(s: &str) -> Value<'static> {
        Value::from(ObjectPath::try_from(s.to_string()).unwrap())
    }

    type Obj = Vec<(&'static str, Vec<(&'static str, Value<'static>)>)>;

    fn objects(list: Vec<(&str, Obj)>) -> ManagedObjects {
        list.into_iter()
            .map(|(path, ifaces)| {
                (
                    OwnedObjectPath::try_from(path.to_string()).unwrap(),
                    ifaces
                        .into_iter()
                        .map(|(name, props)| {
                            (
                                OwnedInterfaceName::try_from(name.to_string()).unwrap(),
                                props
                                    .into_iter()
                                    .map(|(k, v)| (k.to_string(), ov(v)))
                                    .collect(),
                            )
                        })
                        .collect(),
                )
            })
            .collect()
    }

    const DRIVE: &str = "/org/freedesktop/UDisks2/drives/Stick";
    const SDB1: &str = "/org/freedesktop/UDisks2/block_devices/sdb1";

    fn sample() -> ManagedObjects {
        let mounted = Value::from(vec![bytes("/run/media/a/STICK")]);
        objects(vec![
            (
                DRIVE,
                vec![(
                    IF_DRIVE,
                    vec![
                        ("Vendor", Value::from("Acme ")),
                        ("Model", Value::from("Stick")),
                        ("Removable", Value::from(true)),
                        ("Ejectable", Value::from(true)),
                        ("CanPowerOff", Value::from(true)),
                        ("ConnectionBus", Value::from("usb")),
                    ],
                )],
            ),
            (
                SDB1,
                vec![
                    (
                        IF_BLOCK,
                        vec![
                            ("Device", bytes("/dev/sdb1")),
                            ("IdLabel", Value::from("STICK")),
                            ("IdUUID", Value::from("AB-CD")),
                            ("IdType", Value::from("vfat")),
                            ("Size", Value::from(16_000_000_000u64)),
                            ("Drive", opath(DRIVE)),
                        ],
                    ),
                    (IF_FILESYSTEM, vec![("MountPoints", mounted)]),
                    (IF_PARTITION, vec![("Number", Value::from(1u32))]),
                ],
            ),
            (
                "/org/freedesktop/UDisks2/block_devices/sdb2",
                vec![
                    (
                        IF_BLOCK,
                        vec![
                            ("Device", bytes("/dev/sdb2")),
                            ("Size", Value::from(2_500_000_000u64)),
                            ("Drive", opath(DRIVE)),
                            ("CryptoBackingDevice", opath("/")),
                        ],
                    ),
                    (
                        IF_ENCRYPTED,
                        vec![(
                            "CleartextDevice",
                            opath("/org/freedesktop/UDisks2/block_devices/dm_2d0"),
                        )],
                    ),
                    (IF_PARTITION, vec![]),
                ],
            ),
            (
                "/org/freedesktop/UDisks2/block_devices/dm_2d0",
                vec![
                    (
                        IF_BLOCK,
                        vec![
                            ("Device", bytes("/dev/dm-0")),
                            ("PreferredDevice", bytes("/dev/mapper/luks-1")),
                            ("Drive", opath("/")),
                            (
                                "CryptoBackingDevice",
                                opath("/org/freedesktop/UDisks2/block_devices/sdb2"),
                            ),
                        ],
                    ),
                    (
                        IF_FILESYSTEM,
                        vec![("MountPoints", Value::from(Vec::<Vec<u8>>::new()))],
                    ),
                ],
            ),
            (
                // Malformed: wrong types everywhere. Must not panic, must read as empty.
                "/org/freedesktop/UDisks2/block_devices/bad",
                vec![
                    (
                        IF_BLOCK,
                        vec![
                            ("Device", Value::from("not bytes")),
                            ("Size", Value::from("big")),
                            ("Drive", Value::from(7u32)),
                            ("HintIgnore", Value::from(1u8)),
                        ],
                    ),
                    (IF_FILESYSTEM, vec![("MountPoints", Value::from("x"))]),
                ],
            ),
        ])
    }

    #[test]
    fn reads_blocks_and_drives() {
        let objs = sample();
        let o = Objects::new(&objs);
        let blocks = o.blocks();
        let devices: Vec<_> = blocks.iter().map(|b| b.device.clone()).collect();
        assert_eq!(
            devices,
            vec![
                PathBuf::from(""),
                PathBuf::from("/dev/mapper/luks-1"),
                PathBuf::from("/dev/sdb1")
            ]
        );
        let bad = &blocks[0];
        assert_eq!(
            (bad.size, bad.hint_ignore, bad.drive.is_none()),
            (0, false, true)
        );
        assert!(bad.mount_points.is_empty());

        let luks = &blocks[1];
        assert!(luks.is_cleartext);
        assert!(!luks.is_partition);
        assert_eq!(luks.drive.as_ref().unwrap().object_path, DRIVE);

        let sdb1 = &blocks[2];
        assert_eq!(sdb1.label, "STICK");
        assert_eq!(sdb1.uuid, "AB-CD");
        assert_eq!(sdb1.id_type, "vfat");
        assert_eq!(sdb1.size, 16_000_000_000);
        assert_eq!(sdb1.mount_points, vec![PathBuf::from("/run/media/a/STICK")]);
        assert!(sdb1.is_removable_partition());
        assert!(sdb1.can_eject());
        let d = sdb1.drive.as_ref().unwrap();
        assert_eq!((d.vendor.as_str(), d.model.as_str()), ("Acme", "Stick"));
        assert_eq!(o.drives().len(), 1);
    }

    #[test]
    fn plans_an_eject() {
        let objs = sample();
        let plan = Objects::new(&objs).eject_plan(DRIVE).unwrap();
        assert_eq!(
            plan,
            EjectPlan {
                unmount: vec![SDB1.to_string()],
                lock: vec!["/org/freedesktop/UDisks2/block_devices/sdb2".to_string()],
                eject: true,
                power_off: true,
            }
        );
        assert!(matches!(
            Objects::new(&objs).eject_plan("/org/freedesktop/UDisks2/drives/None"),
            Err(Error::NotFound { .. })
        ));
    }

    #[test]
    fn names_and_sizes() {
        let mut b = BlockInfo {
            size: 16_013_000_000,
            ..Default::default()
        };
        assert_eq!(b.display_name(), "16 GB volume");
        b.size = 1_500_000_000;
        assert_eq!(b.display_name(), "1.5 GB volume");
        b.size = 999;
        assert_eq!(b.display_name(), "999 bytes volume");
        b.hint_name = "Card".into();
        assert_eq!(b.display_name(), "Card");
        b.label = "PHOTOS".into();
        assert_eq!(b.display_name(), "PHOTOS");
    }

    #[test]
    fn object_paths_are_checked() {
        assert!(check_object_path(SDB1).is_ok());
        assert!(check_object_path("/org/freedesktop/UDisks2").is_err());
        assert!(check_object_path("/org/freedesktop/UDisks2Evil/x").is_err());
        assert!(check_object_path("/org/freedesktop/UDisks2/a b").is_err());
        assert!(check_object_path("").is_err());
        assert!(check_object_path("/dev/sdb1").is_err());
    }

    #[test]
    fn merges_volumes_and_unmounted_partitions() {
        let objs = sample();
        let mut blocks = Objects::new(&objs).blocks();
        blocks.push(BlockInfo {
            object_path: "/org/freedesktop/UDisks2/block_devices/sdc1".into(),
            device: "/dev/sdc1".into(),
            is_partition: true,
            hint_ignore: true,
            drive: blocks[2].drive.clone(),
            ..Default::default()
        });
        blocks.push(BlockInfo {
            object_path: "/org/freedesktop/UDisks2/block_devices/nvme0n1p5".into(),
            device: "/dev/nvme0n1p5".into(),
            is_partition: true,
            drive: Some(DriveInfo::default()),
            ..Default::default()
        });
        let volumes = vec![
            Volume {
                label: "File system".into(),
                mount_point: "/".into(),
                fs_type: "ext4".into(),
                kind: VolumeKind::Root,
            },
            Volume {
                label: "STICK".into(),
                mount_point: "/run/media/a/STICK".into(),
                fs_type: "vfat".into(),
                kind: VolumeKind::Removable,
            },
        ];
        let merged = merge_devices(&volumes, &blocks);
        let summary: Vec<_> = merged
            .iter()
            .map(|e| {
                (
                    e.volume.as_ref().map(|v| v.mount_point.clone()),
                    e.block.as_ref().map(|b| b.device.clone()),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (Some("/".into()), None),
                (Some("/run/media/a/STICK".into()), Some("/dev/sdb1".into())),
                // Unmounted on the removable drive; the ignored one and the internal one
                // are left out.
                (None, Some("/dev/mapper/luks-1".into())),
            ]
        );
    }

    #[test]
    fn finds_the_block_of_a_path() {
        let objs = sample();
        let blocks = Objects::new(&objs).blocks();
        let kernel: Vec<PathBuf> = ["/", "/run/media/a/STICK", "/run/media/a/STICK/bind"]
            .iter()
            .map(PathBuf::from)
            .collect();
        let dev = |p: &str| block_for_path(&blocks, &kernel, Path::new(p)).map(|b| &b.device);
        assert_eq!(dev("/run/media/a/STICK"), Some(&PathBuf::from("/dev/sdb1")));
        assert_eq!(
            dev("/run/media/a/STICK/photos/x.jpg"),
            Some(&PathBuf::from("/dev/sdb1"))
        );
        // Under another mount inside the volume: not the stick.
        assert_eq!(dev("/run/media/a/STICK/bind/x"), None);
        // Component-wise, not a string prefix.
        assert_eq!(dev("/run/media/a/STICKY"), None);
        assert_eq!(dev("/home"), None);
        assert_eq!(dev("relative/path"), None);
    }
}
