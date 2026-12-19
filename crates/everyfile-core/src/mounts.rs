//! Which mounted filesystems a scan should not descend into.
//!
//! Skipped by default: kernel pseudo-filesystems, network filesystems (slow, and not
//! "this computer's files"), read-only images such as snap's squashfs and container
//! overlays, and any mount that repeats a tree already mounted elsewhere (bind mounts),
//! which would otherwise be indexed twice.

use std::collections::{HashMap, HashSet};
use std::io;

/// Filesystem types never descended into.
pub const SKIPPED_FS_TYPES: &[&str] = &[
    // kernel pseudo-filesystems
    "proc",
    "sysfs",
    "devtmpfs",
    "devpts",
    "cgroup",
    "cgroup2",
    "securityfs",
    "debugfs",
    "tracefs",
    "pstore",
    "bpf",
    "configfs",
    "fusectl",
    "mqueue",
    "hugetlbfs",
    "autofs",
    "binfmt_misc",
    "efivarfs",
    "nsfs",
    "rpc_pipefs",
    "selinuxfs",
    "ramfs",
    // images and container layers
    "squashfs",
    "overlay",
    "fuse.snapfuse",
    "fuse.lxcfs",
    // network filesystems
    "nfs",
    "nfs4",
    "cifs",
    "smb3",
    "smbfs",
    "9p",
    "afs",
    "ceph",
    "glusterfs",
    "fuse.sshfs",
    "fuse.rclone",
    "fuse.gvfsd-fuse",
    "fuse.kio-fuse",
    // the desktop document portal re-exposes files that live elsewhere
    "fuse.portal",
];

#[derive(Clone, Debug)]
pub struct Mount {
    /// `major:minor` of the device.
    pub device: String,
    /// The directory of the filesystem that is mounted (`/` unless a bind mount or subvolume).
    pub root: Vec<u8>,
    pub mount_point: Vec<u8>,
    pub fs_type: String,
}

/// Reads `/proc/self/mountinfo`.
pub fn read_mounts() -> io::Result<Vec<Mount>> {
    let text = std::fs::read("/proc/self/mountinfo")?;
    Ok(parse_mountinfo(&text))
}

pub fn parse_mountinfo(text: &[u8]) -> Vec<Mount> {
    let mut mounts = Vec::new();
    for line in text.split(|&b| b == b'\n') {
        // id parent major:minor root mount-point options [optional...] - type source super
        let fields: Vec<&[u8]> = line.split(|&b| b == b' ').collect();
        let Some(dash) = fields.iter().position(|f| *f == b"-") else {
            continue;
        };
        if fields.len() < 5 || dash + 1 >= fields.len() {
            continue;
        }
        mounts.push(Mount {
            device: String::from_utf8_lossy(fields[2]).into_owned(),
            root: unescape(fields[3]),
            mount_point: unescape(fields[4]),
            fs_type: String::from_utf8_lossy(fields[dash + 1]).into_owned(),
        });
    }
    mounts
}

/// Mount points to skip: special filesystem types, and every copy of a repeated
/// (device, root) pair except the one with the shortest mount path (so `/home` wins over
/// a bind mount of it at `/mnt/home`). `/` is never returned.
pub fn skipped_mount_points(mounts: &[Mount]) -> Vec<Vec<u8>> {
    let skip: HashSet<&str> = SKIPPED_FS_TYPES.iter().copied().collect();
    let shortest = |a: &Mount| {
        (
            a.mount_point.iter().filter(|&&b| b == b'/').count(),
            a.mount_point.len(),
        )
    };
    let mut keep: HashMap<(&str, &[u8]), &Mount> = HashMap::new();
    for m in mounts {
        let slot = keep
            .entry((m.device.as_str(), m.root.as_slice()))
            .or_insert(m);
        if shortest(m) < shortest(slot) {
            *slot = m;
        }
    }
    mounts
        .iter()
        .filter(|m| m.mount_point != b"/")
        .filter(|m| {
            skip.contains(m.fs_type.as_str())
                || !std::ptr::eq(keep[&(m.device.as_str(), m.root.as_slice())], *m)
        })
        .map(|m| m.mount_point.clone())
        .collect()
}

/// Undoes mountinfo's octal escapes (`\040` for a space, and so on).
fn unescape(field: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(field.len());
    let mut i = 0;
    while i < field.len() {
        if field[i] == b'\\'
            && i + 3 < field.len()
            && field[i + 1..i + 4]
                .iter()
                .all(|b| (b'0'..=b'7').contains(b))
        {
            let v = (field[i + 1] - b'0') as u32 * 64
                + (field[i + 2] - b'0') as u32 * 8
                + (field[i + 3] - b'0') as u32;
            out.push(v as u8);
            i += 4;
        } else {
            out.push(field[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &[u8] = b"\
22 1 253:1 / / rw,relatime shared:1 - ext4 /dev/mapper/root rw
23 22 0:21 / /proc rw shared:2 - proc proc rw
24 22 253:1 /home /mnt/home\\040copy rw - ext4 /dev/mapper/root rw
25 22 253:1 /home /home rw - ext4 /dev/mapper/root rw
26 22 0:50 / /snap/core/1 ro - squashfs /dev/loop0 ro
27 22 8:17 / /media/usb rw - vfat /dev/sdb1 rw
";

    #[test]
    fn parses_and_skips() {
        let m = parse_mountinfo(SAMPLE);
        assert_eq!(m.len(), 6);
        assert_eq!(m[2].mount_point, b"/mnt/home copy");
        let skipped = skipped_mount_points(&m);
        assert_eq!(
            skipped,
            vec![
                b"/proc".to_vec(),
                b"/mnt/home copy".to_vec(),
                b"/snap/core/1".to_vec()
            ]
        );
    }
}
