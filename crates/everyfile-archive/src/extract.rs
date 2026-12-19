//! Extraction (TRD OPS-18, OPS-21, CTX-4). Every entry is checked before anything is
//! written: its name must be relative without `..`, its folder is opened beneath the target
//! without following any link (`openat2` with `RESOLVE_BENEATH`), device nodes and FIFOs are
//! skipped, setuid and setgid bits and owners are dropped, hard links must point to a
//! regular file this archive already extracted, and file data must not exceed its declared
//! size or the output limit. Files are written under a temporary name and renamed into
//! place when complete; existing items are only replaced when the caller says so.

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use rustix::fs::{AtFlags, FileType, Mode, Timespec, Timestamps};
use rustix::io::Errno;

use crate::names::{
    Format, clean_entry_path, format_from_magic, format_from_name, keep_both_name, path_from_bytes,
    split_last,
};
use crate::sys::{self, Beneath, Temp};
use crate::{Cancelled, Conflict, Error, ExtractOptions, Progress, Summary};

/// Size of a read from an entry; also how often progress is reported and cancel checked.
const CHUNK: usize = 256 << 10;

/// Longest symbolic link target taken from an archive (the kernel's `PATH_MAX`).
const MAX_LINK: usize = 4096;

/// What an entry is.
#[derive(Debug)]
enum Kind {
    Dir,
    File,
    Symlink(Vec<u8>),
    HardLink(Vec<u8>),
    /// Not extracted; the text says why.
    Special(&'static str),
}

/// Permission bits and modification time from the archive, where it has them.
#[derive(Clone, Copy, Debug, Default)]
struct Meta {
    mode: Option<u32>,
    mtime: Option<i64>,
}

/// A regular file this extraction placed, for checking hard links to it.
struct Placed {
    actual: Vec<u8>,
    dev: u64,
    ino: u64,
}

/// Counts the archive bytes consumed, for progress.
struct Counting<R> {
    inner: R,
    pos: Rc<Cell<u64>>,
}

impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.pos.set(self.pos.get().saturating_add(n as u64));
        Ok(n)
    }
}

impl<R: Seek> Seek for Counting<R> {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let p = self.inner.seek(to)?;
        self.pos.set(p);
        Ok(p)
    }
}

/// Writes entries beneath the target folder.
struct Sink<'a> {
    root: OwnedFd,
    /// Shown to the conflict callback: where the target folder is (or will be).
    root_path: PathBuf,
    umask: u32,
    limit: u64,
    max_entries: u64,
    on_conflict: &'a mut dyn FnMut(&Path) -> Conflict,
    progress: &'a mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
    pos: Rc<Cell<u64>>,
    total: u64,
    summary: Summary,
    seen: u64,
    /// Regular files placed, by their cleaned name in the archive.
    files: HashMap<Vec<u8>, Placed>,
    /// Non-folders placed, by their path beneath the target. A later entry of the same
    /// name replaces them, as tar does for appended members.
    placed: HashSet<Vec<u8>>,
    /// Folders made by this extraction, with the mode and time to give them at the end.
    dirs: HashMap<Vec<u8>, Meta>,
    /// Folder entries written under another name (Keep both): archive path → actual path.
    redirects: HashMap<Vec<u8>, Vec<u8>>,
    /// Folder entries skipped: everything inside them is skipped too.
    skipped_dirs: HashSet<Vec<u8>>,
    /// The last folder opened, as most archives list a folder's entries together.
    cache: Option<(Vec<u8>, OwnedFd)>,
    warned_bits: bool,
    buf: Vec<u8>,
}

/// A cleaned path and its folders, longest first: `a/b/c`, `a/b`, `a`. Lookups per
/// ancestor keep hostile archives with many folders from making extraction quadratic.
fn ancestors(clean: &[u8]) -> impl Iterator<Item = &[u8]> {
    std::iter::successors(Some(clean), |p| {
        p.iter().rposition(|&b| b == b'/').map(|i| &p[..i])
    })
}

fn join(parent: &[u8], name: &[u8]) -> Vec<u8> {
    let mut v = Vec::with_capacity(parent.len() + 1 + name.len());
    v.extend_from_slice(parent);
    if !parent.is_empty() {
        v.push(b'/');
    }
    v.extend_from_slice(name);
    v
}

/// Errors from reading an archive: damage unless the system reported an error.
fn read_error(e: io::Error) -> Error {
    if e.raw_os_error().is_some() {
        Error::Io(e)
    } else {
        Error::Malformed(e.to_string())
    }
}

fn zip_error(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::Io(e) => read_error(e),
        e => Error::Malformed(e.to_string()),
    }
}

/// Errors that concern one entry's name on this file system; the entry is skipped.
fn is_name_error(e: &Error) -> bool {
    match e {
        Error::Io(e) => [Errno::NAMETOOLONG, Errno::INVAL, Errno::ILSEQ]
            .iter()
            .any(|&n| sys::errno_is(e, n)),
        _ => false,
    }
}

fn times(mtime: i64) -> Timestamps {
    Timestamps {
        last_access: Timespec {
            tv_sec: 0,
            tv_nsec: rustix::fs::UTIME_OMIT,
        },
        last_modification: Timespec {
            tv_sec: mtime as _,
            tv_nsec: 0,
        },
    }
}

/// A free "Keep both" name for `name` in `dir` (TRD OPS-4).
pub(crate) fn free_name(dir: BorrowedFd<'_>, name: &[u8]) -> Result<Vec<u8>, Error> {
    for n in 2..10_000 {
        let cand = keep_both_name(OsStr::from_bytes(name), n).into_vec();
        match sys::lstat_at(dir, &sys::cstr(&cand)?) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(cand),
            Err(e) => return Err(e.into()),
            Ok(_) => {}
        }
    }
    Err(Error::AlreadyExists(path_from_bytes(name)))
}

impl<'a> Sink<'a> {
    fn report(&mut self, current: &Path) -> Result<(), Error> {
        let p = Progress {
            current,
            entries: self.summary.entries,
            read: self.pos.get(),
            total: self.total,
            written: self.summary.bytes,
        };
        (self.progress)(&p).map_err(|_| Error::Cancelled)
    }

    fn ask(&mut self, actual: &[u8]) -> Conflict {
        let p = self.root_path.join(OsStr::from_bytes(actual));
        (self.on_conflict)(&p)
    }

    /// Where an archive path lands, after folders renamed by Keep both.
    fn redirect(&self, clean: &[u8]) -> Vec<u8> {
        if !self.redirects.is_empty() {
            for from in ancestors(clean) {
                if let Some(to) = self.redirects.get(from) {
                    let mut v = to.clone();
                    v.extend_from_slice(&clean[from.len()..]);
                    return v;
                }
            }
        }
        clean.to_vec()
    }

    /// True when `clean` is a skipped folder or inside one.
    fn in_skipped_dir(&self, clean: &[u8]) -> bool {
        !self.skipped_dirs.is_empty() && ancestors(clean).any(|a| self.skipped_dirs.contains(a))
    }

    /// Opens (making it if needed) the folder `rel` beneath the target. `Ok(Err(why))`
    /// when the way there is blocked by a link or a file.
    fn parent(&mut self, rel: &[u8]) -> Result<Result<OwnedFd, &'static str>, Error> {
        if let Some((k, fd)) = &self.cache
            && k == rel
        {
            return Ok(Ok(fd.try_clone()?));
        }
        let fd = match sys::open_beneath(self.root.as_fd(), rel) {
            Ok(fd) => fd,
            Err(Beneath::Missing) => {
                let mut created = Vec::new();
                let r = sys::make_dirs_beneath(self.root.as_fd(), rel, &mut created);
                for c in created {
                    self.dirs.entry(c).or_default();
                }
                match r {
                    Ok(fd) => fd,
                    Err(Beneath::Blocked(why)) => return Ok(Err(why)),
                    Err(Beneath::Missing) => return Ok(Err("a folder on the way vanished")),
                    Err(Beneath::Io(e)) => return Err(e.into()),
                }
            }
            Err(Beneath::Blocked(why)) => return Ok(Err(why)),
            Err(Beneath::Io(e)) => return Err(e.into()),
        };
        self.cache = Some((rel.to_vec(), fd.try_clone()?));
        Ok(Ok(fd))
    }

    /// The final permission bits: no setuid, setgid or sticky bit (TRD OPS-21), and the
    /// user's umask applied, as tar and unzip do for unprivileged users.
    fn mode(&mut self, shown: &Path, mode: Option<u32>, default: u32) -> Mode {
        let m = mode.unwrap_or(default);
        if m & 0o7000 != 0 && !self.warned_bits {
            self.warned_bits = true;
            self.summary
                .warn(shown, "setuid, setgid and sticky bits were dropped");
        }
        Mode::from_raw_mode(m & 0o777 & !self.umask)
    }

    /// Reads and discards what is left of an entry, still reporting progress.
    fn drain(&mut self, data: &mut dyn Read, shown: &Path) -> Result<(), Error> {
        let mut buf = std::mem::take(&mut self.buf);
        buf.resize(CHUNK, 0);
        let r = (|| loop {
            match data.read(&mut buf) {
                Ok(0) => return Ok(()),
                Ok(_) => self.report(shown)?,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(read_error(e)),
            }
        })();
        self.buf = buf;
        r
    }

    /// Copies an entry's data into `file`, enforcing its declared size and the output limit.
    fn write_data(
        &mut self,
        file: &File,
        data: &mut dyn Read,
        declared: u64,
        shown: &Path,
    ) -> Result<(), Error> {
        let mut buf = std::mem::take(&mut self.buf);
        buf.resize(CHUNK, 0);
        let r = (|| {
            let mut count = 0u64;
            let mut out = file;
            loop {
                let n = match data.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.to_string().contains("declared") => {
                        return Err(Error::EntryTooLarge {
                            entry: shown.to_path_buf(),
                            declared,
                        });
                    }
                    Err(e) => return Err(read_error(e)),
                };
                count = count.saturating_add(n as u64);
                if count > declared {
                    return Err(Error::EntryTooLarge {
                        entry: shown.to_path_buf(),
                        declared,
                    });
                }
                self.summary.bytes = self.summary.bytes.saturating_add(n as u64);
                if self.summary.bytes > self.limit {
                    return Err(Error::LimitExceeded(format!(
                        "the archive expands to more than {} bytes, the limit for an archive \
                         of this size",
                        self.limit
                    )));
                }
                out.write_all(&buf[..n])?;
                self.report(shown)?;
            }
            if count < declared {
                return Err(Error::Malformed(format!(
                    "{} is shorter than its header declares",
                    shown.display()
                )));
            }
            Ok(())
        })();
        self.buf = buf;
        r
    }

    /// Handles one entry. `data` is the entry's content; whatever is left unread the
    /// caller drains.
    fn entry(
        &mut self,
        raw: &[u8],
        kind: Kind,
        meta: Meta,
        size: u64,
        data: &mut dyn Read,
    ) -> Result<(), Error> {
        self.seen += 1;
        if self.seen > self.max_entries {
            return Err(Error::LimitExceeded(format!(
                "the archive has more than {} entries",
                self.max_entries
            )));
        }
        let shown = path_from_bytes(raw);
        self.report(&shown)?;
        let clean = match clean_entry_path(raw) {
            Ok(c) => c,
            Err(why) => {
                self.summary.skip(&shown, why);
                return Ok(());
            }
        };
        if clean.is_empty() {
            if !matches!(kind, Kind::Dir) {
                self.summary.skip(&shown, "the entry has no name");
            }
            return Ok(());
        }
        if self.in_skipped_dir(&clean) {
            self.summary
                .skip(&shown, "it is inside a folder that was skipped");
            return Ok(());
        }
        if let Kind::Special(why) = kind {
            self.summary.skip(&shown, why);
            return Ok(());
        }
        let actual = self.redirect(&clean);
        let (parent_rel, name) = split_last(&actual);
        let parent = match self.parent(parent_rel)? {
            Ok(fd) => fd,
            Err(why) => {
                self.summary.skip(&shown, why);
                return Ok(());
            }
        };
        let r = match kind {
            Kind::Dir => self.dir(&shown, &clean, parent_rel, &parent, name, meta),
            kind => self.item(
                &shown, &clean, parent_rel, &parent, name, kind, meta, size, data,
            ),
        };
        match r {
            Err(e) if is_name_error(&e) => {
                self.summary.skip(&shown, e.to_string());
                Ok(())
            }
            r => r,
        }
    }

    /// A folder entry: made, or merged with an existing folder (TRD OPS-4).
    fn dir(
        &mut self,
        shown: &Path,
        clean: &[u8],
        parent_rel: &[u8],
        parent: &OwnedFd,
        name: &[u8],
        meta: Meta,
    ) -> Result<(), Error> {
        let pd = parent.as_fd();
        let mut name = name.to_vec();
        loop {
            let cname = sys::cstr(&name)?;
            let actual = join(parent_rel, &name);
            match sys::lstat_at(pd, &cname) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    match rustix::fs::mkdirat(pd, cname.as_c_str(), Mode::from_raw_mode(0o700)) {
                        Ok(()) => {}
                        Err(Errno::EXIST) => continue,
                        Err(e) => return Err(e.into()),
                    }
                    if actual != self.redirect(clean) {
                        self.redirects.insert(clean.to_vec(), actual.clone());
                    }
                    self.dirs.insert(actual, meta);
                    self.summary.entries += 1;
                    return Ok(());
                }
                Err(e) => return Err(e.into()),
                Ok(st) if sys::file_type(&st) == FileType::Directory => {
                    // Merge. A folder this extraction made takes the entry's metadata;
                    // one that was there before keeps its own.
                    if let Some(m) = self.dirs.get_mut(&actual) {
                        m.mode = meta.mode.or(m.mode);
                        m.mtime = meta.mtime.or(m.mtime);
                    }
                    return Ok(());
                }
                Ok(_) => match self.ask(&actual) {
                    Conflict::Skip => {
                        self.skipped_dirs.insert(clean.to_vec());
                        self.summary.skip(
                            shown,
                            "an item with this name exists; the folder and its contents were \
                             skipped",
                        );
                        return Ok(());
                    }
                    Conflict::Cancel => return Err(Error::Cancelled),
                    Conflict::Replace | Conflict::KeepBoth => {
                        name = free_name(pd, &name)?;
                        self.summary.warn(
                            shown,
                            format!(
                                "a file has this name; the folder was extracted as {}",
                                String::from_utf8_lossy(&name)
                            ),
                        );
                    }
                },
            }
        }
    }

    /// A file, symbolic link or hard link entry.
    #[allow(clippy::too_many_arguments)]
    fn item(
        &mut self,
        shown: &Path,
        clean: &[u8],
        parent_rel: &[u8],
        parent: &OwnedFd,
        name: &[u8],
        kind: Kind,
        meta: Meta,
        size: u64,
        data: &mut dyn Read,
    ) -> Result<(), Error> {
        let pd = parent.as_fd();
        // A hard link must point to a regular file this archive extracted, still the same.
        let mut link_src: Option<(OwnedFd, CString)> = None;
        match &kind {
            Kind::HardLink(target) => {
                let tc = match clean_entry_path(target) {
                    Ok(t) if !t.is_empty() => t,
                    _ => {
                        self.summary
                            .skip(shown, "the hard link points outside the archive");
                        return Ok(());
                    }
                };
                let Some(p) = self.files.get(&tc) else {
                    self.summary.skip(
                        shown,
                        "the hard link points to an item not extracted from this archive",
                    );
                    return Ok(());
                };
                let (dev, ino) = (p.dev, p.ino);
                let src_actual = p.actual.clone();
                let (sp, sn) = split_last(&src_actual);
                let sname = sys::cstr(sn)?;
                let sfd = sys::open_beneath(self.root.as_fd(), sp).ok();
                let same = sfd
                    .as_ref()
                    .and_then(|fd| sys::lstat_at(fd.as_fd(), &sname).ok());
                match (sfd, same) {
                    (Some(fd), Some(st))
                        if sys::file_type(&st) == FileType::RegularFile
                            && st.st_dev == dev
                            && st.st_ino == ino =>
                    {
                        if src_actual == join(parent_rel, name) {
                            return Ok(()); // a link to itself
                        }
                        link_src = Some((fd, sname));
                    }
                    _ => {
                        self.summary.skip(
                            shown,
                            "the hard link's target changed after it was extracted",
                        );
                        return Ok(());
                    }
                }
            }
            Kind::Symlink(target) if target.is_empty() || target.contains(&0) => {
                self.summary.skip(shown, "the link has no valid target");
                return Ok(());
            }
            _ => {}
        }

        let mut name = name.to_vec();
        let mut temp: Option<Temp<'_>> = None;
        let mut identity = (0u64, 0u64);
        loop {
            let cname = sys::cstr(&name)?;
            let actual = join(parent_rel, &name);
            let mut replace = false;
            match sys::lstat_at(pd, &cname) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
                Ok(st) => {
                    let is_dir = sys::file_type(&st) == FileType::Directory;
                    if !is_dir && self.placed.contains(&actual) {
                        replace = true; // a later member of the same name, as in tar
                    } else {
                        match self.ask(&actual) {
                            Conflict::Skip => {
                                self.summary.skip(shown, "an item with this name exists");
                                return Ok(());
                            }
                            Conflict::Cancel => return Err(Error::Cancelled),
                            Conflict::Replace if !is_dir => replace = true,
                            c => {
                                name = free_name(pd, &name)?;
                                let why = if c == Conflict::Replace {
                                    "a folder has this name, which a file never replaces"
                                } else {
                                    "an item with this name exists"
                                };
                                self.summary.warn(
                                    shown,
                                    format!(
                                        "{why}; extracted as {}",
                                        String::from_utf8_lossy(&name)
                                    ),
                                );
                                continue;
                            }
                        }
                    }
                }
            }
            if temp.is_none() {
                temp = Some(match &kind {
                    Kind::File => {
                        let (t, f) = Temp::file(pd)?;
                        self.write_data(&f, data, size, shown)?;
                        let mode = self.mode(shown, meta.mode, 0o644);
                        rustix::fs::fchmod(&f, mode)?;
                        if let Some(m) = meta.mtime {
                            let _ = rustix::fs::futimens(&f, &times(m));
                        }
                        let st = rustix::fs::fstat(&f)?;
                        identity = (st.st_dev, st.st_ino);
                        t
                    }
                    Kind::Symlink(target) => Temp::symlink(pd, &sys::cstr(target)?)?,
                    Kind::HardLink(_) => match &link_src {
                        Some((sfd, sname)) => Temp::hard_link(pd, sfd.as_fd(), sname)?,
                        None => return Ok(()),
                    },
                    Kind::Dir | Kind::Special(_) => return Ok(()),
                });
            }
            let Some(t) = temp.as_mut() else {
                return Ok(());
            };
            match t.place(&cname, replace) {
                Ok(()) => {}
                // Appeared meanwhile: ask again.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && !replace => continue,
                Err(e) => return Err(e.into()),
            }
            if let (Kind::Symlink(_), Some(m)) = (&kind, meta.mtime) {
                let _ = rustix::fs::utimensat(pd, &cname, &times(m), AtFlags::SYMLINK_NOFOLLOW);
            }
            if matches!(kind, Kind::File) {
                self.files.insert(
                    clean.to_vec(),
                    Placed {
                        actual: actual.clone(),
                        dev: identity.0,
                        ino: identity.1,
                    },
                );
            } else {
                self.files.remove(clean);
            }
            self.placed.insert(actual);
            self.summary.entries += 1;
            return Ok(());
        }
    }

    /// Gives the folders made their final mode and time, deepest first, now that nothing
    /// more is written into them.
    fn finish(mut self) -> Result<Summary, Error> {
        self.cache = None;
        let mut dirs: Vec<(Vec<u8>, Meta)> = self.dirs.drain().collect();
        dirs.sort_by_key(|(p, _)| Reverse(p.iter().filter(|&&b| b == b'/').count()));
        for (rel, meta) in dirs {
            let shown = path_from_bytes(&rel);
            let mode = self.mode(&shown, meta.mode, 0o755);
            let Ok(fd) = sys::open_beneath(self.root.as_fd(), &rel) else {
                continue;
            };
            if let Err(e) = rustix::fs::fchmod(&fd, mode) {
                self.summary
                    .warn(&shown, format!("its permissions could not be set: {e}"));
            }
            if let Some(m) = meta.mtime {
                let _ = rustix::fs::futimens(&fd, &times(m));
            }
        }
        Ok(self.summary)
    }
}

/// The format of an open archive: first bytes, then the name.
fn sniff(file: &File, path: &Path) -> Result<Format, Error> {
    let mut head = [0u8; 512];
    let mut n = 0;
    while n < head.len() {
        match file.read_at(&mut head[n..], n as u64) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    format_from_magic(&head[..n])
        .or_else(|| path.file_name().and_then(format_from_name))
        .ok_or(Error::UnknownFormat)
}

/// The decompressed stream of a tar-based archive.
fn tar_stream<'r>(format: Format, r: impl Read + 'r) -> Result<Box<dyn Read + 'r>, Error> {
    let r = BufReader::with_capacity(CHUNK, r);
    Ok(match format {
        Format::Tar => Box::new(r),
        Format::TarGz => Box::new(flate2::bufread::MultiGzDecoder::new(r)),
        Format::TarXz => Box::new(lzma_rust2::XzReader::new(r, true)),
        Format::TarZst => Box::new(zstd::stream::read::Decoder::with_buffer(r)?),
        Format::TarBz2 => Box::new(bzip2::bufread::MultiBzDecoder::new(r)),
        Format::Zip => return Err(Error::InvalidInput("zip is not a tar stream".into())),
    })
}

fn tar_kind(e: &tar::Entry<'_, impl Read>, raw: &[u8]) -> Option<Kind> {
    use tar::EntryType as T;
    let link = || {
        e.link_name_bytes()
            .map(|l| l.into_owned())
            .unwrap_or_default()
    };
    Some(match e.header().entry_type() {
        // Old archives mark folders by a trailing slash only.
        T::Regular if raw.ends_with(b"/") && e.size() == 0 => Kind::Dir,
        T::Regular | T::Continuous | T::GNUSparse => Kind::File,
        T::Directory => Kind::Dir,
        T::Symlink => Kind::Symlink(link()),
        T::Link => Kind::HardLink(link()),
        T::Char | T::Block => Kind::Special("device nodes are not created"),
        T::Fifo => Kind::Special("FIFOs are not created"),
        T::XGlobalHeader | T::XHeader | T::GNULongName | T::GNULongLink => return None,
        _ => Kind::Special("this kind of entry is not supported"),
    })
}

fn extract_tar(stream: Box<dyn Read + '_>, sink: &mut Sink<'_>) -> Result<(), Error> {
    let mut ar = tar::Archive::new(stream);
    for e in ar.entries().map_err(read_error)? {
        let mut e = e.map_err(read_error)?;
        let raw = e.path_bytes().into_owned();
        let shown = path_from_bytes(&raw);
        if let Some(kind) = tar_kind(&e, &raw) {
            let meta = Meta {
                mode: e.header().mode().ok(),
                mtime: e
                    .header()
                    .mtime()
                    .ok()
                    .map(|t| t.min(i64::MAX as u64) as i64),
            };
            let size = e.size();
            sink.entry(&raw, kind, meta, size, &mut e)?;
        }
        sink.drain(&mut e, &shown)?;
    }
    Ok(())
}

/// The extended timestamp field of a zip entry (UTC), when present.
fn zip_ext_mtime<R: Read>(f: &zip::read::ZipFile<'_, R>) -> Option<i64> {
    f.extra_data_fields().find_map(|x| match x {
        zip::ExtraField::ExtendedTimestamp(ts) => ts.mod_time().map(i64::from),
        _ => None,
    })
}

/// A zip entry's DOS date and time, which are local time, as Unix time.
fn zip_dos_mtime(d: &zip::read::ZipFileEntry<'_>) -> Option<i64> {
    use chrono::TimeZone;
    let dt = d.last_modified()?;
    let naive = chrono::NaiveDate::from_ymd_opt(
        i32::from(dt.year()),
        u32::from(dt.month()),
        u32::from(dt.day()),
    )?
    .and_hms_opt(
        u32::from(dt.hour()),
        u32::from(dt.minute()),
        u32::from(dt.second()),
    )?;
    chrono::Local
        .from_local_datetime(&naive)
        .earliest()
        .map(|t| t.timestamp())
}

fn zip_entry_info(d: &zip::read::ZipFileEntry<'_>) -> (Vec<u8>, Kind, Meta, u64) {
    // `name` decodes CP437 when the UTF-8 flag is unset (TRD OPS-21).
    let raw = match d.name() {
        Ok(s) => s.as_bytes().to_vec(),
        Err(_) => d.name_raw().to_vec(),
    };
    let mode = (d.system() == zip::System::Unix)
        .then(|| d.external_attributes() >> 16)
        .filter(|&m| m != 0);
    let kind = if d.encrypted() {
        Kind::Special("encrypted entries are not supported")
    } else if d.is_dir() {
        Kind::Dir
    } else {
        match mode.map(|m| m & 0o170000) {
            Some(0o120000) => Kind::Symlink(Vec::new()),
            Some(0o040000) => Kind::Dir,
            Some(0o010000) => Kind::Special("FIFOs are not created"),
            Some(0o020000 | 0o060000) => Kind::Special("device nodes are not created"),
            Some(0o140000) => Kind::Special("sockets are not created"),
            _ => Kind::File,
        }
    };
    let meta = Meta {
        mode: mode.map(|m| m & 0o7777),
        mtime: zip_dos_mtime(d),
    };
    (raw, kind, meta, d.size())
}

fn extract_zip<R: Read + Seek>(r: R, sink: &mut Sink<'_>) -> Result<(), Error> {
    let mut zip = zip::ZipArchive::new(r).map_err(zip_error)?;
    let n = zip.len();
    if n as u64 > sink.max_entries {
        return Err(Error::LimitExceeded(format!(
            "the archive has {n} entries, more than the limit of {}",
            sink.max_entries
        )));
    }
    // The central directory declares every size up front: a bomb is refused before
    // anything is written.
    let mut declared = 0u64;
    for i in 0..n {
        let d = zip.by_index_data(i).map_err(zip_error)?;
        if !d.is_dir() {
            declared = declared.saturating_add(d.size());
        }
    }
    if declared > sink.limit {
        return Err(Error::LimitExceeded(format!(
            "the archive declares {declared} bytes, more than the limit of {} for an archive \
             of this size",
            sink.limit
        )));
    }
    if let Some(free) = sys::free_space(sink.root.as_fd())
        && declared > free
    {
        return Err(Error::NoSpace {
            needed: declared,
            available: free,
        });
    }
    for i in 0..n {
        let (raw, kind, mut meta, size) = {
            let d = zip.by_index_data(i).map_err(zip_error)?;
            zip_entry_info(&d)
        };
        match kind {
            Kind::File | Kind::Symlink(_) | Kind::Dir => {
                let mut f = match zip.by_index(i) {
                    Ok(f) => f,
                    Err(
                        zip::result::ZipError::UnsupportedArchive(_)
                        | zip::result::ZipError::CompressionMethodNotSupported(_),
                    ) => {
                        let kind = Kind::Special("its compression method is not supported");
                        sink.entry(&raw, kind, meta, 0, &mut io::empty())?;
                        continue;
                    }
                    Err(e) => return Err(zip_error(e)),
                };
                meta.mtime = zip_ext_mtime(&f).or(meta.mtime);
                let kind = if matches!(kind, Kind::Symlink(_)) {
                    let mut t = Vec::new();
                    (&mut f)
                        .take(MAX_LINK as u64 + 1)
                        .read_to_end(&mut t)
                        .map_err(read_error)?;
                    if t.len() > MAX_LINK {
                        Kind::Special("the link's target is too long")
                    } else {
                        Kind::Symlink(t)
                    }
                } else {
                    kind
                };
                sink.entry(&raw, kind, meta, size, &mut f)?;
            }
            kind => sink.entry(&raw, kind, meta, 0, &mut io::empty())?,
        }
    }
    Ok(())
}

/// Extracts into the open folder `root`, which callers show as `root_path`.
fn run(
    archive: &Path,
    root: OwnedFd,
    root_path: PathBuf,
    options: &ExtractOptions,
    on_conflict: &mut dyn FnMut(&Path) -> Conflict,
    progress: &mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
) -> Result<Summary, Error> {
    let file = File::open(archive)?;
    let size = file.metadata()?.len();
    let format = sniff(&file, archive)?;
    let pos = Rc::new(Cell::new(0));
    let input = Counting {
        inner: file,
        pos: pos.clone(),
    };
    let mut sink = Sink {
        root,
        root_path,
        umask: sys::umask(),
        limit: options.limits.output_limit(size),
        max_entries: options.limits.max_entries,
        on_conflict,
        progress,
        pos,
        total: size,
        summary: Summary::default(),
        seen: 0,
        files: HashMap::new(),
        placed: HashSet::new(),
        dirs: HashMap::new(),
        redirects: HashMap::new(),
        skipped_dirs: HashSet::new(),
        cache: None,
        warned_bits: false,
        buf: Vec::new(),
    };
    match format {
        Format::Zip => extract_zip(BufReader::with_capacity(CHUNK, input), &mut sink)?,
        f => extract_tar(tar_stream(f, input)?, &mut sink)?,
    }
    sink.finish()
}

/// Extract here (TRD CTX-4, OPS-21): extracts `archive` into the existing folder `target`.
/// Name conflicts with items already there go to `on_conflict` (OPS-4); entries that would
/// leave the folder, devices, FIFOs and similar are skipped and listed in the summary. On
/// error or cancel the entry being written is removed; entries already complete stay.
pub fn extract(
    archive: &Path,
    target: &Path,
    options: &ExtractOptions,
    on_conflict: &mut dyn FnMut(&Path) -> Conflict,
    progress: &mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
) -> Result<Summary, Error> {
    let root = sys::open_dir(target)?;
    let mut s = run(
        archive,
        root,
        target.to_path_buf(),
        options,
        on_conflict,
        progress,
    )?;
    s.output = Some(target.to_path_buf());
    Ok(s)
}

/// A temporary folder removed with its contents unless kept.
struct TempDir<'a> {
    dir: BorrowedFd<'a>,
    name: Option<CString>,
}

impl Drop for TempDir<'_> {
    fn drop(&mut self) {
        if let Some(n) = self.name.take()
            && let Err(e) = sys::remove_tree(self.dir, &n)
        {
            log::warn!(
                "could not remove the temporary folder {}: {e}",
                n.to_string_lossy()
            );
        }
    }
}

/// Settles the name of the new folder: `Ok(None)` when the caller answered Skip.
fn settle_name(
    pfd: BorrowedFd<'_>,
    parent: &Path,
    name: Vec<u8>,
    summary: &mut Summary,
    on_conflict: &mut dyn FnMut(&Path) -> Conflict,
) -> Result<Option<Vec<u8>>, Error> {
    match sys::lstat_at(pfd, &sys::cstr(&name)?) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Some(name)),
        Err(e) => Err(e.into()),
        Ok(_) => {
            let shown = parent.join(OsStr::from_bytes(&name));
            match on_conflict(&shown) {
                Conflict::Skip => {
                    summary.skip(&shown, "an item with this name exists");
                    Ok(None)
                }
                Conflict::Cancel => Err(Error::Cancelled),
                Conflict::Replace | Conflict::KeepBoth => {
                    let free = free_name(pfd, &name)?;
                    summary.warn(
                        &shown,
                        format!(
                            "an item with this name exists; extracted to {}",
                            String::from_utf8_lossy(&free)
                        ),
                    );
                    Ok(Some(free))
                }
            }
        }
    }
}

/// Extract to "name/" (TRD CTX-4, OPS-21): extracts into a new folder `name` inside
/// `parent`. The work happens in a hidden temporary folder that is renamed into place when
/// complete and removed on error or cancel, so nothing half-extracted is left. If `name`
/// exists, `on_conflict` decides: Skip or Cancel stops, Replace and Keep both pick
/// `name (2)` (a folder is never replaced). The summary's `output` is the folder made.
pub fn extract_to_new_folder(
    archive: &Path,
    parent: &Path,
    name: &OsStr,
    options: &ExtractOptions,
    on_conflict: &mut dyn FnMut(&Path) -> Conflict,
    progress: &mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
) -> Result<Summary, Error> {
    let nb = name.as_bytes();
    if nb.is_empty() || nb.contains(&b'/') || nb.contains(&0) || nb == b"." || nb == b".." {
        return Err(Error::InvalidInput(format!(
            "{} is not a valid folder name",
            name.to_string_lossy()
        )));
    }
    let pfd = sys::open_dir(parent)?;
    let mut early = Summary::default();
    let Some(mut final_name) =
        settle_name(pfd.as_fd(), parent, nb.to_vec(), &mut early, on_conflict)?
    else {
        return Ok(early);
    };
    let tmp = loop {
        let t = sys::temp_name();
        match rustix::fs::mkdirat(&pfd, t.as_c_str(), Mode::from_raw_mode(0o700)) {
            Ok(()) => break t,
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    };
    let mut guard = TempDir {
        dir: pfd.as_fd(),
        name: Some(tmp.clone()),
    };
    let root = sys::open_dir_at(pfd.as_fd(), &tmp)?;
    let root_path = parent.join(OsStr::from_bytes(&final_name));
    let mut summary = run(
        archive,
        root.try_clone()?,
        root_path,
        options,
        on_conflict,
        progress,
    )?;
    summary.skipped.extend(early.skipped);
    summary.warnings.extend(early.warnings);
    rustix::fs::fchmod(&root, Mode::from_raw_mode(0o777 & !sys::umask()))?;
    drop(root);
    loop {
        match sys::rename_noreplace(pfd.as_fd(), &tmp, pfd.as_fd(), &sys::cstr(&final_name)?) {
            Ok(()) => {
                guard.name = None;
                summary.output = Some(parent.join(OsStr::from_bytes(&final_name)));
                return Ok(summary);
            }
            // The name was taken while extracting: ask again.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                match settle_name(pfd.as_fd(), parent, final_name, &mut summary, on_conflict)? {
                    Some(n) => final_name = n,
                    None => return Ok(summary),
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// When every entry that would be extracted lies inside one folder, returns that folder's
/// name, so "Extract here" does not spill files into the current folder (TRD CTX-4).
/// `None` when entries sit at the top level or in several folders, or there are none.
/// Entries that extraction would skip (unsafe paths, devices) are ignored. Reading a
/// compressed tar means decompressing it, so this reports progress and can be cancelled.
pub fn top_level_folder(
    archive: &Path,
    progress: &mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
) -> Result<Option<OsString>, Error> {
    let file = File::open(archive)?;
    let size = file.metadata()?.len();
    let format = sniff(&file, archive)?;
    let pos = Rc::new(Cell::new(0));
    let input = Counting {
        inner: file,
        pos: pos.clone(),
    };
    let mut top: Option<Vec<u8>> = None;
    let mut entries = 0u64;
    // Ok(false) means "not a single folder".
    let mut visit = |raw: &[u8], kind: &Kind| -> Result<bool, Error> {
        entries += 1;
        progress(&Progress {
            current: Path::new(OsStr::from_bytes(raw)),
            entries,
            read: pos.get(),
            total: size,
            written: 0,
        })
        .map_err(|_| Error::Cancelled)?;
        if matches!(kind, Kind::Special(_)) {
            return Ok(true);
        }
        let Ok(clean) = clean_entry_path(raw) else {
            return Ok(true);
        };
        if clean.is_empty() {
            return Ok(true);
        }
        let first = clean.split(|&b| b == b'/').next().unwrap_or(&[]);
        if first.len() == clean.len() && !matches!(kind, Kind::Dir) {
            return Ok(false); // something other than a folder at the top
        }
        match &top {
            None => top = Some(first.to_vec()),
            Some(t) if t.as_slice() != first => return Ok(false),
            Some(_) => {}
        }
        Ok(true)
    };
    match format {
        Format::Zip => {
            let zip =
                zip::ZipArchive::new(BufReader::with_capacity(CHUNK, input)).map_err(zip_error)?;
            for i in 0..zip.len() {
                let d = zip.by_index_data(i).map_err(zip_error)?;
                let (raw, kind, _, _) = zip_entry_info(&d);
                if !visit(&raw, &kind)? {
                    return Ok(None);
                }
            }
        }
        f => {
            let mut ar = tar::Archive::new(tar_stream(f, input)?);
            for e in ar.entries().map_err(read_error)? {
                let e = e.map_err(read_error)?;
                let raw = e.path_bytes().into_owned();
                if let Some(kind) = tar_kind(&e, &raw)
                    && !visit(&raw, &kind)?
                {
                    return Ok(None);
                }
            }
        }
    }
    Ok(top.map(OsString::from_vec))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestors_longest_first() {
        let v: Vec<&[u8]> = ancestors(b"a/b/c").collect();
        assert_eq!(v, vec![&b"a/b/c"[..], b"a/b", b"a"]);
        assert_eq!(ancestors(b"x").count(), 1);
    }
}
