//! The volumes the navigation pane lists (TRD DEV-1), from `/proc/self/mountinfo`.
//!
//! Shown: the root file system, `/home` if separate, mounts under `/media`,
//! `/run/media/$USER` and `/mnt`, network file systems, and the desktop's own FUSE mounts
//! (gvfs). Hidden: pseudo file systems, snaps, container layers and bind duplicates. This is
//! a different rule from the scan's skip list, which also leaves network file systems out.

use std::io;
use std::path::{Path, PathBuf};

use everyfile_core::mounts::{Mount, parse_mountinfo};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeKind {
    Root,
    Home,
    Removable,
    Network,
    Other,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub label: String,
    pub mount_point: PathBuf,
    pub fs_type: String,
    pub kind: VolumeKind,
}

const NETWORK: &[&str] = &[
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "fuse.sshfs",
    "sshfs",
    "davfs",
    "fuse.davfs2",
    "fuse.rclone",
    "9p",
];

const PSEUDO: &[&str] = &[
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "tmpfs",
    "cgroup",
    "cgroup2",
    "securityfs",
    "pstore",
    "efivarfs",
    "bpf",
    "debugfs",
    "tracefs",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "autofs",
    "binfmt_misc",
    "ramfs",
    "squashfs",
    "overlay",
    "nsfs",
    "fuse.portal",
    "fuse.snapfuse",
    "rpc_pipefs",
];

fn bytes(p: &[u8]) -> &str {
    std::str::from_utf8(p).unwrap_or("")
}

/// Picks and names the volumes worth showing from a parsed mount table.
pub fn select(mounts: &[Mount], user: &str, uid: u32) -> Vec<Volume> {
    let run_media = format!("/run/media/{user}/");
    let gvfs = format!("/run/user/{uid}/gvfs");
    let mut out: Vec<Volume> = Vec::new();
    let mut seen_devices: Vec<(&str, &[u8])> = Vec::new();
    for m in mounts {
        let mp = bytes(&m.mount_point);
        if mp.is_empty() {
            continue;
        }
        let fs = m.fs_type.as_str();
        let network = NETWORK.contains(&fs);
        let kind = if mp == "/" {
            VolumeKind::Root
        } else if mp == "/home" {
            VolumeKind::Home
        } else if mp == gvfs || fs.starts_with("fuse.gvfs") || network {
            VolumeKind::Network
        } else if mp.starts_with("/media/") || mp.starts_with(&run_media) {
            VolumeKind::Removable
        } else if mp.starts_with("/mnt/") || mp == "/mnt" {
            VolumeKind::Other
        } else {
            continue;
        };
        if PSEUDO.contains(&fs) && kind != VolumeKind::Root {
            continue;
        }
        if mp.starts_with("/snap/") || mp.starts_with("/var/lib/") {
            continue;
        }
        // Bind duplicates: the same device and source folder mounted twice.
        let key = (m.device.as_str(), m.root.as_slice());
        if !network && kind != VolumeKind::Network && seen_devices.contains(&key) {
            continue;
        }
        seen_devices.push(key);
        let label = match kind {
            VolumeKind::Root => "File system".to_string(),
            VolumeKind::Home => "Home volume".to_string(),
            VolumeKind::Network if mp == gvfs => "Network places".to_string(),
            _ => Path::new(mp)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| mp.to_string()),
        };
        out.push(Volume {
            label,
            mount_point: PathBuf::from(mp),
            fs_type: m.fs_type.clone(),
            kind,
        });
    }
    // A later mount over the same point hides the earlier one.
    let mut dedup: Vec<Volume> = Vec::new();
    for v in out {
        if let Some(i) = dedup.iter().position(|d| d.mount_point == v.mount_point) {
            dedup[i] = v;
        } else {
            dedup.push(v);
        }
    }
    dedup
}

/// The volumes of this machine. Reads only `/proc`, which never blocks.
pub fn volumes() -> io::Result<Vec<Volume>> {
    let text = std::fs::read("/proc/self/mountinfo")?;
    let user = std::env::var("USER").unwrap_or_default();
    let uid = rustix::process::getuid().as_raw();
    Ok(select(&parse_mountinfo(&text), &user, uid))
}

/// All mount points (for trash folders and "which volume holds this path").
pub fn mount_points() -> Vec<PathBuf> {
    std::fs::read("/proc/self/mountinfo")
        .map(|t| {
            parse_mountinfo(&t)
                .into_iter()
                .map(|m| crate::path_from_bytes(&m.mount_point))
                .collect()
        })
        .unwrap_or_default()
}

/// Free and total bytes of the file system holding `path`. Can block on a dead network
/// mount, so callers run it on their own thread (TRD ROB-1).
pub fn space(path: &Path) -> io::Result<(u64, u64)> {
    let s = rustix::fs::statvfs(path)?;
    Ok((s.f_bavail * s.f_frsize, s.f_blocks * s.f_frsize))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn picks_user_volumes() {
        let text = b"\
22 1 259:2 / / rw,relatime shared:1 - ext4 /dev/nvme0n1p2 rw
23 22 0:5 / /proc rw - proc proc rw
24 22 259:3 / /home rw - ext4 /dev/nvme0n1p3 rw
25 22 259:2 /srv /srv rw - ext4 /dev/nvme0n1p2 rw
26 22 8:1 / /run/media/alice/USB\\040STICK rw - vfat /dev/sda1 rw
27 22 0:50 / /run/user/1000/gvfs rw - fuse.gvfsd-fuse gvfsd-fuse rw
28 22 0:60 / /mnt/nas rw - nfs4 nas:/export rw
29 22 7:1 / /snap/core/1 ro - squashfs /dev/loop1 ro
30 22 259:3 / /mnt/homebind rw - ext4 /dev/nvme0n1p3 rw
";
        let v = select(&parse_mountinfo(text), "alice", 1000);
        let points: Vec<_> = v
            .iter()
            .map(|v| (v.mount_point.to_string_lossy().into_owned(), v.kind))
            .collect();
        assert_eq!(
            points,
            vec![
                ("/".into(), VolumeKind::Root),
                ("/home".into(), VolumeKind::Home),
                ("/run/media/alice/USB STICK".into(), VolumeKind::Removable),
                ("/run/user/1000/gvfs".into(), VolumeKind::Network),
                ("/mnt/nas".into(), VolumeKind::Network),
            ]
        );
        assert_eq!(v[2].label, "USB STICK");
    }
}
