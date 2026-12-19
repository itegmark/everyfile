//! The system calls under the file operations. Everything works relative to open
//! directory handles and never follows a symbolic link it was not asked to (TRD OPS-9,
//! SAFE-2). A copied file appears under its final name only when complete (OPS-6, OPS-7).

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rustix::fs::{
    AtFlags, CWD, Dir, FileType, Mode, OFlags, RenameFlags, SeekFrom, Stat, StatxAttributes,
    StatxFlags, Timespec, Timestamps, XattrFlags,
};

/// Bytes moved per system call; also how often cancel and pause are checked (TRD 7.5).
const CHUNK: u64 = 8 << 20;

pub fn cstr(name: &[u8]) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

/// The folder and the name of a path.
pub fn split(path: &Path) -> io::Result<(&Path, &[u8])> {
    match (path.parent(), path.file_name()) {
        (Some(p), Some(n)) => Ok((
            if p.as_os_str().is_empty() {
                Path::new(".")
            } else {
                p
            },
            n.as_bytes(),
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a file or folder path",
        )),
    }
}

/// Opens a folder the user named (a final link is followed: it is the place they chose).
pub fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Opens a folder inside `dir` without following a link.
pub fn open_dir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    Ok(rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

pub fn lstat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    Ok(rustix::fs::statat(
        dir,
        name,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
    )?)
}

pub fn lstat(path: &Path) -> io::Result<Stat> {
    Ok(rustix::fs::statat(
        CWD,
        path,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
    )?)
}

pub fn file_type(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

pub fn is_dir(st: &Stat) -> bool {
    file_type(st) == FileType::Directory
}

/// What an item looked like when an operation finished, so undo can tell whether it is
/// still the same item (TRD OPS-14).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub dev: u64,
    pub ino: u64,
    pub size: u64,
    pub mtime: i64,
    pub mtime_ns: i64,
}

impl Stamp {
    pub fn of(st: &Stat) -> Stamp {
        Stamp {
            dev: st.st_dev,
            ino: st.st_ino,
            size: st.st_size as u64,
            mtime: st.st_mtime,
            mtime_ns: st.st_mtime_nsec as i64,
        }
    }

    pub fn read(path: &Path) -> io::Result<Stamp> {
        lstat(path).map(|st| Stamp::of(&st))
    }
}

/// A source as it was when copied. A cross-drive move deletes the source only if it is
/// still exactly this; an edit saved meanwhile (in place or by replacing) changes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ident {
    stamp: Stamp,
    ctime: i64,
    ctime_ns: i64,
}

impl Ident {
    pub fn of(st: &Stat) -> Ident {
        Ident {
            stamp: Stamp::of(st),
            ctime: st.st_ctime,
            ctime_ns: st.st_ctime_nsec as i64,
        }
    }
}

/// The mount a handle is on; None where the kernel cannot say.
pub fn mount_of(fd: BorrowedFd<'_>) -> Option<u64> {
    let s = rustix::fs::statx(fd, c"", AtFlags::EMPTY_PATH, StatxFlags::MNT_ID).ok()?;
    (s.stx_mask & StatxFlags::MNT_ID.bits() != 0).then_some(s.stx_mnt_id)
}

/// True when `name` in `dir` is where a drive is mounted, including a folder bind-mounted
/// from the same drive, which has the same device number (TRD OPS-9).
pub fn is_mount_point(dir: BorrowedFd<'_>, name: &CStr) -> bool {
    let Ok(s) = rustix::fs::statx(dir, name, AtFlags::SYMLINK_NOFOLLOW, StatxFlags::MNT_ID) else {
        return false;
    };
    if s.stx_attributes_mask.contains(StatxAttributes::MOUNT_ROOT) {
        return s.stx_attributes.contains(StatxAttributes::MOUNT_ROOT);
    }
    s.stx_mask & StatxFlags::MNT_ID.bits() != 0 && mount_of(dir).is_some_and(|m| m != s.stx_mnt_id)
}

/// True when the handle `inner`, opened from `outer`, is on another mount.
fn crossed(outer: BorrowedFd<'_>, inner: BorrowedFd<'_>) -> bool {
    matches!((mount_of(outer), mount_of(inner)), (Some(a), Some(b)) if a != b)
}

/// True when anything under `path` (itself included) changed after `since`, or cannot be
/// checked. Undo uses it before deleting a copied folder (TRD OPS-13): a file saved inside
/// the copy later does not change the folder's own stamp. Never follows links or enters
/// another mount.
pub fn changed_after(path: &Path, since: (i64, i64)) -> bool {
    fn newer(st: &Stat, since: (i64, i64)) -> bool {
        (st.st_ctime, st.st_ctime_nsec as i64) > since
            || (st.st_mtime, st.st_mtime_nsec as i64) > since
    }
    fn walk(dir: BorrowedFd<'_>, since: (i64, i64)) -> io::Result<bool> {
        for n in read_names(dir)? {
            let st = match lstat_at(dir, &n) {
                Ok(st) => st,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if newer(&st, since) {
                return Ok(true);
            }
            if is_dir(&st) {
                let fd = open_dir_at(dir, &n)?;
                if crossed(dir, fd.as_fd()) || walk(fd.as_fd(), since)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    let r = (|| -> io::Result<bool> {
        let st = lstat(path)?;
        if newer(&st, since) {
            return Ok(true);
        }
        if !is_dir(&st) {
            return Ok(false);
        }
        let (parent, name) = split(path)?;
        let pfd = open_dir(parent)?;
        let fd = open_dir_at(pfd.as_fd(), &cstr(name)?)?;
        Ok(crossed(pfd.as_fd(), fd.as_fd()) || walk(fd.as_fd(), since)?)
    })();
    r.unwrap_or(true)
}

/// The names in a folder, without `.` and `..`.
pub fn read_names(dir: BorrowedFd<'_>) -> io::Result<Vec<CString>> {
    let mut d = Dir::read_from(dir)?;
    let mut out = Vec::new();
    while let Some(ent) = d.read() {
        let ent = ent?;
        let n = ent.file_name();
        if n.to_bytes() != b"." && n.to_bytes() != b".." {
            out.push(n.to_owned());
        }
    }
    Ok(out)
}

pub fn is_errno(e: &io::Error, errno: rustix::io::Errno) -> bool {
    e.raw_os_error() == Some(errno.raw_os_error())
}

pub fn cancelled() -> io::Error {
    io::Error::new(io::ErrorKind::Interrupted, "cancelled")
}

pub fn is_cancelled(e: &io::Error) -> bool {
    e.kind() == io::ErrorKind::Interrupted && e.to_string() == "cancelled"
}

/// Copies the bytes of `src` into `dst`: a reflink where the file system offers one, else
/// `copy_file_range`, else read and write (TRD OPS-10). Holes found with `SEEK_DATA` stay
/// holes. `tick` gets each step's byte count and may stop the copy by returning an error.
pub fn copy_data(
    src: &File,
    dst: &File,
    len: u64,
    tick: &mut dyn FnMut(u64) -> io::Result<()>,
) -> io::Result<()> {
    if len == 0 {
        return Ok(());
    }
    if rustix::fs::ioctl_ficlone(dst, src).is_ok() {
        return tick(len);
    }
    let mut use_cfr = true;
    let mut buf: Vec<u8> = Vec::new();
    let mut off = 0u64;
    while off < len {
        let data = match rustix::fs::seek(src, SeekFrom::Data(off)) {
            Ok(d) => d,
            Err(rustix::io::Errno::NXIO) => len, // the rest is a hole
            Err(_) => off,                       // no hole support: all data
        };
        if data >= len {
            tick(len - off)?;
            break;
        }
        if data > off {
            tick(data - off)?;
        }
        let hole = match rustix::fs::seek(src, SeekFrom::Hole(data)) {
            Ok(h) => h.min(len),
            Err(_) => len,
        };
        let mut pos = data;
        while pos < hole {
            let want = (hole - pos).min(CHUNK) as usize;
            let n = if use_cfr {
                let (mut i, mut o) = (pos, pos);
                match rustix::fs::copy_file_range(src, Some(&mut i), dst, Some(&mut o), want) {
                    Ok(n) => n,
                    Err(
                        rustix::io::Errno::XDEV
                        | rustix::io::Errno::NOSYS
                        | rustix::io::Errno::INVAL
                        | rustix::io::Errno::OPNOTSUPP
                        | rustix::io::Errno::PERM,
                    ) => {
                        use_cfr = false;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                }
            } else {
                buf.resize(want, 0);
                let n = src.read_at(&mut buf, pos)?;
                dst.write_all_at(&buf[..n], pos)?;
                n
            };
            if n == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the file became shorter while it was copied",
                ));
            }
            pos += n as u64;
            tick(n as u64)?;
        }
        off = hole;
    }
    rustix::fs::ftruncate(dst, len)?;
    Ok(())
}

/// Permission bits without setuid and setgid (TRD OPS-8).
pub fn safe_mode(st: &Stat) -> Mode {
    Mode::from_raw_mode((st.st_mode & 0o1777) as _)
}

pub fn times_of(st: &Stat) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: st.st_atime as _,
            tv_nsec: st.st_atime_nsec as _,
        },
        last_modification: Timespec {
            tv_sec: st.st_mtime as _,
            tv_nsec: st.st_mtime_nsec as _,
        },
    }
}

/// Copies extended attributes (and so ACLs). Failures are not errors (TRD OPS-8); returns
/// whether every attribute was copied.
pub fn copy_xattrs(src: BorrowedFd<'_>, dst: BorrowedFd<'_>) -> bool {
    let mut names = vec![0u8; 4096];
    let n = match rustix::fs::flistxattr(src, &mut names[..]) {
        Ok(n) => n,
        Err(rustix::io::Errno::RANGE) => {
            names = vec![0u8; 65536];
            match rustix::fs::flistxattr(src, &mut names[..]) {
                Ok(n) => n,
                Err(_) => return false,
            }
        }
        Err(rustix::io::Errno::NOTSUP) => return true,
        Err(_) => return false,
    };
    let mut ok = true;
    let mut value = vec![0u8; 65536];
    for name in names[..n].split(|&b| b == 0).filter(|n| !n.is_empty()) {
        let Ok(cname) = CString::new(name) else {
            continue;
        };
        match rustix::fs::fgetxattr(src, cname.as_c_str(), &mut value[..]) {
            Ok(len) => {
                if rustix::fs::fsetxattr(dst, cname.as_c_str(), &value[..len], XattrFlags::empty())
                    .is_err()
                {
                    ok = false;
                }
            }
            Err(_) => ok = false,
        }
    }
    ok
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A hidden name for a temporary file in the destination folder.
pub fn temp_name() -> CString {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    CString::new(format!(".everyfile-{}-{n}.part", std::process::id())).unwrap()
}

/// A temporary file being written: unnamed (`O_TMPFILE`) or under a hidden name that is
/// removed again if the copy does not complete.
pub struct TempFile<'a> {
    pub file: File,
    dir: BorrowedFd<'a>,
    name: Option<CString>,
}

impl<'a> TempFile<'a> {
    /// Created with mode 0600 (TRD OPS-6).
    pub fn create(dir: BorrowedFd<'a>) -> io::Result<TempFile<'a>> {
        let mode = Mode::from_raw_mode(0o600);
        match rustix::fs::openat(
            dir,
            c".",
            OFlags::WRONLY | OFlags::TMPFILE | OFlags::CLOEXEC,
            mode,
        ) {
            Ok(fd) => {
                return Ok(TempFile {
                    file: File::from(fd),
                    dir,
                    name: None,
                });
            }
            Err(
                rustix::io::Errno::OPNOTSUPP
                | rustix::io::Errno::ISDIR
                | rustix::io::Errno::INVAL
                | rustix::io::Errno::NOENT,
            ) => {}
            Err(e) => return Err(e.into()),
        }
        loop {
            let name = temp_name();
            match rustix::fs::openat(
                dir,
                name.as_c_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                mode,
            ) {
                Ok(fd) => {
                    return Ok(TempFile {
                        file: File::from(fd),
                        dir,
                        name: Some(name),
                    });
                }
                Err(rustix::io::Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Gives the complete file its name. Without `replace` an existing item is never
    /// overwritten (the error is `AlreadyExists`); with it, the old file is replaced in one
    /// rename (TRD OPS-7).
    pub fn place(mut self, name: &CStr, replace: bool) -> io::Result<()> {
        match self.name.take() {
            None => {
                let proc =
                    CString::new(format!("/proc/self/fd/{}", self.file.as_raw_fd())).unwrap();
                if !replace {
                    return Ok(rustix::fs::linkat(
                        CWD,
                        proc.as_c_str(),
                        self.dir,
                        name,
                        AtFlags::SYMLINK_FOLLOW,
                    )?);
                }
                let tmp = loop {
                    let t = temp_name();
                    match rustix::fs::linkat(
                        CWD,
                        proc.as_c_str(),
                        self.dir,
                        t.as_c_str(),
                        AtFlags::SYMLINK_FOLLOW,
                    ) {
                        Ok(()) => break t,
                        Err(rustix::io::Errno::EXIST) => continue,
                        Err(e) => return Err(e.into()),
                    }
                };
                rustix::fs::renameat(self.dir, tmp.as_c_str(), self.dir, name).inspect_err(
                    |_| {
                        let _ = rustix::fs::unlinkat(self.dir, tmp.as_c_str(), AtFlags::empty());
                    },
                )?;
                Ok(())
            }
            Some(tmp) => {
                let r = if replace {
                    rustix::fs::renameat(self.dir, tmp.as_c_str(), self.dir, name)
                        .map_err(io::Error::from)
                } else {
                    rename_noreplace(self.dir, &tmp, self.dir, name)
                };
                if r.is_err() {
                    let _ = rustix::fs::unlinkat(self.dir, tmp.as_c_str(), AtFlags::empty());
                }
                r
            }
        }
    }
}

impl Drop for TempFile<'_> {
    fn drop(&mut self) {
        if let Some(n) = self.name.take() {
            let _ = rustix::fs::unlinkat(self.dir, n.as_c_str(), AtFlags::empty());
        }
    }
}

/// Renames without replacing. Where `RENAME_NOREPLACE` is not supported, falls back to a
/// hard link and unlink, and last to a check before the rename (FAT has neither).
pub fn rename_noreplace(
    from_dir: BorrowedFd<'_>,
    from: &CStr,
    to_dir: BorrowedFd<'_>,
    to: &CStr,
) -> io::Result<()> {
    match rustix::fs::renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        // Unsupported flag. (`EINVAL` also means "a folder into itself"; the plain rename
        // below refuses that the same way.)
        Err(rustix::io::Errno::INVAL) => match lstat_at(to_dir, to) {
            Ok(_) => Err(rustix::io::Errno::EXIST.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok(rustix::fs::renameat(from_dir, from, to_dir, to)?)
            }
            Err(e) => Err(e),
        },
        Err(e) => Err(e.into()),
    }
}

/// Removes an item and, for a folder, everything in it (TRD OPS-9): never follows a link,
/// never enters another mount (the item must be on `dev`), and works through open folder
/// handles so a path swapped meanwhile cannot redirect it. `tick` is called per item
/// removed and may stop the removal.
pub fn remove_tree(
    parent: BorrowedFd<'_>,
    name: &CStr,
    dev: u64,
    tick: &mut dyn FnMut() -> io::Result<()>,
) -> io::Result<()> {
    let st = lstat_at(parent, name)?;
    if is_dir(&st) {
        let mount = || io::Error::other("a drive is mounted there; it was not deleted");
        if st.st_dev as u64 != dev || is_mount_point(parent, name) {
            return Err(mount());
        }
        let fd = open_dir_at(parent, name)?;
        let st2 = rustix::fs::fstat(&fd)?;
        if st2.st_dev != st.st_dev || st2.st_ino != st.st_ino {
            return Err(io::Error::other(
                "the folder changed while it was being deleted",
            ));
        }
        // Bind mounts share the device number: the mount itself is compared.
        if crossed(parent, fd.as_fd()) {
            return Err(mount());
        }
        // Read in rounds: a huge folder is not held in memory twice, and entries that
        // appear meanwhile are picked up.
        loop {
            let names = read_names(fd.as_fd())?;
            if names.is_empty() {
                break;
            }
            for n in &names {
                match remove_tree(fd.as_fd(), n, dev, tick) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
            }
        }
        drop(fd);
        rustix::fs::unlinkat(parent, name, AtFlags::REMOVEDIR)?;
    } else {
        rustix::fs::unlinkat(parent, name, AtFlags::empty())?;
    }
    tick()
}

/// Removes `path` with [`remove_tree`], checking it is on its parent's drive.
pub fn remove_path(path: &Path, tick: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
    let (parent, name) = split(path)?;
    let pfd = open_dir(parent)?;
    let dev = rustix::fs::fstat(&pfd)?.st_dev as u64;
    remove_tree(pfd.as_fd(), &cstr(name)?, dev, tick)
}

/// Size on disk of everything under a folder, without following links or leaving its
/// drive (for the trash's `directorysizes`, TRD TRS-1).
pub fn disk_usage(dir: BorrowedFd<'_>, dev: u64) -> u64 {
    let Ok(names) = read_names(dir) else { return 0 };
    let mut total = 0;
    for n in names {
        let Ok(st) = lstat_at(dir, &n) else { continue };
        total += st.st_blocks as u64 * 512;
        if is_dir(&st)
            && st.st_dev == dev
            && let Ok(fd) = open_dir_at(dir, &n)
            && !crossed(dir, fd.as_fd())
        {
            total += disk_usage(fd.as_fd(), dev);
        }
    }
    total
}

pub fn path_of(dir: &Path, name: &[u8]) -> PathBuf {
    dir.join(std::ffi::OsStr::from_bytes(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Seek, Write};

    #[test]
    fn copies_sparse_and_places_atomically() {
        let t = tempfile::tempdir().unwrap();
        let src_path = t.path().join("sparse");
        let mut f = File::create(&src_path).unwrap();
        f.write_all(b"head").unwrap();
        f.seek(io::SeekFrom::Start(64 << 20)).unwrap();
        f.write_all(b"tail").unwrap();
        drop(f);
        let src = File::open(&src_path).unwrap();
        let dir = open_dir(t.path()).unwrap();
        let tmp = TempFile::create(dir.as_fd()).unwrap();
        let mut ticked = 0;
        copy_data(&src, &tmp.file, (64 << 20) + 4, &mut |n| {
            ticked += n;
            Ok(())
        })
        .unwrap();
        assert_eq!(ticked, (64 << 20) + 4);
        tmp.place(c"copy", false).unwrap();
        let a = std::fs::read(&src_path).unwrap();
        let b = std::fs::read(t.path().join("copy")).unwrap();
        assert_eq!(a, b);
        // Still sparse: far fewer blocks than bytes.
        let st = lstat(&t.path().join("copy")).unwrap();
        assert!(
            (st.st_blocks as u64 * 512) < (8 << 20),
            "copy is not sparse"
        );
        // No temporary file left over.
        let names: Vec<_> = std::fs::read_dir(t.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names.len(), 2);
        // Placing without replace refuses an existing name.
        let tmp = TempFile::create(dir.as_fd()).unwrap();
        let e = tmp.place(c"copy", false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 2);
    }

    #[test]
    fn remove_tree_keeps_link_targets() {
        let t = tempfile::tempdir().unwrap();
        let keep = t.path().join("keep");
        std::fs::create_dir(&keep).unwrap();
        std::fs::write(keep.join("precious"), b"x").unwrap();
        let gone = t.path().join("gone");
        std::fs::create_dir_all(gone.join("a/b")).unwrap();
        std::fs::write(gone.join("a/b/f"), b"y").unwrap();
        std::os::unix::fs::symlink(&keep, gone.join("a/link")).unwrap();
        let mut n = 0;
        remove_path(&gone, &mut || {
            n += 1;
            Ok(())
        })
        .unwrap();
        assert!(!gone.exists());
        assert!(keep.join("precious").exists());
        assert_eq!(n, 5);
    }
}
