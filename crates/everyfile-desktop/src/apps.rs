//! The installed applications and which of them open which file types (TRD OPN-2): desktop
//! entries from `$XDG_DATA_HOME/applications` and `$XDG_DATA_DIRS/applications`, the
//! `mimeapps.list` files, `mimeinfo.cache`, and shared-mime-info's aliases and subclasses for
//! fallbacks (`text/x-csrc` also offers what opens `text/plain`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use crate::dirs::Dirs;
use crate::entry::{AppInfo, EntryError};
use crate::keyfile;
use crate::mimeapps::{self, MimeAppsList};

/// Desktop files larger than this are not read (none is near it; a huge one is junk).
const MAX_ENTRY_BYTES: u64 = 1 << 20;
/// How deep subfolders of `applications` are searched.
const MAX_DEPTH: usize = 6;

/// "Always use this app" was saved, but a more important file names another default, so the
/// change has no effect until that file changes (TRD OPN-2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OverrideWarning {
    pub mime: String,
    /// The file that wins, such as `~/.config/cosmic-mimeapps.list`.
    pub file: PathBuf,
    /// The application that file makes the default.
    pub app_id: String,
}

impl fmt::Display for OverrideWarning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} makes {} the default for {}, which overrides this choice",
            self.file.display(),
            self.app_id,
            self.mime
        )
    }
}

/// A snapshot of the session's applications and associations. Loading reads a few hundred
/// small files, so do it off the UI thread and reload when Open with is shown.
#[derive(Clone, Debug, Default)]
pub struct AppDb {
    dirs: Dirs,
    /// Usable applications by ID (not hidden, `TryExec` and the program found).
    apps: HashMap<String, AppInfo>,
    /// For each data directory, most important first, the IDs whose winning file is there.
    by_dir: Vec<Vec<String>>,
    /// `mimeapps.list` files, most important first, with the files that do not exist left out.
    lists: Vec<MimeAppsList>,
    /// `mimeinfo.cache` of each data directory, lowercased MIME type to IDs.
    caches: Vec<HashMap<String, Vec<String>>>,
    /// shared-mime-info `subclasses`: type to its parents.
    parents: HashMap<String, Vec<String>>,
    /// shared-mime-info `aliases`: alias to canonical type.
    aliases: HashMap<String, String>,
}

impl AppDb {
    /// Reads everything for `dirs`. Bad files are skipped with a log line (TRD ROB-3).
    pub fn load(dirs: &Dirs) -> AppDb {
        let mut db = AppDb {
            dirs: dirs.clone(),
            ..Default::default()
        };
        let mut seen: HashSet<String> = HashSet::new();
        for data in dirs.all_data_dirs() {
            let apps_dir = data.join("applications");
            let mut files = Vec::new();
            collect_desktop_files(&apps_dir, &apps_dir, 0, &mut files);
            let mut ids = Vec::new();
            for (id, path) in files {
                // The first file with an ID wins, even when it turns out unusable.
                if !seen.insert(id.clone()) {
                    continue;
                }
                if let Some(app) = load_entry(dirs, &id, &path) {
                    ids.push(id.clone());
                    db.apps.insert(id, app);
                }
            }
            db.by_dir.push(ids);
            db.caches.push(read_cache(&apps_dir.join("mimeinfo.cache")));
            let mime_dir = data.join("mime");
            read_pairs(&mime_dir.join("subclasses"), |child, parent| {
                let v = db.parents.entry(child).or_default();
                if !v.contains(&parent) {
                    v.push(parent);
                }
            });
            read_pairs(&mime_dir.join("aliases"), |alias, canon| {
                db.aliases.entry(alias).or_insert(canon);
            });
        }
        db.lists = mimeapps::list_paths(dirs)
            .iter()
            .filter_map(|p| MimeAppsList::read(p))
            .collect();
        db
    }

    /// The directories this snapshot was loaded from.
    pub fn dirs(&self) -> &Dirs {
        &self.dirs
    }

    /// A usable application by desktop file ID.
    pub fn get(&self, id: &str) -> Option<&AppInfo> {
        self.apps.get(id)
    }

    /// All usable applications, by name. Filter with [`AppInfo::should_show`] for a list the
    /// user picks from.
    pub fn all(&self) -> Vec<&AppInfo> {
        let mut v: Vec<&AppInfo> = self.apps.values().collect();
        v.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.id.cmp(&b.id))
        });
        v
    }

    /// The type itself (with an alias resolved), then its ancestors from shared-mime-info,
    /// nearest first; every `text/*` type ends with `text/plain`.
    pub fn mime_chain(&self, mime: &str) -> Vec<String> {
        let mime = mime.trim().to_ascii_lowercase();
        let first = self.aliases.get(&mime).cloned().unwrap_or(mime);
        let mut chain = vec![first];
        let mut i = 0;
        while i < chain.len() && chain.len() < 32 {
            if let Some(ps) = self.parents.get(&chain[i]) {
                for p in ps {
                    let p = self.aliases.get(p).cloned().unwrap_or_else(|| p.clone());
                    if !chain.contains(&p) {
                        chain.push(p);
                    }
                }
            }
            i += 1;
        }
        if chain[0].starts_with("text/") && !chain.iter().any(|m| m == "text/plain") {
            chain.push("text/plain".into());
        }
        chain
    }

    /// The default application for a type: the first usable ID under `[Default
    /// Applications]` in the most important `mimeapps.list` that names one, trying the type
    /// and then its ancestors; failing that, the first associated application.
    pub fn default_for(&self, mime: &str) -> Option<AppInfo> {
        let chain = self.mime_chain(mime);
        for m in &chain {
            if let Some((_, app)) = self.explicit_default(m, &self.lists) {
                return Some(app.clone());
            }
        }
        chain
            .iter()
            .find_map(|m| self.associations(m).into_iter().next())
            .cloned()
    }

    fn explicit_default<'a>(
        &'a self,
        mime: &str,
        lists: &'a [MimeAppsList],
    ) -> Option<(&'a MimeAppsList, &'a AppInfo)> {
        lists.iter().find_map(|l| {
            l.default
                .get(mime)?
                .iter()
                .find_map(|id| self.apps.get(id))
                .map(|a| (l, a))
        })
    }

    /// The applications for a type, default first, without duplicates: the default, then
    /// `[Added Associations]` in file order, then `mimeinfo.cache` and the entries' own
    /// `MimeType` per data directory, all minus `[Removed Associations]` of the same or more
    /// important files; then the same for each ancestor type.
    pub fn apps_for(&self, mime: &str) -> Vec<AppInfo> {
        let mut out: Vec<&AppInfo> = Vec::new();
        if let Some(d) = self.default_for(mime)
            && let Some(a) = self.apps.get(&d.id)
        {
            out.push(a);
        }
        for m in self.mime_chain(mime) {
            for a in self.associations(&m) {
                if !out.iter().any(|o| o.id == a.id) {
                    out.push(a);
                }
            }
        }
        out.into_iter().cloned().collect()
    }

    /// Associations for exactly this (lowercased, unaliased) type.
    fn associations(&self, mime: &str) -> Vec<&AppInfo> {
        let mut out: Vec<&AppInfo> = Vec::new();
        let mut removed: HashSet<&str> = HashSet::new();
        for l in &self.lists {
            if let Some(ids) = l.removed.get(mime) {
                removed.extend(ids.iter().map(String::as_str));
            }
            if let Some(ids) = l.added.get(mime) {
                for id in ids {
                    push_app(&self.apps, id, &removed, &mut out);
                }
            }
        }
        for (i, ids) in self.by_dir.iter().enumerate() {
            if let Some(cached) = self.caches.get(i).and_then(|c| c.get(mime)) {
                for id in cached {
                    push_app(&self.apps, id, &removed, &mut out);
                }
            }
            for id in ids {
                if self.apps.get(id).is_some_and(|a| a.handles(mime)) {
                    push_app(&self.apps, id, &removed, &mut out);
                }
            }
        }
        out
    }

    /// "Always use this app" (TRD OPN-2): writes the default into
    /// `$XDG_CONFIG_HOME/mimeapps.list` (see [`mimeapps::write_default`]), reloads the lists
    /// and returns a warning when a more important file, such as
    /// `~/.config/cosmic-mimeapps.list`, still names another usable default.
    pub fn set_default(&mut self, mime: &str, app_id: &str) -> io::Result<Option<OverrideWarning>> {
        mimeapps::write_default(&self.dirs, mime, app_id)?;
        self.lists = mimeapps::list_paths(&self.dirs)
            .iter()
            .filter_map(|p| MimeAppsList::read(p))
            .collect();
        Ok(self.override_of(mime, app_id))
    }

    /// The more important file whose default beats `app_id` in the user's own
    /// `mimeapps.list`, if any.
    pub fn override_of(&self, mime: &str, app_id: &str) -> Option<OverrideWarning> {
        let user = mimeapps::user_list_path(&self.dirs);
        let mime_l = self
            .mime_chain(mime)
            .into_iter()
            .next()
            .unwrap_or_else(|| mime.to_ascii_lowercase());
        let more_important: Vec<PathBuf> = mimeapps::list_paths(&self.dirs)
            .into_iter()
            .take_while(|p| *p != user)
            .collect();
        let before: Vec<MimeAppsList> = self
            .lists
            .iter()
            .filter(|l| more_important.contains(&l.path))
            .cloned()
            .collect();
        let (l, a) = self.explicit_default(&mime_l, &before)?;
        (a.id != app_id).then(|| OverrideWarning {
            mime: mime.to_string(),
            file: l.path.clone(),
            app_id: a.id.clone(),
        })
    }
}

fn push_app<'a>(
    apps: &'a HashMap<String, AppInfo>,
    id: &str,
    removed: &HashSet<&str>,
    out: &mut Vec<&'a AppInfo>,
) {
    if removed.contains(id) || out.iter().any(|a| a.id == id) {
        return;
    }
    if let Some(a) = apps.get(id) {
        out.push(a);
    }
}

/// Finds `*.desktop` files under `dir`, with their IDs (`kde/foo.desktop` is `kde-foo.desktop`),
/// sorted by path so the result does not depend on directory order.
fn collect_desktop_files(base: &Path, dir: &Path, depth: usize, out: &mut Vec<(String, PathBuf)>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        let Ok(md) = std::fs::metadata(&p) else {
            continue;
        };
        if md.is_dir() {
            if depth < MAX_DEPTH {
                collect_desktop_files(base, &p, depth + 1, out);
            }
            continue;
        }
        if !md.is_file() || p.extension().is_none_or(|e| e != "desktop") {
            continue;
        }
        let Ok(rel) = p.strip_prefix(base) else {
            continue;
        };
        let Some(rel) = rel.to_str() else {
            log::warn!(
                "desktop entry with a non-UTF-8 name skipped: {}",
                p.display()
            );
            continue;
        };
        out.push((rel.replace('/', "-"), p));
    }
}

/// Reads and checks one entry; `None` (with a log line when it is broken) if unusable.
fn load_entry(dirs: &Dirs, id: &str, path: &Path) -> Option<AppInfo> {
    if std::fs::metadata(path).is_ok_and(|m| m.len() > MAX_ENTRY_BYTES) {
        log::warn!("desktop entry too large, skipped: {}", path.display());
        return None;
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            log::warn!("desktop entry unreadable, skipped: {}: {e}", path.display());
            return None;
        }
    };
    let Ok(text) = String::from_utf8(bytes) else {
        log::warn!("desktop entry not UTF-8, skipped: {}", path.display());
        return None;
    };
    let app = match AppInfo::parse(&text, id, path, dirs.locale.as_deref()) {
        Ok(a) => a,
        Err(EntryError::NotApplication) => return None,
        Err(EntryError::Malformed(why)) => {
            log::warn!("malformed desktop entry skipped: {}: {why}", path.display());
            return None;
        }
    };
    if app.hidden {
        return None;
    }
    if let Some(t) = &app.try_exec
        && dirs.find_program(t).is_none()
    {
        log::debug!("{id}: TryExec {t} not found");
        return None;
    }
    if !app.dbus_activatable {
        let program = app
            .exec
            .as_deref()
            .and_then(|e| crate::exec::split_exec(e).ok())
            .and_then(|v| v.into_iter().next())?;
        if dirs.find_program(&program).is_none() {
            log::debug!("{id}: program {program} not found");
            return None;
        }
    }
    Some(app)
}

/// `[MIME Cache]` of a `mimeinfo.cache`; missing or broken files give an empty map.
fn read_cache(path: &Path) -> HashMap<String, Vec<String>> {
    let mut map = HashMap::new();
    let Ok(bytes) = std::fs::read(path) else {
        return map;
    };
    let Ok(kf) = keyfile::parse(&String::from_utf8_lossy(&bytes), false) else {
        return map;
    };
    if let Some(g) = kf.group("MIME Cache") {
        for e in &g.entries {
            let ids: Vec<String> = keyfile::split_list(&e.value)
                .into_iter()
                .filter(|id| mimeapps::valid_app_id(id))
                .collect();
            map.entry(e.key.trim().to_ascii_lowercase())
                .or_insert_with(Vec::new)
                .extend(ids);
        }
    }
    map
}

/// Lines of two whitespace-separated MIME types (`subclasses`, `aliases`), lowercased.
fn read_pairs(path: &Path, mut f: impl FnMut(String, String)) {
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    for line in String::from_utf8_lossy(&bytes).lines() {
        let mut it = line.split_whitespace();
        if let (Some(a), Some(b), None) = (it.next(), it.next(), it.next())
            && mimeapps::valid_mime(a)
            && mimeapps::valid_mime(b)
        {
            f(a.to_ascii_lowercase(), b.to_ascii_lowercase());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        _t: tempfile::TempDir,
        dirs: Dirs,
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn app(name: &str, mimes: &str) -> String {
        format!(
            "[Desktop Entry]\nType=Application\nName={name}\nExec=/bin/true %F\nMimeType={mimes}\n"
        )
    }

    fn fixture() -> Fixture {
        let t = tempfile::tempdir().unwrap();
        let mut dirs = Dirs::under(t.path());
        dirs.desktops = vec!["COSMIC".into()];
        let sys = dirs.data_dirs[0].join("applications");
        let user = dirs.data_home.join("applications");
        write(&sys.join("ed.desktop"), &app("Editor", "text/plain;"));
        write(
            &sys.join("code.desktop"),
            &app("Code", "text/x-csrc;text/plain;"),
        );
        write(&sys.join("view.desktop"), &app("Viewer", "image/png;"));
        write(&sys.join("kde/paint.desktop"), &app("Paint", "image/png;"));
        write(&sys.join("gone.desktop"), &app("Gone", "image/png;"));
        write(
            &user.join("gone.desktop"),
            "[Desktop Entry]\nType=Application\nName=G\nExec=/bin/true\nHidden=true\n",
        );
        write(
            &sys.join("broken.desktop"),
            "[Desktop Entry]\nType=Application\nName=B\nExec=\"oops\n",
        );
        write(
            &sys.join("missing.desktop"),
            "[Desktop Entry]\nType=Application\nName=M\nExec=/bin/true\nTryExec=/no/such/prog\nMimeType=image/png;\n",
        );
        write(
            &sys.join("noprog.desktop"),
            "[Desktop Entry]\nType=Application\nName=N\nExec=no-such-prog-everyfile\nMimeType=image/png;\n",
        );
        write(
            &sys.join("link.desktop"),
            "[Desktop Entry]\nType=Link\nName=L\nURL=x\n",
        );
        write(
            &sys.join("not-utf8.desktop"),
            "[Desktop Entry]\nType=Application\nName=\u{0}\n",
        );
        std::fs::write(sys.join("bin.desktop"), b"[Desktop Entry]\nName=\xff\n").unwrap();
        write(
            &sys.join("mimeinfo.cache"),
            "[MIME Cache]\nimage/png=cached.desktop;view.desktop;\n",
        );
        write(&sys.join("cached.desktop"), &app("Cached", ""));
        write(
            &dirs.data_dirs[0].join("mime/subclasses"),
            "text/x-csrc text/plain\napplication/x-shellscript text/plain\nbad line here\n",
        );
        write(
            &dirs.data_dirs[0].join("mime/aliases"),
            "text/x-c text/x-csrc\n",
        );
        Fixture { _t: t, dirs }
    }

    fn ids(v: &[AppInfo]) -> Vec<&str> {
        v.iter().map(|a| a.id.as_str()).collect()
    }

    #[test]
    fn loads_entries_with_ids_and_skips_bad_ones() {
        let f = fixture();
        let db = AppDb::load(&f.dirs);
        let mut all: Vec<&str> = db.all().iter().map(|a| a.id.as_str()).collect();
        all.sort();
        assert_eq!(
            all,
            vec![
                "cached.desktop",
                "code.desktop",
                "ed.desktop",
                "kde-paint.desktop",
                "view.desktop"
            ]
        );
        assert_eq!(db.get("kde-paint.desktop").unwrap().name, "Paint");
        assert!(db.get("gone.desktop").is_none());
    }

    #[test]
    fn associations_without_mimeapps() {
        let f = fixture();
        let db = AppDb::load(&f.dirs);
        // Cache first, then MimeType entries in path order.
        assert_eq!(
            ids(&db.apps_for("image/png")),
            vec!["cached.desktop", "view.desktop", "kde-paint.desktop"]
        );
        assert_eq!(db.default_for("image/png").unwrap().id, "cached.desktop");
        // Subclass and alias fallbacks.
        assert_eq!(
            ids(&db.apps_for("text/x-c")),
            vec!["code.desktop", "ed.desktop"]
        );
        assert_eq!(
            ids(&db.apps_for("text/x-unknown")),
            vec!["code.desktop", "ed.desktop"]
        );
        assert_eq!(
            ids(&db.apps_for("application/x-shellscript")),
            vec!["code.desktop", "ed.desktop"]
        );
        assert!(db.apps_for("video/mp4").is_empty());
        assert!(db.default_for("video/mp4").is_none());
    }

    #[test]
    fn mimeapps_order_defaults_added_and_removed() {
        let f = fixture();
        let d = &f.dirs;
        write(
            &d.config_home.join("mimeapps.list"),
            "[Default Applications]\nimage/png=nope.desktop;view.desktop;\n\
             [Added Associations]\nimage/png=ed.desktop;\n\
             [Removed Associations]\nimage/png=cached.desktop;\n",
        );
        write(
            &d.config_dirs[0].join("mimeapps.list"),
            "[Default Applications]\nimage/png=kde-paint.desktop\n[Added Associations]\nimage/png=cached.desktop;code.desktop\n",
        );
        let db = AppDb::load(d);
        assert_eq!(db.default_for("image/png").unwrap().id, "view.desktop");
        assert_eq!(
            ids(&db.apps_for("image/png")),
            vec![
                "view.desktop",
                "ed.desktop",
                "code.desktop",
                "kde-paint.desktop"
            ]
        );
        // The desktop-specific file comes first.
        write(
            &d.config_home.join("cosmic-mimeapps.list"),
            "[Default Applications]\nimage/png=kde-paint.desktop;\n",
        );
        let db = AppDb::load(d);
        assert_eq!(db.default_for("image/png").unwrap().id, "kde-paint.desktop");
        // A default for the parent type applies to the child.
        write(
            &d.data_home.join("applications/mimeapps.list"),
            "[Default Applications]\ntext/plain=ed.desktop\n",
        );
        let db = AppDb::load(d);
        assert_eq!(db.default_for("text/x-csrc").unwrap().id, "ed.desktop");
        assert_eq!(
            ids(&db.apps_for("text/x-csrc")),
            vec!["ed.desktop", "code.desktop"]
        );
    }

    #[test]
    fn set_default_and_override_warning() {
        let f = fixture();
        let mut db = AppDb::load(&f.dirs);
        assert_eq!(
            db.set_default("image/png", "kde-paint.desktop").unwrap(),
            None
        );
        assert_eq!(db.default_for("image/png").unwrap().id, "kde-paint.desktop");
        write(
            &f.dirs.config_home.join("cosmic-mimeapps.list"),
            "[Default Applications]\nimage/png=uninstalled.desktop;view.desktop;\n",
        );
        let mut db = AppDb::load(&f.dirs);
        let w = db.set_default("image/png", "ed.desktop").unwrap().unwrap();
        assert_eq!(w.app_id, "view.desktop");
        assert_eq!(w.file, f.dirs.config_home.join("cosmic-mimeapps.list"));
        assert!(w.to_string().contains("cosmic-mimeapps.list"));
        // Choosing the app the desktop file already names gives no warning.
        assert_eq!(db.set_default("image/png", "view.desktop").unwrap(), None);
        assert!(db.set_default("image/png", "bad id").is_err());
    }

    #[test]
    fn localised_names_from_dirs() {
        let f = fixture();
        let mut d = f.dirs.clone();
        write(
            &d.data_home.join("applications/fr.desktop"),
            "[Desktop Entry]\nType=Application\nName=Files\nName[fr]=Fichiers\nExec=/bin/true\n",
        );
        d.locale = Some("fr_CA.UTF-8".into());
        assert_eq!(AppDb::load(&d).get("fr.desktop").unwrap().name, "Fichiers");
        d.locale = None;
        assert_eq!(AppDb::load(&d).get("fr.desktop").unwrap().name, "Files");
    }
}
