//! Devices (TRD 5.13): the volumes of the mount table joined with UDisks2's drives, kept
//! current without polling (DEV-2), and mounting, ejecting and powering off through
//! UDisks2 (DEV-3, DEV-4). Every D-Bus call runs on a thread of its own: a mount or an
//! eject can wait on a password prompt (ROB-1).

use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::Duration;

use everyfile_system::udisks::{DeviceEntry, Udisks, merge_devices};
use gpui_kit::*;

pub struct DeviceHub {
    /// Volumes in display order, then unmounted removable file systems.
    pub entries: Vec<DeviceEntry>,
    /// The UDisks2 client, once connected; `None` without UDisks (then only the mount
    /// table is shown, and mount and eject are not offered).
    udisks: Option<Udisks>,
    _events: Task<()>,
}

pub struct GlobalDevices(pub Entity<DeviceHub>);
impl Global for GlobalDevices {}

/// Changes closer together than this are read once.
const SETTLE: Duration = Duration::from_millis(120);

impl DeviceHub {
    pub fn start(cx: &mut App) -> Entity<DeviceHub> {
        let (tx, rx) = smol::channel::unbounded::<(Vec<DeviceEntry>, Option<Udisks>)>();
        let quiet = {
            #[cfg(feature = "screenshot")]
            {
                crate::shot::active()
            }
            #[cfg(not(feature = "screenshot"))]
            {
                false
            }
        };
        // Pictures never show the machine's own drives (APP-8).
        if !quiet {
            std::thread::Builder::new()
                .name("everyfile-devices".into())
                .spawn(move || watch(tx))
                .ok();
        }
        let hub = cx.new(|cx| DeviceHub {
            entries: Vec::new(),
            udisks: None,
            _events: cx.spawn(async move |this, cx| {
                while let Ok((entries, udisks)) = rx.recv().await {
                    let alive = this.update(cx, |h: &mut DeviceHub, cx| {
                        h.entries = entries;
                        h.udisks = udisks;
                        cx.notify();
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            }),
        });
        cx.set_global(GlobalDevices(hub.clone()));
        hub
    }

    pub fn global(cx: &App) -> Entity<DeviceHub> {
        cx.global::<GlobalDevices>().0.clone()
    }

    /// The entry mounted at `path`, if any.
    pub fn at(&self, path: &Path) -> Option<&DeviceEntry> {
        self.entries
            .iter()
            .find(|e| e.volume.as_ref().is_some_and(|v| v.mount_point == path))
    }

    /// Whether the volume at `path` can be ejected or unmounted from the app.
    pub fn can_eject(&self, path: &Path) -> bool {
        self.udisks.is_some()
            && self
                .at(path)
                .and_then(|e| e.block.as_ref())
                .is_some_and(|b| b.can_eject() || b.on_removable_drive())
    }

    /// Mounts a UDisks file system; the answer is its mount point.
    pub fn mount(&self, block: String) -> smol::channel::Receiver<Result<PathBuf, String>> {
        self.run(move |u| u.mount(&block).map_err(|e| e.message()))
    }

    /// Unmounts the volume at `path` and, for a removable drive, ejects and powers it off
    /// (DEV-4).
    pub fn eject(&self, path: PathBuf) -> smol::channel::Receiver<Result<(), String>> {
        self.run(move |u| {
            let block = u
                .block_for_mount_point(&path)
                .map_err(|e| e.message())?
                .ok_or_else(|| "This volume is not managed by UDisks.".to_string())?;
            match block
                .drive
                .as_ref()
                .filter(|d| d.can_eject() || d.is_removable())
            {
                Some(d) => u.eject(&d.object_path).map_err(|e| e.message()),
                None => u.unmount(&block.object_path).map_err(|e| e.message()),
            }
        })
    }

    fn run<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Udisks) -> Result<T, String> + Send + 'static,
    ) -> smol::channel::Receiver<Result<T, String>> {
        let (tx, rx) = smol::channel::bounded(1);
        match self.udisks.clone() {
            None => {
                let _ = tx.try_send(Err("UDisks is not available on this system.".into()));
            }
            Some(u) => {
                std::thread::Builder::new()
                    .name("everyfile-udisks".into())
                    .spawn(move || {
                        let _ = tx.send_blocking(f(&u));
                    })
                    .ok();
            }
        }
        rx
    }
}

/// The devices thread: connects to UDisks, watches the mount table and UDisks' signals,
/// and sends the joined list each time either changes.
fn watch(tx: smol::channel::Sender<(Vec<DeviceEntry>, Option<Udisks>)>) {
    let (ev_tx, ev_rx) = mpsc::channel::<()>();
    let udisks = match Udisks::system() {
        Ok(u) => Some(u),
        Err(e) => {
            log::info!("UDisks2 not available: {}", e.message());
            None
        }
    };
    let _mounts = {
        let t = ev_tx.clone();
        everyfile_system::mountwatch::MountWatcher::start(move || {
            let _ = t.send(());
        })
        .inspect_err(|e| log::warn!("cannot watch the mount table: {e}"))
        .ok()
    };
    let _signals = udisks.as_ref().and_then(|u| {
        let t = ev_tx.clone();
        u.watch(move || {
            let _ = t.send(());
        })
        .inspect_err(|e| log::warn!("cannot watch UDisks2: {}", e.message()))
        .ok()
    });
    drop(ev_tx);
    loop {
        let volumes = everyfile_fs::devices::volumes().unwrap_or_default();
        let blocks = udisks
            .as_ref()
            .and_then(|u| {
                u.list()
                    .inspect_err(|e| log::debug!("UDisks list: {e}"))
                    .ok()
            })
            .unwrap_or_default();
        if tx
            .send_blocking((merge_devices(&volumes, &blocks), udisks.clone()))
            .is_err()
        {
            return;
        }
        if ev_rx.recv().is_err() {
            return;
        }
        std::thread::sleep(SETTLE);
        while ev_rx.try_recv().is_ok() {}
    }
}
