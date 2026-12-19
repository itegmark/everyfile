//! Helpers for the archive tests: hand-built tar archives (so hostile headers can be made
//! that no well-behaved writer would produce), tree comparison, and no-op callbacks.
//! Everything lives in temporary folders (TRD TEST-8).

#![allow(dead_code)]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use everyfile_archive::{Cancelled, Conflict, Progress};

pub fn umask() -> u32 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("Umask:"))
                .and_then(|v| u32::from_str_radix(v.trim(), 8).ok())
        })
        .unwrap_or(0o022)
}

pub fn no_progress() -> impl FnMut(&Progress<'_>) -> Result<(), Cancelled> {
    |_| Ok(())
}

pub fn answer(c: Conflict) -> impl FnMut(&Path) -> Conflict {
    move |_| c
}

pub fn never_asked() -> impl FnMut(&Path) -> Conflict {
    |p| panic!("unexpected conflict for {}", p.display())
}

fn octal(field: &mut [u8], v: u64) {
    let s = format!("{:0w$o}\0", v, w = field.len() - 1);
    field.copy_from_slice(s.as_bytes());
}

/// A ustar header with every field under the test's control.
pub fn header(name: &[u8], typeflag: u8, size: u64, link: &[u8], mode: u32) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name);
    octal(&mut h[100..108], u64::from(mode));
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], 1_600_000_000);
    h[156] = typeflag;
    h[157..157 + link.len()].copy_from_slice(link);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[148..156].fill(b' ');
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    let s = format!("{sum:06o}\0 ");
    h[148..156].copy_from_slice(s.as_bytes());
    h
}

/// A tar archive built header by header.
#[derive(Default)]
pub struct RawTar(pub Vec<u8>);

impl RawTar {
    pub fn new() -> Self {
        Self::default()
    }

    /// An entry whose header declares `declared` bytes, followed by `data` (which may be
    /// longer, for the "larger than declared" case).
    pub fn raw(
        &mut self,
        name: &[u8],
        typeflag: u8,
        declared: u64,
        data: &[u8],
        link: &[u8],
        mode: u32,
    ) -> &mut Self {
        self.0
            .extend_from_slice(&header(name, typeflag, declared, link, mode));
        self.0.extend_from_slice(data);
        let pad = (512 - data.len() % 512) % 512;
        self.0.extend(std::iter::repeat_n(0u8, pad));
        self
    }

    pub fn file(&mut self, name: &[u8], data: &[u8]) -> &mut Self {
        self.raw(name, b'0', data.len() as u64, data, b"", 0o644)
    }

    pub fn file_mode(&mut self, name: &[u8], data: &[u8], mode: u32) -> &mut Self {
        self.raw(name, b'0', data.len() as u64, data, b"", mode)
    }

    pub fn dir(&mut self, name: &[u8]) -> &mut Self {
        self.raw(name, b'5', 0, b"", b"", 0o755)
    }

    pub fn symlink(&mut self, name: &[u8], target: &[u8]) -> &mut Self {
        self.raw(name, b'2', 0, b"", target, 0o777)
    }

    pub fn hardlink(&mut self, name: &[u8], target: &[u8]) -> &mut Self {
        self.raw(name, b'1', 0, b"", target, 0o644)
    }

    pub fn finish(&mut self) -> Vec<u8> {
        self.0.extend(std::iter::repeat_n(0u8, 1024));
        std::mem::take(&mut self.0)
    }
}

/// Every path under `root`, relative, sorted.
pub fn list(root: &Path) -> Vec<PathBuf> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<PathBuf>) {
        let Ok(rd) = fs::read_dir(dir) else { return };
        for e in rd {
            let e = e.unwrap();
            let p = e.path();
            out.push(p.strip_prefix(base).unwrap().to_path_buf());
            if e.file_type().unwrap().is_dir() {
                walk(base, &p, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

/// True when any name under `root` looks like a leftover temporary item.
pub fn has_temp(root: &Path) -> bool {
    list(root).iter().any(|p| {
        p.file_name()
            .is_some_and(|n| n.as_bytes().starts_with(b".everyfile-"))
    })
}

/// Asserts that `b` holds the same tree as `a`: names, types, contents, link targets,
/// permission bits (after the umask) and file modification times.
pub fn assert_same_tree(a: &Path, b: &Path, check_mtime: bool) {
    let la = list(a);
    let lb = list(b);
    assert_eq!(la, lb, "different names");
    let mask = !umask() & 0o777;
    for rel in la {
        let (pa, pb) = (a.join(&rel), b.join(&rel));
        let (ma, mb) = (
            fs::symlink_metadata(&pa).unwrap(),
            fs::symlink_metadata(&pb).unwrap(),
        );
        assert_eq!(ma.file_type(), mb.file_type(), "{}", rel.display());
        if ma.file_type().is_symlink() {
            assert_eq!(
                fs::read_link(&pa).unwrap(),
                fs::read_link(&pb).unwrap(),
                "{}",
                rel.display()
            );
            continue;
        }
        assert_eq!(
            ma.permissions().mode() & mask,
            mb.permissions().mode() & 0o7777,
            "mode of {}",
            rel.display()
        );
        if ma.is_file() {
            assert_eq!(
                fs::read(&pa).unwrap(),
                fs::read(&pb).unwrap(),
                "{}",
                rel.display()
            );
            if check_mtime {
                assert_eq!(ma.mtime(), mb.mtime(), "mtime of {}", rel.display());
            }
        }
    }
}
