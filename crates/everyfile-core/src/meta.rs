//! Sizes and modification times, collected after the names are already searchable.
//!
//! One `statx` per entry, issued relative to an `O_PATH` handle of the entry's directory
//! (so the kernel never re-walks the full path), with `AT_STATX_DONT_SYNC` so network or
//! FUSE filesystems answer from cache. Directory sizes are the totals of their contents.

use std::ffi::CStr;
use std::sync::atomic::{AtomicBool, Ordering};

use rayon::prelude::*;
use rustix::fs::{self as rfs, AtFlags, Mode, OFlags, StatxFlags};

use crate::index::{Index, NONE};

/// Marks an entry whose modification time could not be read.
pub const UNKNOWN_TIME: i64 = i64::MIN;

pub struct Meta {
    pub(crate) size: Vec<u64>,
    /// Seconds since the Unix epoch, or [`UNKNOWN_TIME`].
    pub(crate) mtime: Vec<i64>,
}

/// A raw pointer that may cross threads; every use writes a distinct index.
struct Shared<T>(*mut T);
unsafe impl<T: Send> Send for Shared<T> {}
unsafe impl<T: Send> Sync for Shared<T> {}
impl<T> Shared<T> {
    /// # Safety
    /// `i` is in bounds and no other thread reads or writes element `i` concurrently.
    unsafe fn write(&self, i: usize, v: T) {
        unsafe { self.0.add(i).write(v) }
    }
}

impl Meta {
    /// Size in bytes (for directories, the total size of everything below them).
    #[inline]
    pub fn size(&self, id: u32) -> u64 {
        self.size[id as usize]
    }

    /// Modification time in seconds since the Unix epoch.
    #[inline]
    pub fn mtime(&self, id: u32) -> Option<i64> {
        match self.mtime[id as usize] {
            UNKNOWN_TIME => None,
            t => Some(t),
        }
    }

    /// Stats every entry of `index` on the current rayon pool. Returns `None` if cancelled.
    pub fn collect(index: &Index, cancel: &AtomicBool) -> Option<Meta> {
        let n = index.len();
        let mut size = vec![0u64; n];
        let mut mtime = vec![UNKNOWN_TIME; n];
        let sizes = Shared(size.as_mut_ptr());
        let times = Shared(mtime.as_mut_ptr());
        let mask = StatxFlags::SIZE | StatxFlags::MTIME;
        let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::STATX_DONT_SYNC;

        (0..index.dir_count()).into_par_iter().for_each(|slot| {
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let dir = index.dir_entry[slot];
            let Ok(fd) = rfs::open(
                index.dir_path(dir),
                OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
                Mode::empty(),
            ) else {
                return;
            };
            for &child in index.children(dir) {
                let Ok(name) = CStr::from_bytes_with_nul(index.name_with_nul(child)) else {
                    continue;
                };
                if let Ok(st) = rfs::statx(&fd, name, flags, mask) {
                    // SAFETY: `child` < n, and each entry has exactly one parent directory,
                    // so exactly one task writes its slot.
                    unsafe {
                        sizes.write(child as usize, st.stx_size);
                        times.write(child as usize, st.stx_mtime.tv_sec);
                    }
                }
            }
        });
        if cancel.load(Ordering::Relaxed) {
            return None;
        }
        for root in index.roots() {
            if let Ok(st) = rfs::statx(rfs::CWD, root.path.as_slice(), flags, mask) {
                mtime[root.id as usize] = st.stx_mtime.tv_sec;
            }
        }

        sum_folder_sizes(index, &mut size);
        Some(Meta { size, mtime })
    }

    pub fn memory_bytes(&self) -> usize {
        self.size.len() * 8 + self.mtime.len() * 8
    }
}

/// Replaces every folder's size with the total of everything below it (TRD IDX-1). In
/// reverse path order every entry comes after its whole subtree, so one pass suffices.
pub(crate) fn sum_folder_sizes(index: &Index, size: &mut [u64]) {
    for &d in &index.dir_entry {
        size[d as usize] = 0;
    }
    for &id in index.by_path().iter().rev() {
        let p = index.parent[id as usize];
        if p != NONE {
            size[p as usize] += size[id as usize];
        }
    }
}
