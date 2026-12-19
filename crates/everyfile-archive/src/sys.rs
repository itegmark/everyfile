//! System calls under extraction and compression. Everything inside the target folder is
//! reached relative to open folder handles and never through a symbolic link (TRD OPS-21,
//! SAFE-2). Items appear under their final names only when complete (OPS-6): they are
//! written under a hidden temporary name and renamed into place.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::io;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::path::Path;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use rustix::fs::{AtFlags, FileType, Mode, OFlags, RenameFlags, ResolveFlags, Stat};
use rustix::io::Errno;

pub(crate) fn cstr(name: &[u8]) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "name contains NUL"))
}

pub(crate) fn errno_is(e: &io::Error, errno: Errno) -> bool {
    e.raw_os_error() == Some(errno.raw_os_error())
}

/// Opens a folder the user named. A final link is followed: it is the place they chose.
pub(crate) fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    Ok(rustix::fs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Opens a folder inside `dir` without following a link.
pub(crate) fn open_dir_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<OwnedFd> {
    Ok(rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

/// Opens a regular file inside `dir` for reading without following a link. `O_NONBLOCK`
/// keeps a FIFO swapped in meanwhile from blocking the open; the caller checks the type.
pub(crate) fn open_file_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<File> {
    Ok(File::from(rustix::fs::openat(
        dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?))
}

pub(crate) fn lstat_at(dir: BorrowedFd<'_>, name: &CStr) -> io::Result<Stat> {
    Ok(rustix::fs::statat(
        dir,
        name,
        AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT,
    )?)
}

pub(crate) fn file_type(st: &Stat) -> FileType {
    FileType::from_raw_mode(st.st_mode as _)
}

/// The names in a folder without `.` and `..`, sorted so archives are reproducible.
pub(crate) fn read_names(dir: BorrowedFd<'_>) -> io::Result<Vec<CString>> {
    let mut d = rustix::fs::Dir::read_from(dir)?;
    let mut out = Vec::new();
    while let Some(ent) = d.read() {
        let ent = ent?;
        let n = ent.file_name();
        if n.to_bytes() != b"." && n.to_bytes() != b".." {
            out.push(n.to_owned());
        }
    }
    out.sort();
    Ok(out)
}

/// Bytes free for an unprivileged user on the file system of `dir`, when the kernel says.
pub(crate) fn free_space(dir: BorrowedFd<'_>) -> Option<u64> {
    let s = rustix::fs::fstatvfs(dir).ok()?;
    Some(s.f_bavail.saturating_mul(s.f_frsize))
}

/// The process's umask, read from `/proc/self/status` (setting and restoring it would race
/// with other threads creating files). Defaults to 022.
pub(crate) fn umask() -> u32 {
    static UMASK: OnceLock<u32> = OnceLock::new();
    *UMASK.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|s| {
                s.lines()
                    .find_map(|l| l.strip_prefix("Umask:"))
                    .and_then(|v| u32::from_str_radix(v.trim(), 8).ok())
            })
            .unwrap_or(0o022)
            & 0o777
    })
}

/// Why a folder inside the target could not be opened.
#[derive(Debug)]
pub(crate) enum Beneath {
    /// A component does not exist yet.
    Missing,
    /// The path goes through a link, through something that is not a folder, or out of
    /// the target. The text says which.
    Blocked(&'static str),
    Io(io::Error),
}

impl From<io::Error> for Beneath {
    fn from(e: io::Error) -> Self {
        Beneath::Io(e)
    }
}

/// Set once `openat2` turned out to be missing (kernels before 5.6, some sandboxes).
static NO_OPENAT2: AtomicBool = AtomicBool::new(false);

const THROUGH_LINK: &str = "the path goes through a symbolic link or an item that is not a folder";

/// Opens the folder `rel` (components joined by `/`, already free of empty, `.` and `..`
/// components) beneath `root` without following any symbolic link on the way, including
/// links created earlier by the same archive (TRD OPS-21). Uses `openat2` with
/// `RESOLVE_BENEATH | RESOLVE_NO_SYMLINKS | RESOLVE_NO_MAGICLINKS`; on kernels without it,
/// falls back to opening one component at a time with `O_NOFOLLOW`.
pub(crate) fn open_beneath(root: BorrowedFd<'_>, rel: &[u8]) -> Result<OwnedFd, Beneath> {
    if rel.is_empty() {
        return Ok(rustix::fs::openat(
            root,
            c".",
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .map_err(io::Error::from)?);
    }
    if !NO_OPENAT2.load(Ordering::Relaxed) {
        let path = cstr(rel)?;
        let mut tries = 0;
        loop {
            match rustix::fs::openat2(
                root,
                path.as_c_str(),
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
                ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_MAGICLINKS,
            ) {
                Ok(fd) => return Ok(fd),
                Err(Errno::NOENT) => return Err(Beneath::Missing),
                Err(Errno::LOOP | Errno::NOTDIR) => return Err(Beneath::Blocked(THROUGH_LINK)),
                Err(Errno::XDEV) => {
                    return Err(Beneath::Blocked("the path leaves the target folder"));
                }
                // A rename elsewhere raced with the lookup; the kernel asks to retry.
                Err(Errno::AGAIN) if tries < 8 => tries += 1,
                Err(Errno::NOSYS | Errno::PERM | Errno::TOOBIG | Errno::AGAIN) => {
                    NO_OPENAT2.store(true, Ordering::Relaxed);
                    break;
                }
                Err(e) => return Err(Beneath::Io(e.into())),
            }
        }
    }
    open_beneath_fallback(root, rel)
}

/// Opens `rel` beneath `root` one component at a time, never following a link.
pub(crate) fn open_beneath_fallback(root: BorrowedFd<'_>, rel: &[u8]) -> Result<OwnedFd, Beneath> {
    let mut cur: Option<OwnedFd> = None;
    for comp in rel.split(|&b| b == b'/') {
        let dir = cur.as_ref().map(|f| f.as_fd()).unwrap_or(root);
        let name = cstr(comp)?;
        match open_dir_at(dir, &name) {
            Ok(fd) => cur = Some(fd),
            Err(e) if errno_is(&e, Errno::NOENT) => return Err(Beneath::Missing),
            Err(e) if errno_is(&e, Errno::LOOP) || errno_is(&e, Errno::NOTDIR) => {
                return Err(Beneath::Blocked(THROUGH_LINK));
            }
            Err(e) => return Err(Beneath::Io(e)),
        }
    }
    match cur {
        Some(fd) => Ok(fd),
        None => open_beneath(root, b""),
    }
}

/// Opens `rel` beneath `root`, creating missing folders (mode 0700 until the extraction
/// sets their final mode). Each step opens a single name with `O_NOFOLLOW`, so a link in
/// the way stops it. `created` receives the relative paths of the folders made here.
pub(crate) fn make_dirs_beneath(
    root: BorrowedFd<'_>,
    rel: &[u8],
    created: &mut Vec<Vec<u8>>,
) -> Result<OwnedFd, Beneath> {
    let mut cur: Option<OwnedFd> = None;
    let mut prefix_len = 0usize;
    for comp in rel.split(|&b| b == b'/') {
        prefix_len += comp.len() + usize::from(prefix_len != 0);
        let dir = cur.as_ref().map(|f| f.as_fd()).unwrap_or(root);
        let name = cstr(comp)?;
        let fd = match open_dir_at(dir, &name) {
            Ok(fd) => fd,
            Err(e) if errno_is(&e, Errno::NOENT) => {
                match rustix::fs::mkdirat(dir, name.as_c_str(), Mode::from_raw_mode(0o700)) {
                    Ok(()) => created.push(rel[..prefix_len.min(rel.len())].to_vec()),
                    Err(Errno::EXIST) => {}
                    Err(e) => return Err(Beneath::Io(e.into())),
                }
                match open_dir_at(dir, &name) {
                    Ok(fd) => fd,
                    Err(e) if errno_is(&e, Errno::LOOP) || errno_is(&e, Errno::NOTDIR) => {
                        return Err(Beneath::Blocked(THROUGH_LINK));
                    }
                    Err(e) => return Err(Beneath::Io(e)),
                }
            }
            Err(e) if errno_is(&e, Errno::LOOP) || errno_is(&e, Errno::NOTDIR) => {
                return Err(Beneath::Blocked(THROUGH_LINK));
            }
            Err(e) => return Err(Beneath::Io(e)),
        };
        cur = Some(fd);
    }
    match cur {
        Some(fd) => Ok(fd),
        None => open_beneath(root, b""),
    }
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A hidden name for a temporary item in the destination folder.
pub(crate) fn temp_name() -> CString {
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    CString::new(format!(".everyfile-{}-{n}.part", std::process::id()))
        .unwrap_or_else(|_| CString::from(c".everyfile.part"))
}

/// An item (file, link) being made under a hidden temporary name. It is removed again
/// unless [`Temp::place`] gives it its final name (TRD OPS-6).
pub(crate) struct Temp<'a> {
    dir: BorrowedFd<'a>,
    name: Option<CString>,
}

impl<'a> Temp<'a> {
    fn create_with<T>(
        dir: BorrowedFd<'a>,
        mut make: impl FnMut(&CStr) -> rustix::io::Result<T>,
    ) -> io::Result<(Temp<'a>, T)> {
        loop {
            let name = temp_name();
            match make(name.as_c_str()) {
                Ok(t) => {
                    return Ok((
                        Temp {
                            dir,
                            name: Some(name),
                        },
                        t,
                    ));
                }
                Err(Errno::EXIST) => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// A new empty file with mode 0600 (TRD OPS-6), opened for writing.
    pub(crate) fn file(dir: BorrowedFd<'a>) -> io::Result<(Temp<'a>, File)> {
        Self::create_with(dir, |n| {
            rustix::fs::openat(
                dir,
                n,
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            )
            .map(File::from)
        })
    }

    /// A new symbolic link to `target`. The target is stored, never followed.
    pub(crate) fn symlink(dir: BorrowedFd<'a>, target: &CStr) -> io::Result<Temp<'a>> {
        Self::create_with(dir, |n| rustix::fs::symlinkat(target, dir, n)).map(|(t, ())| t)
    }

    /// A new hard link to `src_name` in `src_dir` (the link itself, never what it points to).
    pub(crate) fn hard_link(
        dir: BorrowedFd<'a>,
        src_dir: BorrowedFd<'_>,
        src_name: &CStr,
    ) -> io::Result<Temp<'a>> {
        Self::create_with(dir, |n| {
            rustix::fs::linkat(src_dir, src_name, dir, n, AtFlags::empty())
        })
        .map(|(t, ())| t)
    }

    /// Gives the complete item its final name. Without `replace` an existing item is never
    /// overwritten and the error is `AlreadyExists` (the temporary item stays, so the caller
    /// can try another name); with it, the old item is replaced in one rename (OPS-7).
    pub(crate) fn place(&mut self, name: &CStr, replace: bool) -> io::Result<()> {
        let Some(tmp) = self.name.as_ref() else {
            return Err(io::Error::other("the temporary item was already placed"));
        };
        if replace {
            rustix::fs::renameat(self.dir, tmp.as_c_str(), self.dir, name)?;
        } else {
            rename_noreplace(self.dir, tmp, self.dir, name)?;
        }
        self.name = None;
        Ok(())
    }
}

impl Drop for Temp<'_> {
    fn drop(&mut self) {
        if let Some(n) = self.name.take() {
            let _ = rustix::fs::unlinkat(self.dir, n.as_c_str(), AtFlags::empty());
        }
    }
}

/// Renames without replacing. Where `RENAME_NOREPLACE` is not supported, falls back to a
/// check before the rename (FAT has no atomic way).
pub(crate) fn rename_noreplace(
    from_dir: BorrowedFd<'_>,
    from: &CStr,
    to_dir: BorrowedFd<'_>,
    to: &CStr,
) -> io::Result<()> {
    match rustix::fs::renameat_with(from_dir, from, to_dir, to, RenameFlags::NOREPLACE) {
        Ok(()) => Ok(()),
        Err(Errno::INVAL) => match lstat_at(to_dir, to) {
            Ok(_) => Err(Errno::EXIST.into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Ok(rustix::fs::renameat(from_dir, from, to_dir, to)?)
            }
            Err(e) => Err(e),
        },
        Err(e) => Err(e.into()),
    }
}

/// Removes an item and, for a folder, everything in it. Never follows a link and works
/// through open folder handles. Used only on temporary folders this crate made.
pub(crate) fn remove_tree(parent: BorrowedFd<'_>, name: &CStr) -> io::Result<()> {
    let st = lstat_at(parent, name)?;
    if file_type(&st) == FileType::Directory {
        let fd = open_dir_at(parent, name)?;
        // A folder made unreadable by an archive's modes is opened up first.
        let _ = rustix::fs::fchmod(&fd, Mode::from_raw_mode(0o700));
        loop {
            let names = read_names(fd.as_fd())?;
            if names.is_empty() {
                break;
            }
            for n in &names {
                match remove_tree(fd.as_fd(), n) {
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn beneath_refuses_links_both_ways() {
        let t = tempfile::tempdir().unwrap();
        let root_path = t.path().join("root");
        let outside = t.path().join("outside");
        std::fs::create_dir_all(root_path.join("real/sub")).unwrap();
        std::fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root_path.join("abs")).unwrap();
        std::os::unix::fs::symlink("real", root_path.join("rel")).unwrap();
        std::fs::write(root_path.join("file"), b"x").unwrap();
        let root = open_dir(&root_path).unwrap();
        for open in [open_beneath, open_beneath_fallback] {
            assert!(open(root.as_fd(), b"real/sub").is_ok());
            for bad in [&b"abs"[..], b"rel", b"rel/sub", b"file", b"file/x"] {
                assert!(
                    matches!(open(root.as_fd(), bad), Err(Beneath::Blocked(_))),
                    "{}",
                    String::from_utf8_lossy(bad)
                );
            }
            assert!(matches!(
                open(root.as_fd(), b"real/none"),
                Err(Beneath::Missing)
            ));
        }
        let mut created = Vec::new();
        assert!(matches!(
            make_dirs_beneath(root.as_fd(), b"abs/new", &mut created),
            Err(Beneath::Blocked(_))
        ));
        assert!(created.is_empty());
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 0);
        make_dirs_beneath(root.as_fd(), b"real/n1/n2", &mut created).unwrap();
        assert_eq!(created, vec![b"real/n1".to_vec(), b"real/n1/n2".to_vec()]);
    }

    #[test]
    fn temp_place_never_clobbers() {
        let t = tempfile::tempdir().unwrap();
        let dir = open_dir(t.path()).unwrap();
        std::fs::write(t.path().join("taken"), b"old").unwrap();
        let (mut tmp, _f) = Temp::file(dir.as_fd()).unwrap();
        let e = tmp.place(c"taken", false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        tmp.place(c"free", false).unwrap();
        drop(tmp);
        assert_eq!(std::fs::read(t.path().join("taken")).unwrap(), b"old");
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 2);
        // An unplaced temporary file disappears.
        let (tmp, _f) = Temp::file(dir.as_fd()).unwrap();
        drop(tmp);
        assert_eq!(std::fs::read_dir(t.path()).unwrap().count(), 2);
    }
}
