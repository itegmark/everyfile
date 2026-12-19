//! Saving and loading a [`Snapshot`], so the app starts with a full index at once.
//!
//! The file is a header followed by length-prefixed sections, one per array of the
//! index, in native byte order (it is a cache for this machine, not an exchange format).
//! A load that finds a different format version, a different scan configuration, or any
//! inconsistency returns an error, and the caller rescans.

use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::Snapshot;
use crate::fold::fold;
use crate::index::{Index, Root, parent_of};
use crate::meta::Meta;

const MAGIC: &[u8; 8] = b"EVRYWHR\0";
const VERSION: u32 = 1;

/// `$XDG_CACHE_HOME/everyfile/index.bin`, or `~/.cache/everyfile/index.bin`.
pub fn default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("everyfile").join("index.bin")
}

/// Writes `snap` to `path` atomically (temporary file, then rename). The file and its
/// folder are private to the user: the index lists every file name the user can see.
pub fn save(path: &Path, snap: &Snapshot, key: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    // A name unique to this process and call, so the app and `ew` never write the
    // same temporary file (CFG-4).
    static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("tmp.{}.{seq}", std::process::id()));
    let written = write_file(&tmp, snap, key).and_then(|()| fs::rename(&tmp, path));
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn write_file(tmp: &Path, snap: &Snapshot, key: &[u8]) -> io::Result<()> {
    let file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(tmp)?;
    let mut w = BufWriter::with_capacity(1 << 20, file);
    let ix = &snap.index;
    let scanned = snap
        .scanned_at
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    w.write_all(MAGIC)?;
    w.write_all(&VERSION.to_ne_bytes())?;
    w.write_all(&(snap.meta.is_some() as u32).to_ne_bytes())?;
    w.write_all(&scanned.to_ne_bytes())?;
    section(&mut w, key)?;
    section(&mut w, bytemuck::cast_slice(&ix.parent))?;
    section(&mut w, bytemuck::cast_slice(&ix.name_off))?;
    section(&mut w, &ix.kind)?;
    section(&mut w, &ix.names)?;
    section(&mut w, &ix.folded)?;
    section(&mut w, bytemuck::cast_slice(&ix.by_name))?;
    section(&mut w, bytemuck::cast_slice(&ix.name_rank))?;
    section(&mut w, bytemuck::cast_slice(&ix.by_path))?;
    section(&mut w, bytemuck::cast_slice(&ix.path_rank))?;
    section(&mut w, bytemuck::cast_slice(&ix.dir_slot))?;
    section(&mut w, bytemuck::cast_slice(&ix.dir_entry))?;
    section(&mut w, bytemuck::cast_slice(&ix.dir_path_start))?;
    section(&mut w, bytemuck::cast_slice(&ix.dir_path_len))?;
    section(&mut w, &ix.dir_paths)?;
    section(&mut w, &ix.dir_paths_folded)?;
    section(&mut w, bytemuck::cast_slice(&ix.child_off))?;
    section(&mut w, bytemuck::cast_slice(&ix.children))?;
    let mut roots = Vec::new();
    for r in &ix.roots {
        roots.extend_from_slice(&r.id.to_ne_bytes());
        roots.extend_from_slice(&(r.path.len() as u32).to_ne_bytes());
        roots.extend_from_slice(&r.path);
    }
    section(&mut w, &roots)?;
    if let Some(m) = &snap.meta {
        section(&mut w, bytemuck::cast_slice(&m.size))?;
        section(&mut w, bytemuck::cast_slice(&m.mtime))?;
    }
    let file = w.into_inner().map_err(|e| e.into_error())?;
    file.sync_all()
}

fn section(w: &mut impl Write, bytes: &[u8]) -> io::Result<()> {
    w.write_all(&(bytes.len() as u64).to_ne_bytes())?;
    w.write_all(bytes)?;
    let pad = (8 - bytes.len() % 8) % 8;
    w.write_all(&[0u8; 8][..pad])
}

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("index file: {what}"))
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn take(&mut self, len: usize) -> io::Result<&'a [u8]> {
        let end = self.pos.checked_add(len).filter(|&e| e <= self.buf.len());
        let end = end.ok_or_else(|| bad("truncated"))?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_ne_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> io::Result<u64> {
        Ok(u64::from_ne_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn bytes(&mut self) -> io::Result<&'a [u8]> {
        let len = usize::try_from(self.u64()?).map_err(|_| bad("section length"))?;
        let out = self.take(len)?;
        self.take((8 - len % 8) % 8)?;
        Ok(out)
    }

    fn vec<T: bytemuck::Pod>(&mut self) -> io::Result<Vec<T>> {
        let b = self.bytes()?;
        if b.len() % size_of::<T>() != 0 {
            return Err(bad("section size"));
        }
        Ok(bytemuck::pod_collect_to_vec(b))
    }
}

/// Loads a snapshot saved by [`save`] with the same `key`.
pub fn load(path: &Path, key: &[u8]) -> io::Result<Snapshot> {
    let buf = fs::read(path)?;
    let mut r = Reader { buf: &buf, pos: 0 };
    if r.take(8)? != MAGIC {
        return Err(bad("not an Everyfile index"));
    }
    if r.u32()? != VERSION {
        return Err(bad("older format"));
    }
    let has_meta = r.u32()? == 1;
    let scanned_at = UNIX_EPOCH + Duration::from_secs(r.u64()?);
    if r.bytes()? != key {
        return Err(bad("made with other scan settings"));
    }
    let mut ix = Index {
        parent: r.vec()?,
        name_off: r.vec()?,
        kind: r.vec()?,
        names: r.vec()?,
        folded: r.vec()?,
        by_name: r.vec()?,
        name_rank: r.vec()?,
        by_path: r.vec()?,
        path_rank: r.vec()?,
        dir_slot: r.vec()?,
        dir_entry: r.vec()?,
        dir_path_start: r.vec()?,
        dir_path_len: r.vec()?,
        dir_paths: r.vec()?,
        dir_paths_folded: r.vec()?,
        child_off: r.vec()?,
        children: r.vec()?,
        roots: Vec::new(),
    };
    let mut rr = Reader {
        buf: r.bytes()?,
        pos: 0,
    };
    while rr.pos < rr.buf.len() {
        let id = rr.u32()?;
        let len = rr.u32()? as usize;
        let path = rr.take(len)?.to_vec();
        let parent_path = parent_of(&path).to_vec();
        ix.roots.push(Root {
            id,
            parent_path_folded: fold(&parent_path),
            parent_path,
            path,
        });
    }
    ix.validate().map_err(|e| bad(&e))?;
    let meta = if has_meta {
        let m = Meta {
            size: r.vec()?,
            mtime: r.vec()?,
        };
        if m.size.len() != ix.len() || m.mtime.len() != ix.len() {
            return Err(bad("metadata length"));
        }
        Some(Arc::new(m))
    } else {
        None
    };
    Ok(Snapshot {
        index: Arc::new(ix),
        meta,
        scanned_at,
    })
}

/// Saves to a file path, logging instead of failing; for background use.
pub fn save_quietly(path: &Path, snap: &Snapshot, key: &[u8]) {
    if let Err(e) = save(path, snap, key) {
        eprintln!(
            "everyfile: could not save the index to {}: {e}",
            path.display()
        );
    }
}

/// When the file at `path` was written, if it exists.
pub fn saved_at(path: &Path) -> Option<SystemTime> {
    File::open(path)
        .and_then(|f| f.metadata())
        .and_then(|m| m.modified())
        .ok()
}
