//! Reading one folder for the file list and the folder tree (TRD 7.4).
//!
//! [`read_names`] returns names and entry types from `getdents64` alone, with no `stat`, so
//! a folder of any size shows its rows at once. [`fill_metadata`] then adds sizes, dates
//! and permissions with one `statx` per entry relative to the open folder. Neither follows
//! a symbolic link out of the folder, and metadata calls never trigger or wait for an
//! automount (`AT_NO_AUTOMOUNT`, `AT_STATX_DONT_SYNC`; TRD ROB-6). The folder's descriptor
//! is closed before returning, so a listing never keeps a volume busy (TRD DEV-8).

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsFd, OwnedFd};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, StatxFlags, openat, statx};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    File,
    Dir,
    /// A symbolic link; `target` is what it points at (`None` when broken or unknown).
    Link {
        target: Option<Target>,
    },
    /// FIFOs, sockets and device nodes.
    Special,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    File,
    Dir,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Meta {
    /// Apparent size in bytes (`st_size`).
    pub size: u64,
    /// Modification time, seconds since the epoch.
    pub modified: Option<i64>,
    /// Birth time, where the file system records it.
    pub created: Option<i64>,
    /// Permission and type bits (`st_mode`).
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
}

#[derive(Clone, Debug)]
pub struct Entry {
    /// The raw file name, which may not be UTF-8.
    pub name: Box<[u8]>,
    pub kind: Kind,
    /// `None` until [`fill_metadata`] has run, or when `statx` failed (TRD LST-13: the
    /// name still shows).
    pub meta: Option<Meta>,
}

impl Entry {
    /// A folder, or a link to one: something the list opens by navigating into it.
    pub fn is_dir_like(&self) -> bool {
        matches!(
            self.kind,
            Kind::Dir
                | Kind::Link {
                    target: Some(Target::Dir)
                }
        )
    }

    pub fn is_hidden(&self) -> bool {
        self.name.first() == Some(&b'.')
    }

    pub fn is_link(&self) -> bool {
        matches!(self.kind, Kind::Link { .. })
    }

    pub fn is_broken_link(&self) -> bool {
        matches!(self.kind, Kind::Link { target: None })
    }

    /// Executable by someone: a regular file with any `x` bit.
    pub fn is_executable(&self) -> bool {
        self.kind == Kind::File && self.meta.as_ref().is_some_and(|m| m.mode & 0o111 != 0)
    }
}

/// The listing was abandoned through its cancel flag.
#[derive(Debug)]
pub struct Cancelled;

fn open_dir(dir: &Path) -> io::Result<OwnedFd> {
    Ok(openat(
        rustix::fs::CWD,
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NONBLOCK,
        Mode::empty(),
    )?)
}

/// Names and entry types of everything in `dir` except `.` and `..`, in directory order.
/// Links are reported with an unknown target; [`fill_metadata`] resolves them.
pub fn read_names(dir: &Path, cancel: &AtomicBool) -> io::Result<Result<Vec<Entry>, Cancelled>> {
    let fd = open_dir(dir)?;
    let mut d = Dir::new(fd)?;
    let mut out = Vec::new();
    while let Some(ent) = d.read() {
        let ent = ent?;
        let name = ent.file_name().to_bytes();
        if name == b"." || name == b".." {
            continue;
        }
        if out.len() % 4096 == 0 && cancel.load(Ordering::Relaxed) {
            return Ok(Err(Cancelled));
        }
        let kind = match ent.file_type() {
            FileType::Directory => Kind::Dir,
            FileType::RegularFile => Kind::File,
            FileType::Symlink => Kind::Link { target: None },
            FileType::Unknown => Kind::File, // corrected by fill_metadata
            _ => Kind::Special,
        };
        out.push(Entry {
            name: name.into(),
            kind,
            meta: None,
        });
    }
    Ok(Ok(out))
}

/// Adds metadata to `entries`, which must have come from [`read_names`] on `dir`. Visible
/// rows can be filled first by passing them as a slice. Returns how many entries could not
/// be read.
pub fn fill_metadata(dir: &Path, entries: &mut [Entry], cancel: &AtomicBool) -> io::Result<usize> {
    let fd = open_dir(dir)?;
    let mut failed = 0;
    let mut name_buf = Vec::with_capacity(256);
    for (i, e) in entries.iter_mut().enumerate() {
        if i % 1024 == 0 && cancel.load(Ordering::Relaxed) {
            break;
        }
        name_buf.clear();
        name_buf.extend_from_slice(&e.name);
        name_buf.push(0);
        let Ok(cname) = CStr::from_bytes_with_nul(&name_buf) else {
            failed += 1;
            continue;
        };
        match stat_at(fd.as_fd(), cname, false) {
            Ok((meta, ft)) => {
                e.kind = match ft {
                    FileType::Directory => Kind::Dir,
                    FileType::RegularFile => Kind::File,
                    FileType::Symlink => Kind::Link {
                        target: match stat_at(fd.as_fd(), cname, true) {
                            Ok((_, FileType::Directory)) => Some(Target::Dir),
                            Ok(_) => Some(Target::File),
                            Err(_) => None,
                        },
                    },
                    _ => Kind::Special,
                };
                e.meta = Some(meta);
            }
            Err(_) => failed += 1,
        }
    }
    Ok(failed)
}

fn stat_at(
    dir: std::os::fd::BorrowedFd<'_>,
    name: &CStr,
    follow: bool,
) -> io::Result<(Meta, FileType)> {
    let mut flags = AtFlags::NO_AUTOMOUNT | AtFlags::STATX_DONT_SYNC;
    if !follow {
        flags |= AtFlags::SYMLINK_NOFOLLOW;
    }
    let st = statx(
        dir,
        name,
        flags,
        StatxFlags::TYPE
            | StatxFlags::MODE
            | StatxFlags::SIZE
            | StatxFlags::MTIME
            | StatxFlags::BTIME
            | StatxFlags::UID
            | StatxFlags::GID,
    )?;
    let mask = StatxFlags::from_bits_retain(st.stx_mask);
    let ft = FileType::from_raw_mode(st.stx_mode as _);
    Ok((
        Meta {
            size: st.stx_size,
            modified: mask
                .contains(StatxFlags::MTIME)
                .then_some(st.stx_mtime.tv_sec),
            created: mask
                .contains(StatxFlags::BTIME)
                .then_some(st.stx_btime.tv_sec),
            mode: st.stx_mode as u32,
            uid: st.stx_uid,
            gid: st.stx_gid,
        },
        ft,
    ))
}

/// Metadata of one path, without following a final link (used to check an index result
/// before acting on it, TRD ARCH-6).
pub fn stat_path(path: &Path) -> io::Result<Meta> {
    let st = statx(
        rustix::fs::CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT | AtFlags::STATX_DONT_SYNC,
        StatxFlags::BASIC_STATS | StatxFlags::BTIME,
    )?;
    let mask = StatxFlags::from_bits_retain(st.stx_mask);
    Ok(Meta {
        size: st.stx_size,
        modified: mask
            .contains(StatxFlags::MTIME)
            .then_some(st.stx_mtime.tv_sec),
        created: mask
            .contains(StatxFlags::BTIME)
            .then_some(st.stx_btime.tv_sec),
        mode: st.stx_mode as u32,
        uid: st.stx_uid,
        gid: st.stx_gid,
    })
}

/// Lists `dir` completely: names, then metadata. Convenience for tests and small folders.
pub fn list(dir: &Path) -> io::Result<Vec<Entry>> {
    let cancel = AtomicBool::new(false);
    let mut entries = read_names(dir, &cancel)?.map_err(|_| io::Error::other("cancelled"))?;
    fill_metadata(dir, &mut entries, &cancel)?;
    Ok(entries)
}

/// The `rwxr-xr-x` form of permission bits.
pub fn permissions_text(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for (bit, c) in [
        (0o400, 'r'),
        (0o200, 'w'),
        (0o100, 'x'),
        (0o040, 'r'),
        (0o020, 'w'),
        (0o010, 'x'),
        (0o004, 'r'),
        (0o002, 'w'),
        (0o001, 'x'),
    ] {
        s.push(if mode & bit != 0 { c } else { '-' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn lists_names_kinds_and_links() {
        let root = std::env::temp_dir().join(format!("ew-fs-listing-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("sub")).unwrap();
        fs::write(root.join("a.txt"), b"hello").unwrap();
        fs::write(root.join(".hidden"), b"").unwrap();
        std::os::unix::fs::symlink("sub", root.join("to-sub")).unwrap();
        std::os::unix::fs::symlink("a.txt", root.join("to-file")).unwrap();
        std::os::unix::fs::symlink("missing", root.join("broken")).unwrap();
        // A name that is not UTF-8.
        let odd = std::ffi::OsStr::from_bytes(b"odd\xff");
        fs::write(root.join(odd), b"x").unwrap();

        let mut got = list(&root).unwrap();
        got.sort_by(|a, b| a.name.cmp(&b.name));
        let by = |n: &[u8]| got.iter().find(|e| &*e.name == n).unwrap();
        assert_eq!(got.len(), 7);
        assert_eq!(by(b"a.txt").kind, Kind::File);
        assert_eq!(by(b"a.txt").meta.as_ref().unwrap().size, 5);
        assert!(by(b".hidden").is_hidden());
        assert_eq!(by(b"sub").kind, Kind::Dir);
        assert!(by(b"to-sub").is_dir_like());
        assert_eq!(
            by(b"to-file").kind,
            Kind::Link {
                target: Some(Target::File)
            }
        );
        assert!(by(b"broken").is_broken_link());
        assert!(by(b"odd\xff").meta.is_some());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn permission_text() {
        assert_eq!(permissions_text(0o100755), "rwxr-xr-x");
        assert_eq!(permissions_text(0o600), "rw-------");
    }

    use std::os::unix::ffi::OsStrExt;
}
