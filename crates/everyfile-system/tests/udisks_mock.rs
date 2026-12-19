//! The UDisks2 client against a fake UDisks2 on a private bus. Mount, unmount, eject and
//! power off are only ever called on this fake (never on the real system bus).

mod common;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, mpsc};
use std::time::Duration;

use everyfile_system::{Error, Udisks};
use zbus::blocking::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

const ROOT: &str = "/org/freedesktop/UDisks2";
const STICK: &str = "/org/freedesktop/UDisks2/drives/Stick";
const DISK: &str = "/org/freedesktop/UDisks2/drives/Disk";
const SDB1: &str = "/org/freedesktop/UDisks2/block_devices/sdb1";
const SDC1: &str = "/org/freedesktop/UDisks2/block_devices/sdc1";

#[derive(Clone, Debug, PartialEq)]
struct Call {
    path: String,
    method: String,
    no_user_interaction: Option<bool>,
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<Call>>>);

impl Log {
    fn push(&self, path: &str, method: &str, options: &HashMap<String, OwnedValue>) {
        let no_user_interaction = match options.get("auth.no_user_interaction").map(|v| &**v) {
            Some(Value::Bool(b)) => Some(*b),
            _ => None,
        };
        self.0.lock().unwrap().push(Call {
            path: path.into(),
            method: method.into(),
            no_user_interaction,
        });
    }

    fn methods(&self) -> Vec<(String, String)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .map(|c| (c.path.clone(), c.method.clone()))
            .collect()
    }
}

#[derive(zbus::DBusError, Debug)]
#[zbus(prefix = "org.freedesktop.UDisks2.Error")]
enum UdError {
    #[zbus(error)]
    ZBus(zbus::Error),
    DeviceBusy(String),
    AlreadyMounted(String),
}

fn nul(s: &str) -> Vec<u8> {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    b
}

fn opath(s: &str) -> OwnedObjectPath {
    OwnedObjectPath::try_from(s.to_string()).unwrap()
}

struct FakeBlock {
    device: String,
    label: String,
    drive: String,
}

#[zbus::interface(name = "org.freedesktop.UDisks2.Block")]
impl FakeBlock {
    #[zbus(property)]
    fn device(&self) -> Vec<u8> {
        nul(&self.device)
    }
    #[zbus(property)]
    fn id_label(&self) -> String {
        self.label.clone()
    }
    #[zbus(property, name = "IdUUID")]
    fn id_uuid(&self) -> String {
        format!("UUID-{}", self.label)
    }
    #[zbus(property)]
    fn id_type(&self) -> String {
        "vfat".into()
    }
    #[zbus(property)]
    fn size(&self) -> u64 {
        8_000_000_000
    }
    #[zbus(property)]
    fn drive(&self) -> OwnedObjectPath {
        opath(&self.drive)
    }
    #[zbus(property)]
    fn hint_ignore(&self) -> bool {
        false
    }
    #[zbus(property)]
    fn hint_system(&self) -> bool {
        false
    }
}

struct FakeFs {
    path: String,
    mount_at: String,
    mount_points: Vec<Vec<u8>>,
    busy: bool,
    log: Log,
}

#[zbus::interface(name = "org.freedesktop.UDisks2.Filesystem")]
impl FakeFs {
    #[zbus(property)]
    fn mount_points(&self) -> Vec<Vec<u8>> {
        self.mount_points.clone()
    }

    async fn mount(
        &mut self,
        options: HashMap<String, OwnedValue>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<String, UdError> {
        self.log.push(&self.path, "Mount", &options);
        if !self.mount_points.is_empty() {
            return Err(UdError::AlreadyMounted(format!(
                "Device is already mounted at `{}'.",
                self.mount_at
            )));
        }
        self.mount_points = vec![nul(&self.mount_at)];
        self.mount_points_changed(&emitter).await?;
        Ok(self.mount_at.clone())
    }

    async fn unmount(
        &mut self,
        options: HashMap<String, OwnedValue>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) -> Result<(), UdError> {
        self.log.push(&self.path, "Unmount", &options);
        if self.busy {
            return Err(UdError::DeviceBusy(
                "Error unmounting /dev/sdc1: target is busy".into(),
            ));
        }
        self.mount_points.clear();
        self.mount_points_changed(&emitter).await?;
        Ok(())
    }
}

struct FakePartition;

#[zbus::interface(name = "org.freedesktop.UDisks2.Partition")]
impl FakePartition {
    #[zbus(property)]
    fn number(&self) -> u32 {
        1
    }
}

struct FakeDrive {
    path: String,
    removable: bool,
    can_power_off: bool,
    log: Log,
}

#[zbus::interface(name = "org.freedesktop.UDisks2.Drive")]
impl FakeDrive {
    #[zbus(property)]
    fn vendor(&self) -> String {
        "Acme".into()
    }
    #[zbus(property)]
    fn model(&self) -> String {
        "Fake".into()
    }
    #[zbus(property)]
    fn removable(&self) -> bool {
        self.removable
    }
    #[zbus(property)]
    fn ejectable(&self) -> bool {
        self.removable
    }
    #[zbus(property)]
    fn can_power_off(&self) -> bool {
        self.can_power_off
    }
    fn eject(&self, options: HashMap<String, OwnedValue>) {
        self.log.push(&self.path, "Eject", &options);
    }
    fn power_off(&self, options: HashMap<String, OwnedValue>) {
        self.log.push(&self.path, "PowerOff", &options);
    }
}

/// The fake: a removable stick with an unmounted partition sdb1, and a disk whose sdc1 is
/// mounted and busy.
fn start_fake(address: &str) -> (Connection, Log) {
    let log = Log::default();
    let conn = zbus::blocking::connection::Builder::address(address)
        .unwrap()
        .name("org.freedesktop.UDisks2")
        .unwrap()
        .serve_at(ROOT, zbus::fdo::ObjectManager)
        .unwrap()
        .serve_at(
            STICK,
            FakeDrive {
                path: STICK.into(),
                removable: true,
                can_power_off: true,
                log: log.clone(),
            },
        )
        .unwrap()
        .serve_at(
            DISK,
            FakeDrive {
                path: DISK.into(),
                removable: false,
                can_power_off: false,
                log: log.clone(),
            },
        )
        .unwrap()
        .serve_at(
            SDB1,
            FakeBlock {
                device: "/dev/sdb1".into(),
                label: "STICK".into(),
                drive: STICK.into(),
            },
        )
        .unwrap()
        .serve_at(
            SDB1,
            FakeFs {
                path: SDB1.into(),
                mount_at: "/run/media/test/STICK".into(),
                mount_points: Vec::new(),
                busy: false,
                log: log.clone(),
            },
        )
        .unwrap()
        .serve_at(SDB1, FakePartition)
        .unwrap()
        .serve_at(
            SDC1,
            FakeBlock {
                device: "/dev/sdc1".into(),
                label: "DATA".into(),
                drive: DISK.into(),
            },
        )
        .unwrap()
        .serve_at(
            SDC1,
            FakeFs {
                path: SDC1.into(),
                mount_at: "/mnt/data".into(),
                mount_points: vec![nul("/mnt/data")],
                busy: true,
                log: log.clone(),
            },
        )
        .unwrap()
        .build()
        .unwrap();
    (conn, log)
}

macro_rules! setup {
    () => {{
        let Some(bus) = common::private_bus() else {
            return;
        };
        let (fake, log) = start_fake(&bus.address);
        let client = Udisks::at_address(&bus.address).unwrap();
        (bus, fake, log, client)
    }};
}

#[test]
fn lists_file_systems_with_their_drives() {
    let (_bus, _fake, log, client) = setup!();
    let blocks = client.list().unwrap();
    assert_eq!(blocks.len(), 2);
    let sdb1 = &blocks[0];
    assert_eq!(sdb1.object_path, SDB1);
    assert_eq!(sdb1.device, PathBuf::from("/dev/sdb1"));
    assert_eq!(sdb1.label, "STICK");
    assert_eq!(sdb1.uuid, "UUID-STICK");
    assert_eq!(sdb1.id_type, "vfat");
    assert_eq!(sdb1.size, 8_000_000_000);
    assert!(!sdb1.is_mounted());
    assert!(sdb1.is_removable_partition());
    assert!(sdb1.can_eject());
    let sdc1 = &blocks[1];
    assert_eq!(sdc1.mount_points, vec![PathBuf::from("/mnt/data")]);
    assert!(!sdc1.is_partition);
    assert!(!sdc1.on_removable_drive());
    assert!(!sdc1.can_eject());
    assert_eq!(client.drives().unwrap().len(), 2);
    // Reading changes nothing.
    assert!(log.methods().is_empty());
}

#[test]
fn mounts_and_lets_polkit_prompt() {
    let (_bus, _fake, log, client) = setup!();
    let at = client.mount(SDB1).unwrap();
    assert_eq!(at, PathBuf::from("/run/media/test/STICK"));
    let calls = log.0.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![Call {
            path: SDB1.into(),
            method: "Mount".into(),
            no_user_interaction: Some(false),
        }]
    );
    // Mounted already: the current mount point comes back, not an error.
    assert_eq!(client.mount(SDB1).unwrap(), at);
    assert!(client.list().unwrap()[0].is_mounted());
}

#[test]
fn busy_unmount_says_in_use() {
    let (_bus, _fake, _log, client) = setup!();
    let err = client.unmount(SDC1).unwrap_err();
    assert!(err.is_busy(), "{err:?}");
    assert!(err.message().contains("in use"));
    assert!(err.message().contains("target is busy"));
}

#[test]
fn eject_unmounts_then_ejects_and_powers_off() {
    let (_bus, _fake, log, client) = setup!();
    client.mount(SDB1).unwrap();
    client.eject(STICK).unwrap();
    assert_eq!(
        log.methods(),
        vec![
            (SDB1.to_string(), "Mount".to_string()),
            (SDB1.to_string(), "Unmount".to_string()),
            (STICK.to_string(), "Eject".to_string()),
            (STICK.to_string(), "PowerOff".to_string()),
        ]
    );
    assert!(
        log.0
            .lock()
            .unwrap()
            .iter()
            .all(|c| c.no_user_interaction == Some(false))
    );
}

#[test]
fn eject_stops_when_a_volume_is_busy() {
    let (_bus, _fake, log, client) = setup!();
    let err = client.eject(DISK).unwrap_err();
    assert!(err.is_busy());
    assert_eq!(
        log.methods(),
        vec![(SDC1.to_string(), "Unmount".to_string())]
    );
}

#[test]
fn bad_and_missing_objects() {
    let (_bus, _fake, log, client) = setup!();
    assert!(matches!(
        client.mount("/dev/sdb1"),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        client.eject("/org/freedesktop/UDisks2/drives/Gone"),
        Err(Error::NotFound { .. })
    ));
    assert!(matches!(
        client.unmount("/org/freedesktop/UDisks2/block_devices/gone"),
        Err(Error::NotFound { .. })
    ));
    assert!(log.methods().is_empty());
}

#[test]
fn no_udisks_is_unavailable() {
    let Some(bus) = common::private_bus() else {
        return;
    };
    let client = Udisks::at_address(&bus.address).unwrap();
    assert!(matches!(client.list(), Err(Error::Unavailable { .. })));
}

#[test]
fn watch_reports_changes() {
    let (_bus, fake, _log, client) = setup!();
    let (tx, rx) = mpsc::channel();
    let watcher = client
        .watch(move || {
            let _ = tx.send(());
        })
        .unwrap();
    // A property change (mounting).
    client.mount(SDB1).unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("no callback for PropertiesChanged");
    while rx.recv_timeout(Duration::from_millis(200)).is_ok() {}
    // A new object (a stick plugged in).
    fake.object_server()
        .at(
            "/org/freedesktop/UDisks2/block_devices/sdd1",
            FakeBlock {
                device: "/dev/sdd1".into(),
                label: "NEW".into(),
                drive: STICK.into(),
            },
        )
        .unwrap();
    rx.recv_timeout(Duration::from_secs(5))
        .expect("no callback for InterfacesAdded");
    let t = std::time::Instant::now();
    drop(watcher);
    assert!(t.elapsed() < Duration::from_secs(1));
}
