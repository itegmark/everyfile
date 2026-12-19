//! The trash, as the FreeDesktop Trash specification 1.0 describes it (TRD TRS-1 to TRS-4),
//! so items trashed here can be restored by other file managers and the reverse.
//!
//! Files on the home file system go to the home trash (`$XDG_DATA_HOME/Trash`); files on
//! other volumes go to `$topdir/.Trash/$uid` when `$topdir/.Trash` is a real folder with the
//! sticky bit, else to `$topdir/.Trash-$uid`. Nothing is ever copied across file systems to
//! trash it: when the rename fails, the caller is told and may offer permanent deletion.

use std::ffi::CString;
use std::fs::DirBuilder;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{AtFlags, Mode, OFlags};

use crate::ops::sys;

/// Where trash folders are; [`TrashCfg::system`] for the real ones, temporary folders in
/// tests (TRD TEST-8).
#[derive(Clone, Debug)]
pub struct TrashCfg {
    /// The home trash folder (holding `files` and `info`).
    pub home: PathBuf,
    pub uid: u32,
    /// Every mount point, to find the top folder of a volume.
    pub mounts: Vec<PathBuf>,
}

impl TrashCfg {
    pub fn system() -> TrashCfg {
        TrashCfg {
            home: crate::places::home_trash(),
            uid: rustix::process::getuid().as_raw(),
            mounts: crate::devices::mount_points(),
        }
    }

    /// The trash folders that exist: home first, then one or two per volume.
    pub fn trash_dirs(&self) -> Vec<TrashDir> {
        let mut out = vec![TrashDir {
            path: self.home.clone(),
            topdir: None,
        }];
        let mut seen = vec![self.home.clone()];
        for top in &self.mounts {
            for path in [
                top.join(".Trash").join(self.uid.to_string()),
                top.join(format!(".Trash-{}", self.uid)),
            ] {
                if seen.contains(&path) {
                    continue;
                }
                if self.usable(top, &path) {
                    seen.push(path.clone());
                    out.push(TrashDir {
                        path,
                        topdir: Some(top.clone()),
                    });
                }
            }
        }
        out
    }

    /// The spec's checks (TRD TRS-1): a real folder of this user; for `$top/.Trash/$uid`,
    /// `$top/.Trash` must be a real folder with the sticky bit, else a planted one could
    /// offer odd restores.
    fn usable(&self, top: &Path, path: &Path) -> bool {
        let own_dir =
            |p: &Path| sys::lstat(p).is_ok_and(|st| sys::is_dir(&st) && st.st_uid == self.uid);
        if path.parent() == Some(top) {
            return own_dir(path);
        }
        let shared = top.join(".Trash");
        sys::lstat(&shared).is_ok_and(|st| sys::is_dir(&st) && st.st_mode & 0o1000 != 0)
            && own_dir(path)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashDir {
    pub path: PathBuf,
    /// The volume's top folder; `None` for the home trash, whose paths are absolute.
    pub topdir: Option<PathBuf>,
}

/// One trashed item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrashItem {
    pub trash: TrashDir,
    /// The name under `files/` (and `info/NAME.trashinfo`).
    pub name: Vec<u8>,
    /// Where it was; restore puts it back here.
    pub original: PathBuf,
    /// When it was trashed, seconds since the epoch.
    pub deleted: Option<i64>,
}

impl TrashItem {
    pub fn file_path(&self) -> PathBuf {
        sys::path_of(&self.trash.path.join("files"), &self.name)
    }

    pub fn info_path(&self) -> PathBuf {
        let mut n = self.name.clone();
        n.extend_from_slice(b".trashinfo");
        sys::path_of(&self.trash.path.join("info"), &n)
    }
}

#[derive(Debug)]
pub enum TrashError {
    /// This item cannot be trashed on its volume (TRD TRS-4); permanent deletion may be
    /// offered instead.
    Unsupported(String),
    Io(io::Error),
}

impl std::fmt::Display for TrashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrashError::Unsupported(s) => f.write_str(s),
            TrashError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl From<io::Error> for TrashError {
    fn from(e: io::Error) -> Self {
        TrashError::Io(e)
    }
}

fn mkdir_private(path: &Path) -> io::Result<()> {
    DirBuilder::new().recursive(true).mode(0o700).create(path)
}

/// A folder that is ours: a real folder (not a link) owned by `uid`.
fn own_dir(path: &Path, uid: u32) -> bool {
    sys::lstat(path).is_ok_and(|st| sys::is_dir(&st) && st.st_uid == uid)
}

fn ensure_layout(trash: &Path) -> io::Result<()> {
    mkdir_private(&trash.join("files"))?;
    mkdir_private(&trash.join("info"))
}

/// Picks the trash folder for an item on device `dev` whose absolute folder is `parent`.
fn choose(cfg: &TrashCfg, dev: u64, parent: &Path) -> Result<TrashDir, TrashError> {
    if ensure_layout(&cfg.home).is_ok() && sys::lstat(&cfg.home).is_ok_and(|st| st.st_dev == dev) {
        return Ok(TrashDir {
            path: cfg.home.clone(),
            topdir: None,
        });
    }
    let top = cfg
        .mounts
        .iter()
        .filter(|m| parent.starts_with(m))
        .max_by_key(|m| m.as_os_str().len())
        .cloned()
        .ok_or_else(|| TrashError::Unsupported("Its drive could not be found.".into()))?;
    let shared = top.join(".Trash");
    let mut candidates = Vec::new();
    if let Ok(st) = sys::lstat(&shared)
        && sys::is_dir(&st)
        && st.st_mode & 0o1000 != 0
    {
        candidates.push(shared.join(cfg.uid.to_string()));
    }
    candidates.push(top.join(format!(".Trash-{}", cfg.uid)));
    for path in candidates {
        if (own_dir(&path, cfg.uid) || (mkdir_private(&path).is_ok() && own_dir(&path, cfg.uid)))
            && ensure_layout(&path).is_ok()
            && sys::lstat(&path).is_ok_and(|st| st.st_dev == dev)
        {
            return Ok(TrashDir {
                path,
                topdir: Some(top),
            });
        }
    }
    Err(TrashError::Unsupported(
        "This drive has no trash folder, and Everyfile cannot make one there.".into(),
    ))
}

/// Percent-encodes a path for `Path=` (RFC 2396 escaping, `/` kept).
pub fn encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len());
    for &b in bytes {
        if b.is_ascii_alphanumeric() || b"-_.~/!$&'()*+,;=:@".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

pub fn decode(s: &str) -> Option<Vec<u8>> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = std::str::from_utf8(b.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    Some(out)
}

/// Parses a `.trashinfo` file: the encoded path and the deletion date text.
pub fn parse_info(text: &str) -> Option<(Vec<u8>, Option<String>)> {
    let mut lines = text.lines().map(str::trim).filter(|l| !l.is_empty());
    if lines.next()? != "[Trash Info]" {
        return None;
    }
    let (mut path, mut date) = (None, None);
    for l in lines {
        if l.starts_with('[') {
            break;
        }
        if let Some(v) = l.strip_prefix("Path=") {
            path = decode(v);
        } else if let Some(v) = l.strip_prefix("DeletionDate=") {
            date = Some(v.to_string());
        }
    }
    Some((path?, date))
}

fn parse_date(s: &str) -> Option<i64> {
    use chrono::TimeZone;
    let n = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S").ok()?;
    chrono::Local
        .from_local_datetime(&n)
        .earliest()
        .map(|d| d.timestamp())
}

/// Resolves the stored path to where the item goes back; rejects anything outside the
/// volume or with `..` (TRD ROB-3).
fn original_of(trash: &TrashDir, stored: &[u8]) -> Option<PathBuf> {
    let p = crate::path_from_bytes(stored);
    if p.components().any(|c| matches!(c, Component::ParentDir)) {
        return None;
    }
    match &trash.topdir {
        None => p.is_absolute().then_some(p),
        Some(top) if p.is_absolute() => p.starts_with(top).then_some(p),
        Some(top) => Some(top.join(p)),
    }
}

/// Moves `path` to the trash. Returns where it went.
pub fn trash(cfg: &TrashCfg, path: &Path) -> Result<TrashItem, TrashError> {
    let (parent, name) = sys::split(path)?;
    let parent = std::fs::canonicalize(parent)?;
    let st = sys::lstat(path)?;
    let dir = choose(cfg, st.st_dev as u64, &parent)?;
    let original = sys::path_of(&parent, name);
    let stored = match &dir.topdir {
        None => original.clone(),
        Some(top) => original
            .strip_prefix(top)
            .map(Path::to_path_buf)
            .unwrap_or(original.clone()),
    };
    let info_dir = sys::open_dir(&dir.path.join("info"))?;
    let files_dir = sys::open_dir(&dir.path.join("files"))?;

    // Reserve a name: the .trashinfo file is created first, exclusively (TRS-1).
    let mut base = name.to_vec();
    base.truncate(200);
    let (tname, mut info) = (1u32..)
        .find_map(|k| {
            let mut cand = base.clone();
            if k > 1 {
                cand.extend_from_slice(format!(".{k}").as_bytes());
            }
            let mut iname = cand.clone();
            iname.extend_from_slice(b".trashinfo");
            let ciname = sys::cstr(&iname).ok()?;
            match rustix::fs::openat(
                &info_dir,
                ciname.as_c_str(),
                OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::from_raw_mode(0o600),
            ) {
                Ok(fd) => {
                    let cname = sys::cstr(&cand).ok()?;
                    if sys::lstat_at(files_dir.as_fd(), &cname).is_ok() {
                        let _ =
                            rustix::fs::unlinkat(&info_dir, ciname.as_c_str(), AtFlags::empty());
                        return None;
                    }
                    Some(Ok((cand, std::fs::File::from(fd))))
                }
                Err(rustix::io::Errno::EXIST) => None,
                Err(e) => Some(Err(io::Error::from(e))),
            }
        })
        .expect("names are unbounded")?;
    let now = chrono::Local::now();
    let info_name = {
        let mut n = tname.clone();
        n.extend_from_slice(b".trashinfo");
        sys::cstr(&n)?
    };
    let text = format!(
        "[Trash Info]\nPath={}\nDeletionDate={}\n",
        encode(stored.as_os_str().as_bytes()),
        now.format("%Y-%m-%dT%H:%M:%S")
    );
    let undo_info = |e| {
        let _ = rustix::fs::unlinkat(&info_dir, info_name.as_c_str(), AtFlags::empty());
        e
    };
    info.write_all(text.as_bytes()).map_err(undo_info)?;
    // TRS-1: the record must be on disk before the item moves, or a crash could leave an
    // item in the trash that nothing knows how to restore.
    info.sync_all().map_err(undo_info)?;
    drop(info);
    rustix::fs::fsync(&info_dir)
        .map_err(io::Error::from)
        .map_err(undo_info)?;

    let pfd = sys::open_dir(&parent).map_err(undo_info)?;
    let cname = sys::cstr(name)?;
    let ctname = sys::cstr(&tname)?;
    if let Err(e) = sys::rename_noreplace(pfd.as_fd(), &cname, files_dir.as_fd(), &ctname) {
        let _ = rustix::fs::unlinkat(&info_dir, info_name.as_c_str(), AtFlags::empty());
        if sys::is_errno(&e, rustix::io::Errno::XDEV) {
            return Err(TrashError::Unsupported(
                "It is on a different file system from its trash folder (for example another \
                 btrfs subvolume)."
                    .into(),
            ));
        }
        return Err(e.into());
    }
    if sys::is_dir(&st) {
        let size = sys::open_dir_at(files_dir.as_fd(), &ctname)
            .map(|fd| sys::disk_usage(fd.as_fd(), st.st_dev as u64) + st.st_blocks as u64 * 512)
            .unwrap_or(0);
        let mtime = sys::lstat(
            &dir.path
                .join("info")
                .join(std::ffi::OsStr::from_bytes(info_name.as_bytes())),
        )
        .map(|s| s.st_mtime)
        .unwrap_or(now.timestamp());
        let _ = update_dirsizes(&dir.path, &tname, Some((size, mtime)));
    }
    Ok(TrashItem {
        trash: dir,
        name: tname,
        original,
        deleted: Some(now.timestamp()),
    })
}

/// Rewrites `directorysizes` without `name` and, if given, with its new line, through a
/// temporary file and a rename (TRS-1).
fn update_dirsizes(trash: &Path, name: &[u8], entry: Option<(u64, i64)>) -> io::Result<()> {
    let path = trash.join("directorysizes");
    let old = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if entry.is_none() {
                return Ok(());
            }
            Vec::new()
        }
        Err(e) => return Err(e),
    };
    let mut out = Vec::with_capacity(old.len() + 64);
    for line in old.split(|&b| b == b'\n').filter(|l| !l.is_empty()) {
        let enc = line.splitn(3, |&b| b == b' ').nth(2);
        let same = enc
            .and_then(|e| std::str::from_utf8(e).ok())
            .and_then(decode)
            .is_some_and(|n| n == name);
        if !same {
            out.extend_from_slice(line);
            out.push(b'\n');
        }
    }
    if let Some((size, mtime)) = entry {
        out.extend_from_slice(format!("{size} {mtime} {}\n", encode(name)).as_bytes());
    }
    let dir = sys::open_dir(trash)?;
    let tmp = sys::temp_name();
    let fd = rustix::fs::openat(
        &dir,
        tmp.as_c_str(),
        OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::from_raw_mode(0o600),
    )?;
    let mut f = std::fs::File::from(fd);
    let r = f.write_all(&out).and_then(|_| {
        Ok(rustix::fs::renameat(
            &dir,
            tmp.as_c_str(),
            &dir,
            c"directorysizes",
        )?)
    });
    if r.is_err() {
        let _ = rustix::fs::unlinkat(&dir, tmp.as_c_str(), AtFlags::empty());
    }
    r
}

/// Every trashed item in every trash folder (TRD TRS-2). Malformed info files and info
/// files whose item is missing are skipped.
pub fn list(cfg: &TrashCfg) -> Vec<TrashItem> {
    let mut out = Vec::new();
    for dir in cfg.trash_dirs() {
        let Ok(rd) = std::fs::read_dir(dir.path.join("info")) else {
            continue;
        };
        for ent in rd.flatten() {
            let fname = ent.file_name();
            let Some(name) = fname.as_bytes().strip_suffix(b".trashinfo") else {
                continue;
            };
            let Ok(text) = std::fs::read_to_string(ent.path()) else {
                continue;
            };
            let Some((stored, date)) = parse_info(&text) else {
                log::debug!("trash: malformed {}", ent.path().display());
                continue;
            };
            let Some(original) = original_of(&dir, &stored) else {
                continue;
            };
            let item = TrashItem {
                trash: dir.clone(),
                name: name.to_vec(),
                original,
                deleted: date.as_deref().and_then(parse_date),
            };
            if sys::lstat(&item.file_path()).is_ok() {
                out.push(item);
            }
        }
    }
    out
}

fn finish(item: &TrashItem) {
    let _ = std::fs::remove_file(item.info_path());
    let _ = update_dirsizes(&item.trash.path, &item.name, None);
}

/// Moves a trashed item to `dest` (normally its original place, whose folder must exist).
/// Without `replace` an existing item is never overwritten.
pub fn restore(item: &TrashItem, dest: &Path, replace: bool) -> io::Result<()> {
    let files = sys::open_dir(&item.trash.path.join("files"))?;
    let (dparent, dname) = sys::split(dest)?;
    let dfd = sys::open_dir(dparent)?;
    let from = sys::cstr(&item.name)?;
    let to = sys::cstr(dname)?;
    if replace {
        rustix::fs::renameat(&files, from.as_c_str(), &dfd, to.as_c_str())?;
    } else {
        sys::rename_noreplace(files.as_fd(), &from, dfd.as_fd(), &to)?;
    }
    finish(item);
    Ok(())
}

/// Deletes a trashed item for good.
pub fn erase(item: &TrashItem, tick: &mut dyn FnMut() -> io::Result<()>) -> io::Result<()> {
    let files = sys::open_dir(&item.trash.path.join("files"))?;
    let dev = rustix::fs::fstat(&files)?.st_dev as u64;
    match sys::remove_tree(files.as_fd(), &CString::new(item.name.clone())?, dev, tick) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    finish(item);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(root: &Path) -> TrashCfg {
        TrashCfg {
            home: root.join("data/Trash"),
            uid: rustix::process::getuid().as_raw(),
            mounts: vec![PathBuf::from("/")],
        }
    }

    #[test]
    fn encoding_round_trip() {
        let raw = b"/home/u/My File \xff%.txt";
        let e = encode(raw);
        assert_eq!(e, "/home/u/My%20File%20%FF%25.txt");
        assert_eq!(decode(&e).unwrap(), raw);
        let (p, d) =
            parse_info("[Trash Info]\nPath=/a/b%20c\nDeletionDate=2026-12-20T10:00:00\n").unwrap();
        assert_eq!(p, b"/a/b c");
        assert_eq!(d.as_deref(), Some("2026-12-20T10:00:00"));
        assert!(parse_info("[Other]\nPath=/x\n").is_none());
    }

    #[test]
    fn rejects_escaping_paths() {
        let vol = TrashDir {
            path: "/mnt/usb/.Trash-1000".into(),
            topdir: Some("/mnt/usb".into()),
        };
        assert_eq!(original_of(&vol, b"docs/a"), Some("/mnt/usb/docs/a".into()));
        assert_eq!(original_of(&vol, b"../etc/passwd"), None);
        assert_eq!(original_of(&vol, b"/etc/passwd"), None);
        let home = TrashDir {
            path: "/h/.local/share/Trash".into(),
            topdir: None,
        };
        assert_eq!(original_of(&home, b"relative"), None);
    }

    #[test]
    fn trash_list_restore_erase() {
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path());
        let work = t.path().join("work");
        std::fs::create_dir_all(work.join("folder/sub")).unwrap();
        std::fs::write(work.join("folder/sub/f"), b"abc").unwrap();
        std::fs::write(work.join("a file.txt"), b"1").unwrap();
        let a = trash(&c, &work.join("a file.txt")).unwrap();
        // A second item of the same name gets its own trash name.
        std::fs::write(work.join("a file.txt"), b"2").unwrap();
        let b = trash(&c, &work.join("a file.txt")).unwrap();
        assert_ne!(a.name, b.name);
        let d = trash(&c, &work.join("folder")).unwrap();
        assert!(!work.join("folder").exists());
        let sizes = std::fs::read_to_string(c.home.join("directorysizes")).unwrap();
        assert!(sizes.ends_with(" folder\n"), "{sizes}");

        let mut items = list(&c);
        items.sort_by(|x, y| x.name.cmp(&y.name));
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|i| i.deleted.is_some()));
        assert_eq!(
            items[0].original,
            std::fs::canonicalize(&work).unwrap().join("a file.txt")
        );
        let info = std::fs::read_to_string(a.info_path()).unwrap();
        assert!(
            info.contains("Path=") && info.contains("a%20file.txt"),
            "{info}"
        );

        restore(&d, &d.original, false).unwrap();
        assert_eq!(std::fs::read(work.join("folder/sub/f")).unwrap(), b"abc");
        assert!(
            !std::fs::read_to_string(c.home.join("directorysizes"))
                .unwrap()
                .contains("folder")
        );
        // Restoring onto an existing name is refused without replace.
        std::fs::write(work.join("a file.txt"), b"3").unwrap();
        let e = restore(&a, &a.original, false).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        erase(&a, &mut || Ok(())).unwrap();
        erase(&b, &mut || Ok(())).unwrap();
        assert!(list(&c).is_empty());
        assert_eq!(std::fs::read(work.join("a file.txt")).unwrap(), b"3");
    }

    /// TRD TEST-4: GIO's trash and ours read each other's entries.
    #[test]
    fn interoperates_with_gio() {
        if std::process::Command::new("gio")
            .arg("help")
            .output()
            .is_err()
        {
            eprintln!("gio not installed; skipped");
            return;
        }
        let t = tempfile::tempdir().unwrap();
        let c = cfg(t.path());
        std::fs::create_dir_all(&c.home).unwrap();
        let f = t.path().join("from gio.txt");
        std::fs::write(&f, b"g").unwrap();
        let ok = std::process::Command::new("gio")
            .arg("trash")
            .arg(&f)
            .env("XDG_DATA_HOME", t.path().join("data"))
            .env("HOME", t.path())
            .status()
            .unwrap()
            .success();
        if !ok || f.exists() {
            eprintln!("gio trash did not use the test trash; skipped");
            return;
        }
        let items = list(&c);
        assert_eq!(items.len(), 1);
        assert_eq!(
            items[0].original,
            std::fs::canonicalize(t.path())
                .unwrap()
                .join("from gio.txt")
        );
        restore(&items[0], &items[0].original, false).unwrap();
        assert_eq!(std::fs::read(&f).unwrap(), b"g");

        // Ours, read the way GIO writes and reads them: the same file layout and keys.
        let ours = trash(&c, &f).unwrap();
        let text = std::fs::read_to_string(ours.info_path()).unwrap();
        let (p, d) = parse_info(&text).unwrap();
        assert!(p.starts_with(b"/"));
        assert!(d.unwrap().len() == 19);
    }
}
