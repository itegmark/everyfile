//! File handles of directories (TRD SEC-3).
//!
//! The client calls [`open_dir`] and [`handle_of`] as the user, so it can only name
//! directories it can open. The service calls [`handle_of`] again on the descriptor the
//! client sent and accepts the registration only if both agree, so a client cannot
//! register a handle it guessed or copied for a directory it cannot reach.

use std::ffi::CStr;
use std::io;
use std::os::fd::{AsRawFd, BorrowedFd, OwnedFd};
use std::path::Path;

use rustix::fs::{self as rfs, AtFlags, FileType, Mode, OFlags, StatxFlags};

use crate::protocol::{FileHandle, MAX_HANDLE};

/// Opens a directory for registration: read-only, close-on-exec. Opening needs the same
/// permissions as listing it, which the app needs anyway to re-read it.
pub fn open_dir(path: &Path) -> io::Result<OwnedFd> {
    Ok(rfs::open(
        path,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?)
}

fn statx_cached(fd: BorrowedFd<'_>, mask: StatxFlags) -> io::Result<rfs::Statx> {
    // `AT_STATX_DONT_SYNC`: answer from cached attributes, so a network or FUSE file system
    // is not asked (and cannot stall the caller) just to say what kind of file this is.
    Ok(rfs::statx(
        fd,
        c"",
        AtFlags::EMPTY_PATH | AtFlags::STATX_DONT_SYNC,
        mask,
    )?)
}

/// True if `fd` refers to a directory.
pub fn is_dir(fd: BorrowedFd<'_>) -> io::Result<bool> {
    let st = statx_cached(fd, StatxFlags::TYPE)?;
    Ok(FileType::from_raw_mode(st.stx_mode.into()) == FileType::Directory)
}

/// The device (major, minor) of the file system `fd` is on.
pub fn dev_of(fd: BorrowedFd<'_>) -> io::Result<(u32, u32)> {
    let st = statx_cached(fd, StatxFlags::TYPE)?;
    Ok((st.stx_dev_major, st.stx_dev_minor))
}

/// The file system id of the file system `fd` is on, as fanotify reports it.
pub fn fsid_of(fd: BorrowedFd<'_>) -> io::Result<[u8; 8]> {
    let mut st = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: `st` is a valid out-pointer for `fstatfs`; read only after it succeeds.
    let st = unsafe {
        if libc::fstatfs(fd.as_raw_fd(), st.as_mut_ptr()) != 0 {
            return Err(io::Error::last_os_error());
        }
        st.assume_init()
    };
    // SAFETY: `fsid_t` is two C ints (8 bytes, no padding); fanotify reports the same bytes
    // as `__kernel_fsid_t`.
    let fsid: [u8; 8] = unsafe { std::mem::transmute(st.f_fsid) };
    Ok(fsid)
}

#[repr(C)]
struct HandleBuf {
    handle_bytes: libc::c_uint,
    handle_type: libc::c_int,
    f_handle: [u8; MAX_HANDLE],
}

/// The handle of the object `fd` refers to (`name_to_handle_at` with `AT_EMPTY_PATH`) and
/// its file system id. Fails with `EOPNOTSUPP` on file systems without file handles.
pub fn handle_of(fd: BorrowedFd<'_>) -> io::Result<FileHandle> {
    let mut buf = HandleBuf {
        handle_bytes: MAX_HANDLE as libc::c_uint,
        handle_type: 0,
        f_handle: [0; MAX_HANDLE],
    };
    let mut mount_id: libc::c_int = 0;
    let empty: &CStr = c"";
    // SAFETY: `buf` is a `struct file_handle` with room for `MAX_HANDLE` bytes, as
    // `handle_bytes` says; `empty` is a valid C string; `mount_id` is a valid out-pointer.
    let rc = unsafe {
        libc::name_to_handle_at(
            fd.as_raw_fd(),
            empty.as_ptr(),
            (&raw mut buf).cast::<libc::file_handle>(),
            &mut mount_id,
            libc::AT_EMPTY_PATH,
        )
    };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    let len = (buf.handle_bytes as usize).min(MAX_HANDLE);
    if len == 0 {
        return Err(io::Error::from_raw_os_error(libc::EOPNOTSUPP));
    }
    Ok(FileHandle {
        fsid: fsid_of(fd)?,
        handle_type: buf.handle_type,
        bytes: buf.f_handle[..len].into(),
    })
}

#[cfg(test)]
mod tests {
    use std::os::fd::AsFd;

    use super::*;

    #[test]
    fn same_directory_same_handle_other_directory_other_handle() {
        let tmp = tempfile::tempdir().unwrap();
        let a = tmp.path().join("a");
        let b = tmp.path().join("b");
        std::fs::create_dir(&a).unwrap();
        std::fs::create_dir(&b).unwrap();
        std::os::unix::fs::symlink(&a, tmp.path().join("link")).unwrap();

        let ha = handle_of(open_dir(&a).unwrap().as_fd()).unwrap();
        let ha2 = handle_of(open_dir(&tmp.path().join("link")).unwrap().as_fd()).unwrap();
        let hb = handle_of(open_dir(&b).unwrap().as_fd()).unwrap();
        assert_eq!(ha, ha2, "the same directory through a link");
        assert_ne!(ha, hb);
        assert_eq!(ha.fsid, hb.fsid, "same file system");
        assert!(is_dir(open_dir(&a).unwrap().as_fd()).unwrap());
    }

    #[test]
    fn files_are_not_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("f");
        std::fs::write(&f, b"x").unwrap();
        assert!(open_dir(&f).is_err());
        let fd = rfs::open(&f, OFlags::RDONLY | OFlags::CLOEXEC, Mode::empty()).unwrap();
        assert!(!is_dir(fd.as_fd()).unwrap());
    }
}
