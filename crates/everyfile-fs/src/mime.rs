//! File types from the name alone (TRD LST-9): the shared-mime-info glob database gives a
//! MIME type, and the type's XML file gives its readable description ("PNG image"). No file
//! is opened to look at its contents. Descriptions are read once per type and cached.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

/// Broad kinds of file, for icons (TRD LST-8).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    Folder,
    Image,
    Video,
    Audio,
    Archive,
    Code,
    Text,
    Document,
    Spreadsheet,
    Executable,
    Other,
}

#[derive(Default)]
pub struct TypeDb {
    /// Lowercased extension (`tar.gz`) → (weight, type).
    ext: HashMap<Vec<u8>, (u32, String)>,
    /// Case-sensitive extensions (`*.C`) and whole names (`Makefile`).
    exact_ext: HashMap<Vec<u8>, (u32, String)>,
    names: HashMap<Vec<u8>, (u32, String)>,
    /// Folders that hold `mime/<type>.xml`, most important first.
    dirs: Vec<PathBuf>,
    comments: Mutex<HashMap<String, Option<String>>>,
}

/// The database of this machine, loaded on first use.
pub fn db() -> &'static TypeDb {
    static DB: OnceLock<TypeDb> = OnceLock::new();
    DB.get_or_init(TypeDb::load)
}

fn data_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    match std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
        Some(p) if p.is_absolute() => dirs.push(p),
        _ => {
            if let Some(h) = std::env::var_os("HOME") {
                dirs.push(PathBuf::from(h).join(".local/share"));
            }
        }
    }
    let sys = std::env::var("XDG_DATA_DIRS")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    dirs.extend(sys.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
    dirs
}

impl TypeDb {
    pub fn load() -> TypeDb {
        let mut db = TypeDb::default();
        // Lowest priority first, so more important directories overwrite.
        let dirs: Vec<PathBuf> = data_dirs().into_iter().map(|d| d.join("mime")).collect();
        for dir in dirs.iter().rev() {
            if let Ok(text) = std::fs::read(dir.join("globs2")) {
                db.add_globs2(&text);
            }
        }
        db.dirs = dirs;
        db
    }

    /// Parses `weight:type:glob[:flags]` lines.
    pub fn add_globs2(&mut self, text: &[u8]) {
        for line in text.split(|&b| b == b'\n') {
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            let mut parts = line.splitn(4, |&b| b == b':');
            let (Some(w), Some(ty), Some(glob)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let case_sensitive = parts
                .next()
                .is_some_and(|f| f.split(|&b| b == b',').any(|x| x == b"cs"));
            let weight: u32 = std::str::from_utf8(w)
                .ok()
                .and_then(|w| w.parse().ok())
                .unwrap_or(50);
            let ty = String::from_utf8_lossy(ty).into_owned();
            let better = |old: Option<&(u32, String)>| old.is_none_or(|(ow, _)| weight >= *ow);
            if let Some(ext) = glob.strip_prefix(b"*.") {
                if ext.iter().any(|&b| matches!(b, b'*' | b'?' | b'[')) {
                    continue;
                }
                if case_sensitive {
                    if better(self.exact_ext.get(ext)) {
                        self.exact_ext.insert(ext.to_vec(), (weight, ty));
                    }
                } else {
                    let key = ext.to_ascii_lowercase();
                    if better(self.ext.get(&key)) {
                        self.ext.insert(key, (weight, ty));
                    }
                }
            } else if !glob.iter().any(|&b| matches!(b, b'*' | b'?' | b'['))
                && better(self.names.get(glob))
            {
                self.names.insert(glob.to_vec(), (weight, ty));
            }
        }
    }

    /// The MIME type of a file with this name, if the database knows one.
    pub fn type_of(&self, name: &[u8]) -> Option<&str> {
        if let Some((_, t)) = self.names.get(name) {
            return Some(t);
        }
        // The longest extension wins: `a.tar.gz` is a compressed tar, not just gzip.
        let mut best: Option<&(u32, String)> = None;
        for (i, &b) in name.iter().enumerate().skip(1) {
            if b != b'.' {
                continue;
            }
            let ext = &name[i + 1..];
            if ext.is_empty() {
                continue;
            }
            if let Some(hit) = self
                .exact_ext
                .get(ext)
                .or_else(|| self.ext.get(&ext.to_ascii_lowercase()))
            {
                best = Some(hit);
                break;
            }
        }
        best.map(|(_, t)| t.as_str())
    }

    /// The readable description of a MIME type, in English.
    pub fn describe(&self, mime: &str) -> Option<String> {
        if let Some(c) = self.comments.lock().unwrap().get(mime) {
            return c.clone();
        }
        let comment = self
            .dirs
            .iter()
            .find_map(|d| std::fs::read_to_string(d.join(format!("{mime}.xml"))).ok())
            .and_then(|xml| first_comment(&xml));
        self.comments
            .lock()
            .unwrap()
            .insert(mime.to_string(), comment.clone());
        comment
    }
}

/// The first `<comment>` without an `xml:lang` attribute.
fn first_comment(xml: &str) -> Option<String> {
    let mut rest = xml;
    while let Some(at) = rest.find("<comment") {
        rest = &rest[at + "<comment".len()..];
        let close = rest.find('>')?;
        let attrs = &rest[..close];
        let body_start = close + 1;
        let end = rest[body_start..].find("</comment>")? + body_start;
        if !attrs.contains("xml:lang") {
            return Some(unescape(rest[body_start..end].trim()));
        }
        rest = &rest[end..];
    }
    None
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

const ARCHIVES: &[&str] = &[
    "application/zip",
    "application/x-tar",
    "application/gzip",
    "application/x-gzip",
    "application/x-bzip",
    "application/x-bzip2",
    "application/x-xz",
    "application/zstd",
    "application/x-zstd",
    "application/x-7z-compressed",
    "application/x-rar",
    "application/vnd.rar",
    "application/x-compressed-tar",
    "application/x-bzip-compressed-tar",
    "application/x-bzip2-compressed-tar",
    "application/x-xz-compressed-tar",
    "application/x-zstd-compressed-tar",
    "application/x-lzma",
    "application/x-iso9660-image",
    "application/vnd.debian.binary-package",
    "application/x-rpm",
    "application/java-archive",
    "application/x-cpio",
];

const CODE: &[&str] = &[
    "application/json",
    "application/javascript",
    "application/x-shellscript",
    "application/xml",
    "application/toml",
    "application/x-yaml",
    "application/yaml",
    "application/sql",
    "application/x-perl",
    "application/x-php",
    "application/x-ruby",
    "application/x-python",
    "application/x-desktop",
    "application/schema+json",
    "application/x-ipynb+json",
    "text/html",
    "text/css",
    "text/markdown",
    "text/x-makefile",
    "text/x-cmake",
];

const DOCUMENTS: &[&str] = &[
    "application/pdf",
    "application/msword",
    "application/rtf",
    "application/epub+zip",
    "application/vnd.oasis.opendocument.text",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    "application/vnd.oasis.opendocument.presentation",
    "application/vnd.openxmlformats-officedocument.presentationml.presentation",
    "application/vnd.ms-powerpoint",
];

const SHEETS: &[&str] = &[
    "text/csv",
    "application/vnd.ms-excel",
    "application/vnd.oasis.opendocument.spreadsheet",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
];

/// The icon category of a MIME type.
pub fn category_of(mime: &str) -> Category {
    if mime.starts_with("image/") {
        Category::Image
    } else if mime.starts_with("video/") {
        Category::Video
    } else if mime.starts_with("audio/") {
        Category::Audio
    } else if ARCHIVES.contains(&mime) {
        Category::Archive
    } else if SHEETS.contains(&mime) {
        Category::Spreadsheet
    } else if DOCUMENTS.contains(&mime) {
        Category::Document
    } else if CODE.contains(&mime) || mime.starts_with("text/x-") {
        Category::Code
    } else if mime.starts_with("text/") {
        Category::Text
    } else if matches!(
        mime,
        "application/x-executable" | "application/x-sharedlib" | "application/x-appimage"
    ) {
        Category::Executable
    } else {
        Category::Other
    }
}

/// What the Type column shows for a file (folders are described by the caller).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileType {
    pub description: String,
    pub category: Category,
    pub mime: Option<String>,
}

/// The type of a regular file called `name`.
pub fn file_type(name: &[u8]) -> FileType {
    let db = db();
    match db.type_of(name) {
        Some(mime) => FileType {
            description: db
                .describe(mime)
                .map(capitalise)
                .unwrap_or_else(|| fallback(name)),
            category: category_of(mime),
            mime: Some(mime.to_string()),
        },
        None => FileType {
            description: fallback(name),
            category: Category::Other,
            mime: None,
        },
    }
}

fn capitalise(s: String) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) if f.is_lowercase() => f.to_uppercase().chain(c).collect(),
        _ => s,
    }
}

/// `XYZ file` for an unknown extension, else `File`.
fn fallback(name: &[u8]) -> String {
    match memchr_rdot(name) {
        Some(i) if i > 0 && i + 1 < name.len() && name.len() - i <= 8 => {
            format!(
                "{} file",
                String::from_utf8_lossy(&name[i + 1..]).to_uppercase()
            )
        }
        _ => "File".into(),
    }
}

fn memchr_rdot(name: &[u8]) -> Option<usize> {
    name.iter().rposition(|&b| b == b'.')
}

/// Whether a path looks like a desktop entry (TRD OPN-4).
pub fn is_desktop_entry(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "desktop")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> TypeDb {
        let mut db = TypeDb::default();
        db.add_globs2(
            b"# comment\n50:image/png:*.png\n50:application/gzip:*.gz\n\
              60:application/x-compressed-tar:*.tar.gz\n50:text/x-makefile:Makefile\n\
              50:text/x-c++src:*.C:cs\n50:text/x-csrc:*.c\n",
        );
        db
    }

    #[test]
    fn longest_extension_and_exact_names() {
        let db = sample();
        assert_eq!(db.type_of(b"a.PNG"), Some("image/png"));
        assert_eq!(
            db.type_of(b"x.tar.gz"),
            Some("application/x-compressed-tar")
        );
        assert_eq!(db.type_of(b"x.gz"), Some("application/gzip"));
        assert_eq!(db.type_of(b"Makefile"), Some("text/x-makefile"));
        assert_eq!(db.type_of(b"main.C"), Some("text/x-c++src"));
        assert_eq!(db.type_of(b"main.c"), Some("text/x-csrc"));
        assert_eq!(db.type_of(b".png"), None, "a dot file has no extension");
        assert_eq!(db.type_of(b"noext"), None);
    }

    #[test]
    fn comments_and_fallbacks() {
        let xml = r#"<mime-type type="image/png"><comment xml:lang="de">PNG-Bild</comment>
            <comment>PNG image</comment></mime-type>"#;
        assert_eq!(first_comment(xml).as_deref(), Some("PNG image"));
        assert_eq!(fallback(b"data.qqq"), "QQQ file");
        assert_eq!(fallback(b"README"), "File");
        assert_eq!(
            category_of("application/x-compressed-tar"),
            Category::Archive
        );
        assert_eq!(category_of("text/x-rust"), Category::Code);
    }

    #[test]
    fn this_machine_knows_png() {
        // shared-mime-info is installed on every desktop this targets.
        if Path::new("/usr/share/mime/globs2").exists() {
            let t = file_type(b"photo.png");
            assert_eq!(t.category, Category::Image);
            assert!(
                t.description.to_lowercase().contains("png"),
                "{}",
                t.description
            );
        }
    }
}
