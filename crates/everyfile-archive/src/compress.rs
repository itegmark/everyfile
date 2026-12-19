//! Compression (TRD OPS-18): zip with deflate, tar.zst and tar.gz from a list of files and
//! folders. Folders are walked through open handles and links are never followed: a link
//! is stored as a link (in zip where the target is valid UTF-8, else skipped with a note).
//! FIFOs, sockets and device nodes are skipped (OPS-9). The archive is written under a
//! hidden temporary name in the destination folder and renamed into place when complete;
//! an existing item is never replaced (OPS-6).

use std::collections::HashSet;
use std::ffi::{CStr, OsStr};
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use rustix::fs::{FileType, Mode, Stat};
use rustix::io::Errno;

use crate::names::{CompressFormat, keep_both_name, path_from_bytes};
use crate::sys::{self, Temp};
use crate::{Cancelled, Error, Progress, Summary};

/// How often, in bytes read, progress is reported and cancel checked.
const REPORT_EVERY: u64 = 1 << 20;

/// What became of one item.
enum Outcome {
    Done,
    Warned(String),
    Skipped(String),
}

/// An archive being written.
trait Out {
    fn dir(&mut self, name: &[u8], st: &Stat) -> Result<Outcome, Error>;
    fn file(&mut self, name: &[u8], st: &Stat, data: &mut dyn Read) -> Result<Outcome, Error>;
    fn symlink(&mut self, name: &[u8], st: &Stat, target: &[u8]) -> Result<Outcome, Error>;
    fn finish(self: Box<Self>) -> Result<File, Error>;
}

/// A compressor around the temporary file that can be completed.
trait Stream: Write {
    fn complete(self) -> io::Result<File>;
}

impl Stream for flate2::write::GzEncoder<BufWriter<File>> {
    fn complete(self) -> io::Result<File> {
        self.finish()?.into_inner().map_err(|e| e.into_error())
    }
}

impl Stream for zstd::stream::write::Encoder<'static, BufWriter<File>> {
    fn complete(self) -> io::Result<File> {
        self.finish()?.into_inner().map_err(|e| e.into_error())
    }
}

struct TarOut<W: Stream> {
    b: tar::Builder<W>,
}

fn tar_header(st: &Stat, ty: tar::EntryType, size: u64) -> tar::Header {
    let mut h = tar::Header::new_gnu();
    h.set_entry_type(ty);
    // Permission bits and the sticky bit; setuid and setgid are dropped (TRD OPS-8).
    h.set_mode(st.st_mode & 0o1777);
    h.set_uid(u64::from(st.st_uid));
    h.set_gid(u64::from(st.st_gid));
    h.set_mtime(st.st_mtime.max(0) as u64);
    h.set_size(size);
    h
}

impl<W: Stream> Out for TarOut<W> {
    fn dir(&mut self, name: &[u8], st: &Stat) -> Result<Outcome, Error> {
        let mut h = tar_header(st, tar::EntryType::Directory, 0);
        self.b
            .append_data(&mut h, Path::new(OsStr::from_bytes(name)), io::empty())?;
        Ok(Outcome::Done)
    }

    fn file(&mut self, name: &[u8], st: &Stat, data: &mut dyn Read) -> Result<Outcome, Error> {
        let mut h = tar_header(st, tar::EntryType::Regular, st.st_size.max(0) as u64);
        self.b
            .append_data(&mut h, Path::new(OsStr::from_bytes(name)), data)?;
        Ok(Outcome::Done)
    }

    fn symlink(&mut self, name: &[u8], st: &Stat, target: &[u8]) -> Result<Outcome, Error> {
        let mut h = tar_header(st, tar::EntryType::Symlink, 0);
        self.b.append_link(
            &mut h,
            Path::new(OsStr::from_bytes(name)),
            Path::new(OsStr::from_bytes(target)),
        )?;
        Ok(Outcome::Done)
    }

    fn finish(self: Box<Self>) -> Result<File, Error> {
        Ok(self.b.into_inner()?.complete()?)
    }
}

struct ZipOut {
    w: zip::ZipWriter<BufWriter<File>>,
}

fn zip_error(e: zip::result::ZipError) -> Error {
    match e {
        zip::result::ZipError::Io(e) => Error::Io(e),
        e => Error::Io(io::Error::other(e.to_string())),
    }
}

/// Zip names are text: a name that is not valid UTF-8 is stored with replacement
/// characters, and the summary says so.
fn zip_name(name: &[u8]) -> (String, Option<String>) {
    match std::str::from_utf8(name) {
        Ok(s) => (s.to_owned(), None),
        Err(_) => {
            let s = String::from_utf8_lossy(name).into_owned();
            let why = format!("the name is not valid UTF-8; stored in the zip as {s}");
            (s, Some(why))
        }
    }
}

/// A Unix time as a zip (DOS) timestamp in local time; out-of-range times give 1980-01-01.
fn dos_time(t: i64) -> zip::DateTime {
    use chrono::{Datelike, TimeZone, Timelike};
    chrono::Local
        .timestamp_opt(t, 0)
        .single()
        .and_then(|d| {
            zip::DateTime::from_date_and_time(
                u16::try_from(d.year()).ok()?,
                d.month() as u8,
                d.day() as u8,
                d.hour() as u8,
                d.minute() as u8,
                d.second() as u8,
            )
            .ok()
        })
        .unwrap_or_default()
}

fn zip_options(st: &Stat, size: u64) -> zip::write::FullFileOptions<'static, 'static> {
    let mut o = zip::write::FullFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .unix_permissions(st.st_mode & 0o777)
        .last_modified_time(dos_time(st.st_mtime))
        .large_file(size >= 0xFFFF_FFFF);
    // The extended timestamp keeps the exact time in UTC, which DOS time cannot.
    if let Ok(t) = u32::try_from(st.st_mtime) {
        let mut payload = vec![1u8];
        payload.extend_from_slice(&t.to_le_bytes());
        let _ = o.add_extra_field(0x5455, payload, false);
    }
    o
}

impl Out for ZipOut {
    fn dir(&mut self, name: &[u8], st: &Stat) -> Result<Outcome, Error> {
        let (n, why) = zip_name(name);
        self.w
            .add_directory(n, zip_options(st, 0))
            .map_err(zip_error)?;
        Ok(why.map_or(Outcome::Done, Outcome::Warned))
    }

    fn file(&mut self, name: &[u8], st: &Stat, data: &mut dyn Read) -> Result<Outcome, Error> {
        let (n, why) = zip_name(name);
        self.w
            .start_file(n, zip_options(st, st.st_size.max(0) as u64))
            .map_err(zip_error)?;
        io::copy(data, &mut self.w)?;
        Ok(why.map_or(Outcome::Done, Outcome::Warned))
    }

    fn symlink(&mut self, name: &[u8], st: &Stat, target: &[u8]) -> Result<Outcome, Error> {
        let Ok(t) = std::str::from_utf8(target) else {
            return Ok(Outcome::Skipped(
                "zip stores link targets as text and this one is not valid UTF-8".into(),
            ));
        };
        let (n, why) = zip_name(name);
        self.w
            .add_symlink(n, t, zip_options(st, 0))
            .map_err(zip_error)?;
        Ok(why.map_or(Outcome::Done, Outcome::Warned))
    }

    fn finish(self: Box<Self>) -> Result<File, Error> {
        self.w
            .finish()
            .map_err(zip_error)?
            .into_inner()
            .map_err(|e| Error::Io(e.into_error()))
    }
}

/// Walks the sources and feeds the archive.
struct Walker<'a> {
    progress: &'a mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
    summary: Summary,
    read: u64,
    total: u64,
    unreported: u64,
    /// The temporary archive itself, never archived into itself.
    own: (u64, u64),
    cancelled: bool,
}

impl Walker<'_> {
    fn report(&mut self, current: &Path) -> Result<(), Cancelled> {
        self.unreported = 0;
        (self.progress)(&Progress {
            current,
            entries: self.summary.entries,
            read: self.read,
            total: self.total,
            written: self.summary.bytes,
        })
    }

    fn outcome(&mut self, shown: &Path, o: Outcome) {
        match o {
            Outcome::Done => self.summary.entries += 1,
            Outcome::Warned(w) => {
                self.summary.entries += 1;
                self.summary.warn(shown, w);
            }
            Outcome::Skipped(s) => self.summary.skip(shown, s),
        }
    }

    fn walk(
        &mut self,
        out: &mut dyn Out,
        dir: BorrowedFd<'_>,
        name: &CStr,
        arc: Vec<u8>,
    ) -> Result<(), Error> {
        let shown = path_from_bytes(&arc);
        let st = match sys::lstat_at(dir, name) {
            Ok(st) => st,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                self.summary.skip(&shown, "it vanished before it was read");
                return Ok(());
            }
            Err(e) => return Err(e.into()),
        };
        if (st.st_dev, st.st_ino) == self.own {
            return Ok(());
        }
        self.report(&shown)?;
        let unreadable =
            |e: &io::Error| sys::errno_is(e, Errno::ACCESS) || sys::errno_is(e, Errno::PERM);
        match sys::file_type(&st) {
            FileType::Directory => {
                let fd = match sys::open_dir_at(dir, name) {
                    Ok(fd) => fd,
                    Err(e) if unreadable(&e) => {
                        self.summary
                            .skip(&shown, format!("it could not be read: {e}"));
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                };
                let o = out.dir(&arc, &st)?;
                self.outcome(&shown, o);
                for n in sys::read_names(fd.as_fd())? {
                    let mut child = arc.clone();
                    child.push(b'/');
                    child.extend_from_slice(n.to_bytes());
                    self.walk(out, fd.as_fd(), &n, child)?;
                }
            }
            FileType::RegularFile => {
                let file = match sys::open_file_at(dir, name) {
                    Ok(f) => f,
                    Err(e) if unreadable(&e) => {
                        self.summary
                            .skip(&shown, format!("it could not be read: {e}"));
                        return Ok(());
                    }
                    Err(e) => return Err(e.into()),
                };
                let now = rustix::fs::fstat(&file)?;
                if sys::file_type(&now) != FileType::RegularFile
                    || (now.st_dev, now.st_ino) != (st.st_dev, st.st_ino)
                {
                    self.summary
                        .skip(&shown, "it was replaced while the archive was written");
                    return Ok(());
                }
                let mut feed = Feed {
                    w: self,
                    file,
                    remaining: st.st_size.max(0) as u64,
                    short: false,
                    current: &shown,
                };
                let r = out.file(&arc, &st, &mut feed);
                let short = feed.short;
                let mut file = feed.file;
                if self.cancelled {
                    return Err(Error::Cancelled);
                }
                let o = r?;
                let grew = file.read(&mut [0u8; 1]).is_ok_and(|n| n > 0);
                self.outcome(&shown, o);
                if short || grew {
                    self.summary.warn(
                        &shown,
                        "it changed while it was read; the archive holds its size from the start",
                    );
                }
            }
            FileType::Symlink => {
                let target = rustix::fs::readlinkat(dir, name, Vec::new())?;
                let o = out.symlink(&arc, &st, target.as_bytes())?;
                self.outcome(&shown, o);
            }
            _ => self
                .summary
                .skip(&shown, "FIFOs, sockets and device nodes are not archived"),
        }
        Ok(())
    }
}

/// A source file's data, exactly as many bytes as its size when the walk saw it: a file
/// that shrinks is padded with zeros and one that grows is cut, so the archive's headers
/// stay true. Reports progress and stops on cancel.
struct Feed<'w, 'a> {
    w: &'w mut Walker<'a>,
    file: File,
    remaining: u64,
    short: bool,
    current: &'w Path,
}

impl Read for Feed<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.remaining == 0 || buf.is_empty() {
            return Ok(0);
        }
        let want = buf
            .len()
            .min(self.remaining.min(usize::MAX as u64) as usize);
        let n = if self.short {
            0
        } else {
            loop {
                match self.file.read(&mut buf[..want]) {
                    Ok(n) => break n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(e),
                }
            }
        };
        let n = if n == 0 {
            self.short = true;
            buf[..want].fill(0);
            want
        } else {
            n
        };
        self.remaining -= n as u64;
        self.w.read = self.w.read.saturating_add(n as u64);
        self.w.summary.bytes = self.w.summary.bytes.saturating_add(n as u64);
        self.w.unreported += n as u64;
        if (self.w.unreported >= REPORT_EVERY || self.remaining == 0)
            && self.w.report(self.current).is_err()
        {
            self.w.cancelled = true;
            return Err(io::Error::other("cancelled"));
        }
        Ok(n)
    }
}

/// Bytes in regular files under the item, for the progress total. Best effort.
fn count(dir: BorrowedFd<'_>, name: &CStr, own: (u64, u64)) -> u64 {
    let Ok(st) = sys::lstat_at(dir, name) else {
        return 0;
    };
    if (st.st_dev, st.st_ino) == own {
        return 0;
    }
    match sys::file_type(&st) {
        FileType::RegularFile => st.st_size.max(0) as u64,
        FileType::Directory => {
            let Ok(fd) = sys::open_dir_at(dir, name) else {
                return 0;
            };
            sys::read_names(fd.as_fd())
                .unwrap_or_default()
                .iter()
                .map(|n| count(fd.as_fd(), n, own))
                .fold(0u64, u64::saturating_add)
        }
        _ => 0,
    }
}

fn parent_of(p: &Path) -> &Path {
    match p.parent() {
        Some(q) if !q.as_os_str().is_empty() => q,
        _ => Path::new("."),
    }
}

/// Compresses `items` (files and folders, recursively) into a new archive at `dest`
/// (TRD OPS-18). Each item is stored under its own name; folders keep their structure,
/// empty folders included; links are stored as links, never followed. Permission bits
/// (without setuid and setgid) and modification times are kept. The archive is written to
/// a temporary file next to `dest` and renamed into place only when complete; if `dest`
/// exists, before or by the end, nothing is replaced and the error is
/// [`Error::AlreadyExists`]. On error or cancel the temporary file is removed.
pub fn compress(
    items: &[PathBuf],
    dest: &Path,
    format: CompressFormat,
    progress: &mut dyn FnMut(&Progress<'_>) -> Result<(), Cancelled>,
) -> Result<Summary, Error> {
    if items.is_empty() {
        return Err(Error::InvalidInput("nothing to compress".into()));
    }
    let Some(dest_name) = dest.file_name() else {
        return Err(Error::InvalidInput(format!(
            "{} is not a file name",
            dest.display()
        )));
    };
    let dest_name = sys::cstr(dest_name.as_bytes())?;
    let pfd = sys::open_dir(parent_of(dest))?;
    match sys::lstat_at(pfd.as_fd(), &dest_name) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
        Ok(_) => return Err(Error::AlreadyExists(dest.to_path_buf())),
    }
    let (mut temp, file) = Temp::file(pfd.as_fd())?;
    let own_st = rustix::fs::fstat(&file)?;
    let own = (own_st.st_dev, own_st.st_ino);

    // Open every item's folder first, and count the bytes for progress.
    let mut sources = Vec::new();
    let mut summary = Summary::default();
    let mut total = 0u64;
    let mut used: HashSet<Vec<u8>> = HashSet::new();
    for item in items {
        let Some(name) = item.file_name() else {
            summary.skip(item, "it has no name to store");
            continue;
        };
        let dir = sys::open_dir(parent_of(item))?;
        let cname = sys::cstr(name.as_bytes())?;
        total = total.saturating_add(count(dir.as_fd(), &cname, own));
        let mut arc = name.as_bytes().to_vec();
        let mut n = 2;
        while used.contains(&arc) {
            arc = keep_both_name(name, n).as_bytes().to_vec();
            n += 1;
        }
        if arc != name.as_bytes() {
            summary.warn(
                item,
                format!(
                    "another item has the same name; stored as {}",
                    String::from_utf8_lossy(&arc)
                ),
            );
        }
        used.insert(arc.clone());
        sources.push((dir, cname, arc));
    }

    let buffered = BufWriter::with_capacity(1 << 20, file);
    let mut out: Box<dyn Out> = match format {
        CompressFormat::Zip => Box::new(ZipOut {
            w: zip::ZipWriter::new(buffered),
        }),
        CompressFormat::TarGz => Box::new(TarOut {
            b: tar::Builder::new(flate2::write::GzEncoder::new(
                buffered,
                flate2::Compression::default(),
            )),
        }),
        CompressFormat::TarZst => Box::new(TarOut {
            b: tar::Builder::new(zstd::stream::write::Encoder::new(buffered, 3)?),
        }),
    };
    let mut walker = Walker {
        progress,
        summary,
        read: 0,
        total,
        unreported: 0,
        own,
        cancelled: false,
    };
    for (dir, cname, arc) in sources {
        walker.walk(out.as_mut(), dir.as_fd(), &cname, arc)?;
    }
    let file = out.finish()?;
    rustix::fs::fchmod(&file, Mode::from_raw_mode(0o666 & !sys::umask()))?;
    drop(file);
    match temp.place(&dest_name, false) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(Error::AlreadyExists(dest.to_path_buf()));
        }
        Err(e) => return Err(e.into()),
    }
    let mut summary = walker.summary;
    summary.output = Some(dest.to_path_buf());
    Ok(summary)
}
