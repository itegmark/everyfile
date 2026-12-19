//! `mimeapps.list` files (XDG MIME Applications specification 1.0.1; TRD OPN-2): reading
//! them in the specification's order and changing the user's own file without disturbing
//! anything else in it.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use crate::dirs::Dirs;
use crate::keyfile;

pub const DEFAULT: &str = "Default Applications";
pub const ADDED: &str = "Added Associations";
pub const REMOVED: &str = "Removed Associations";

/// One parsed `mimeapps.list`; MIME types are lowercased.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MimeAppsList {
    pub path: PathBuf,
    pub default: HashMap<String, Vec<String>>,
    pub added: HashMap<String, Vec<String>>,
    pub removed: HashMap<String, Vec<String>>,
}

impl MimeAppsList {
    /// Parses a file's text leniently: bad lines are skipped (the user's own file must keep
    /// working when one line is broken).
    pub fn parse(path: &Path, text: &str) -> MimeAppsList {
        let mut l = MimeAppsList {
            path: path.to_path_buf(),
            ..Default::default()
        };
        let Ok(kf) = keyfile::parse(text, false) else {
            return l;
        };
        for g in &kf.groups {
            let map = match g.name.as_str() {
                DEFAULT => &mut l.default,
                ADDED => &mut l.added,
                REMOVED => &mut l.removed,
                _ => continue,
            };
            for e in g.entries.iter().filter(|e| e.locale.is_none()) {
                let ids: Vec<String> = keyfile::split_list(&e.value)
                    .into_iter()
                    .filter(|id| valid_app_id(id))
                    .collect();
                let list = map.entry(e.key.trim().to_ascii_lowercase()).or_default();
                for id in ids {
                    if !list.contains(&id) {
                        list.push(id);
                    }
                }
            }
        }
        l
    }

    /// Reads a file; a missing file is `None`, other errors are logged (TRD ROB-3).
    pub fn read(path: &Path) -> Option<MimeAppsList> {
        match std::fs::read(path) {
            Ok(bytes) => Some(MimeAppsList::parse(path, &String::from_utf8_lossy(&bytes))),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => {
                log::warn!("mimeapps: cannot read {}: {e}", path.display());
                None
            }
        }
    }
}

/// The `mimeapps.list` files in the specification's order, most important first: in
/// `$XDG_CONFIG_HOME`, `$XDG_CONFIG_DIRS`, `$XDG_DATA_HOME/applications` and
/// `$XDG_DATA_DIRS/applications`, each directory's `$desktop-mimeapps.list` files (for each
/// name in `XDG_CURRENT_DESKTOP`, lowercased) before its `mimeapps.list`.
pub fn list_paths(dirs: &Dirs) -> Vec<PathBuf> {
    let prefixes = dirs.desktop_prefixes();
    let mut folders: Vec<PathBuf> = dirs.all_config_dirs().map(Path::to_path_buf).collect();
    folders.extend(dirs.all_data_dirs().map(|d| d.join("applications")));
    let mut out = Vec::new();
    for f in folders {
        for p in &prefixes {
            out.push(f.join(format!("{p}-mimeapps.list")));
        }
        out.push(f.join("mimeapps.list"));
    }
    out
}

/// The user's own file, which "Always use this app" writes.
pub fn user_list_path(dirs: &Dirs) -> PathBuf {
    dirs.config_home.join("mimeapps.list")
}

/// A plausible MIME type: `type/subtype`, printable ASCII without spaces, `=`, `;`, `[`, `]`.
pub fn valid_mime(mime: &str) -> bool {
    let ok = |s: &str| {
        !s.is_empty()
            && s.bytes().all(|b| {
                b.is_ascii_graphic() && !matches!(b, b'=' | b';' | b'[' | b']' | b'/' | b'#')
            })
    };
    match mime.split_once('/') {
        Some((a, b)) => ok(a) && ok(b),
        None => false,
    }
}

/// A plausible desktop file ID: ends in `.desktop`, no slash, space, `=`, `;` or control
/// character.
pub fn valid_app_id(id: &str) -> bool {
    id.len() > ".desktop".len()
        && id.ends_with(".desktop")
        && !id.starts_with('.')
        && id.chars().all(|c| {
            !c.is_control() && !c.is_whitespace() && !matches!(c, '/' | '=' | ';' | '[' | ']')
        })
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg.to_string())
}

/// Changes one key of one section in the lines of a key file. `f` gets the current list and
/// returns the new one; an empty result removes the key, and duplicates of the key in the
/// section are folded into the first. A missing section is appended at the end. Returns
/// whether anything changed.
fn edit_list(
    lines: &mut Vec<String>,
    section: &str,
    key: &str,
    f: impl FnOnce(Vec<String>) -> Vec<String>,
) -> bool {
    let header = format!("[{section}]");
    let start = lines.iter().position(|l| l.trim() == header);
    let Some(start) = start else {
        let new = f(Vec::new());
        if new.is_empty() {
            return false;
        }
        if lines.last().is_some_and(|l| !l.trim().is_empty()) {
            lines.push(String::new());
        }
        lines.push(header);
        lines.push(format!("{key}={};", new.join(";")));
        return true;
    };
    let end = lines[start + 1..]
        .iter()
        .position(|l| l.trim_start().starts_with('['))
        .map_or(lines.len(), |i| start + 1 + i);
    let matches_key = |l: &str| {
        let l = l.trim_start();
        !l.starts_with('#')
            && l.split_once('=')
                .is_some_and(|(k, _)| k.trim().eq_ignore_ascii_case(key))
    };
    let found: Vec<usize> = (start + 1..end)
        .filter(|&i| matches_key(&lines[i]))
        .collect();
    let mut current = Vec::new();
    for &i in &found {
        if let Some((_, v)) = lines[i].split_once('=') {
            for id in keyfile::split_list(v) {
                if !current.contains(&id) {
                    current.push(id);
                }
            }
        }
    }
    let before = current.clone();
    let new = f(current);
    if new == before && found.len() <= 1 {
        return false;
    }
    // Remove the old lines back to front, remembering where the first one was.
    let at = found.first().copied();
    for &i in found.iter().rev() {
        lines.remove(i);
    }
    if new.is_empty() {
        return true;
    }
    let line = format!("{key}={};", new.join(";"));
    match at {
        Some(i) => lines.insert(i, line),
        None => {
            // After the section's last non-blank line.
            let end = end - found.len();
            let mut i = end;
            while i > start + 1 && lines[i - 1].trim().is_empty() {
                i -= 1;
            }
            lines.insert(i, line);
        }
    }
    true
}

fn edit_user_list(dirs: &Dirs, edit: impl FnOnce(&mut Vec<String>) -> bool) -> io::Result<bool> {
    let path = user_list_path(dirs);
    let text = match std::fs::read(&path) {
        Ok(b) => String::from_utf8(b).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not UTF-8; left unchanged", path.display()),
            )
        })?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let mut lines: Vec<String> = text.lines().map(str::to_string).collect();
    if !edit(&mut lines) {
        return Ok(false);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    write_atomic(&path, out.as_bytes())?;
    Ok(true)
}

/// Writes `mime=app_id;` into `[Default Applications]` of `$XDG_CONFIG_HOME/mimeapps.list`,
/// puts the app first in `[Added Associations]` and takes it out of `[Removed
/// Associations]`, as GLib does. Other lines, comments and sections are kept as they were.
/// The file is replaced atomically. Use [`crate::AppDb::set_default`] to also learn whether
/// a desktop-specific file overrides it.
pub fn write_default(dirs: &Dirs, mime: &str, app_id: &str) -> io::Result<()> {
    if !valid_mime(mime) {
        return Err(invalid("not a MIME type"));
    }
    if !valid_app_id(app_id) {
        return Err(invalid("not a desktop file ID"));
    }
    let id = app_id.to_string();
    edit_user_list(dirs, |lines| {
        let a = edit_list(lines, DEFAULT, mime, |_| vec![id.clone()]);
        let b = edit_list(lines, ADDED, mime, |cur| {
            let mut v = vec![id.clone()];
            v.extend(cur.into_iter().filter(|x| *x != id));
            v
        });
        let c = edit_list(lines, REMOVED, mime, |cur| {
            cur.into_iter().filter(|x| *x != id).collect()
        });
        a | b | c
    })?;
    Ok(())
}

/// Takes `app_id` out of `[Default Applications]` for `mime` in the user's file (and
/// nothing else). Returns whether it was there.
pub fn remove_default(dirs: &Dirs, mime: &str, app_id: &str) -> io::Result<bool> {
    if !valid_mime(mime) || !valid_app_id(app_id) {
        return Err(invalid("bad MIME type or desktop file ID"));
    }
    edit_user_list(dirs, |lines| {
        edit_list(lines, DEFAULT, mime, |cur| {
            cur.into_iter().filter(|x| x != app_id).collect()
        })
    })
}

/// Replaces `path` by writing a temporary file next to it, syncing it and renaming it over
/// the old one. A symbolic link is followed, so a link into a dotfiles folder stays a link.
/// The old file's permissions are kept; a new file gets 0644.
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let mut target = path.to_path_buf();
    for _ in 0..8 {
        match std::fs::read_link(&target) {
            Ok(t) => {
                target = match target.parent() {
                    Some(p) => p.join(t),
                    None => t,
                }
            }
            Err(_) => break,
        }
    }
    let dir = target
        .parent()
        .ok_or_else(|| invalid("path has no folder"))?
        .to_path_buf();
    std::fs::create_dir_all(&dir)?;
    let name = target
        .file_name()
        .ok_or_else(|| invalid("path has no file name"))?
        .to_string_lossy()
        .into_owned();
    let mode = std::fs::metadata(&target)
        .map(|m| m.permissions().mode() & 0o7777)
        .unwrap_or(0o644);
    static COUNTER: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = dir.join(format!(".{name}.everyfile-{}-{n}.tmp", std::process::id()));
    let result = (|| {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        drop(f);
        std::fs::rename(&tmp, &target)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result?;
    if let Ok(d) = std::fs::File::open(&dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirs(root: &Path) -> Dirs {
        let mut d = Dirs::under(root);
        d.desktops = vec!["COSMIC".into()];
        d
    }

    #[test]
    fn order_of_files() {
        let d = dirs(Path::new("/r"));
        let p: Vec<String> = list_paths(&d)
            .iter()
            .map(|p| p.display().to_string())
            .collect();
        assert_eq!(
            p,
            vec![
                "/r/config/cosmic-mimeapps.list",
                "/r/config/mimeapps.list",
                "/r/etc-xdg/cosmic-mimeapps.list",
                "/r/etc-xdg/mimeapps.list",
                "/r/data/applications/cosmic-mimeapps.list",
                "/r/data/applications/mimeapps.list",
                "/r/share/applications/cosmic-mimeapps.list",
                "/r/share/applications/mimeapps.list",
            ]
        );
    }

    #[test]
    fn parse_is_lenient() {
        let l = MimeAppsList::parse(
            Path::new("/x"),
            "junk\n[Default Applications]\nText/Plain=a.desktop;bad id;b.desktop\nbroken\n\
             [Added Associations]\nimage/png=c.desktop;\n[Removed Associations]\nimage/png=d.desktop\n",
        );
        assert_eq!(l.default["text/plain"], vec!["a.desktop", "b.desktop"]);
        assert_eq!(l.added["image/png"], vec!["c.desktop"]);
        assert_eq!(l.removed["image/png"], vec!["d.desktop"]);
    }

    #[test]
    fn write_default_preserves_other_content() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(t.path());
        std::fs::create_dir_all(&d.config_home).unwrap();
        let path = user_list_path(&d);
        std::fs::write(
            &path,
            "# my comment\n[Default Applications]\ntext/html=web.desktop\ntext/plain=old.desktop;\n\n\
             [Added Associations]\ntext/plain=x.desktop;ed.desktop;\n\n[Removed Associations]\n\
             text/plain=ed.desktop;y.desktop;\n\n[Custom]\nfoo=bar\n",
        )
        .unwrap();
        write_default(&d, "text/plain", "ed.desktop").unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(
            text,
            "# my comment\n[Default Applications]\ntext/html=web.desktop\ntext/plain=ed.desktop;\n\n\
             [Added Associations]\ntext/plain=ed.desktop;x.desktop;\n\n[Removed Associations]\n\
             text/plain=y.desktop;\n\n[Custom]\nfoo=bar\n"
        );
        // A new type goes after the last pair of its section.
        write_default(&d, "image/png", "view.desktop").unwrap();
        let l = MimeAppsList::read(&path).unwrap();
        assert_eq!(l.default["image/png"], vec!["view.desktop"]);
        assert_eq!(l.added["image/png"], vec!["view.desktop"]);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("text/plain=ed.desktop;\nimage/png=view.desktop;\n\n[Added"));
        assert!(text.ends_with("[Custom]\nfoo=bar\n"));
        // No temporary files are left behind.
        let names: Vec<_> = std::fs::read_dir(&d.config_home)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, vec![std::ffi::OsString::from("mimeapps.list")]);
    }

    #[test]
    fn write_default_creates_file_and_sections() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(t.path());
        write_default(&d, "inode/directory", "everyfile.desktop").unwrap();
        let text = std::fs::read_to_string(user_list_path(&d)).unwrap();
        assert_eq!(
            text,
            "[Default Applications]\ninode/directory=everyfile.desktop;\n\n\
             [Added Associations]\ninode/directory=everyfile.desktop;\n"
        );
        assert!(remove_default(&d, "inode/directory", "everyfile.desktop").unwrap());
        assert!(!remove_default(&d, "inode/directory", "everyfile.desktop").unwrap());
        let l = MimeAppsList::read(&user_list_path(&d)).unwrap();
        assert!(!l.default.contains_key("inode/directory"));
        assert!(l.added.contains_key("inode/directory"));
    }

    #[test]
    fn rejects_bad_input_and_non_utf8_files() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(t.path());
        assert!(write_default(&d, "text/plain\n[x]", "a.desktop").is_err());
        assert!(write_default(&d, "text", "a.desktop").is_err());
        assert!(write_default(&d, "text/plain", "a;b.desktop").is_err());
        assert!(write_default(&d, "text/plain", "a").is_err());
        std::fs::create_dir_all(&d.config_home).unwrap();
        std::fs::write(user_list_path(&d), b"[Default Applications]\n\xff=x\n").unwrap();
        assert!(write_default(&d, "text/plain", "a.desktop").is_err());
        assert_eq!(
            std::fs::read(user_list_path(&d)).unwrap(),
            b"[Default Applications]\n\xff=x\n"
        );
    }

    #[test]
    fn follows_a_symlinked_list() {
        let t = tempfile::tempdir().unwrap();
        let d = dirs(t.path());
        let real = t.path().join("dotfiles/mimeapps.list");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::write(&real, "").unwrap();
        std::fs::create_dir_all(&d.config_home).unwrap();
        std::os::unix::fs::symlink(&real, user_list_path(&d)).unwrap();
        write_default(&d, "text/plain", "a.desktop").unwrap();
        assert!(
            std::fs::symlink_metadata(user_list_path(&d))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(
            std::fs::read_to_string(&real)
                .unwrap()
                .contains("text/plain=a.desktop;")
        );
    }
}
