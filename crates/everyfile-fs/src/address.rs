//! What text typed into the address bar means (TRD ADR-3, ADR-6).
//!
//! Absolute paths, `~`, `file://` URIs and paths relative to the current folder are
//! locations; anything else is a search in the current scope.

use std::path::{Component, Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Typed {
    /// A location to open (it may not exist; the caller checks on its own thread).
    Path(PathBuf),
    /// Text to search for.
    Search(String),
}

/// Interprets `text`. `exists` tells whether a relative candidate exists; it is only asked
/// about paths relative to `current`.
pub fn interpret(
    text: &str,
    current: Option<&Path>,
    home: &Path,
    exists: impl Fn(&Path) -> bool,
) -> Typed {
    let t = text.trim();
    if t.is_empty() {
        return Typed::Search(String::new());
    }
    if let Some(rest) = t.strip_prefix("file://") {
        // file:///a/b or file://localhost/a/b
        let rest = rest.strip_prefix("localhost").unwrap_or(rest);
        return Typed::Path(normalize(&PathBuf::from(percent_decode(rest))));
    }
    if t == "~" {
        return Typed::Path(home.to_path_buf());
    }
    if let Some(rest) = t.strip_prefix("~/") {
        return Typed::Path(normalize(&home.join(rest)));
    }
    if t.starts_with('/') {
        return Typed::Path(normalize(Path::new(t)));
    }
    if let Some(cur) = current {
        if t.starts_with("./") || t.starts_with("../") || t == "." || t == ".." {
            return Typed::Path(normalize(&cur.join(t)));
        }
        let candidate = cur.join(t);
        if !t.contains(char::is_whitespace) && exists(&candidate) {
            return Typed::Path(normalize(&candidate));
        }
    }
    Typed::Search(t.to_string())
}

/// Removes `.` and resolves `..` lexically, keeping symbolic links in the path (logical
/// navigation, TRD NAV-11).
pub fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::RootDir => out.push("/"),
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(n) => out.push(n),
            Component::Prefix(_) => {}
        }
    }
    if out.as_os_str().is_empty() {
        out.push("/");
    }
    out
}

fn percent_decode(s: &str) -> std::ffi::OsString {
    use std::os::unix::ffi::OsStringExt;
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    std::ffi::OsString::from_vec(out)
}

/// The path of a `file://` URI (with an empty or `localhost` host), as pasted from other
/// apps. Other schemes give `None`.
pub fn uri_to_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    let rest = rest.strip_prefix("localhost").unwrap_or(rest);
    rest.starts_with('/')
        .then(|| PathBuf::from(percent_decode(rest)))
}

/// `file://` URI of a path, percent-encoding everything outside the unreserved set.
pub fn file_uri(path: &Path) -> String {
    let mut s = String::from("file://");
    for &b in crate::path_bytes(path) {
        if b.is_ascii_alphanumeric() || b"/-_.~".contains(&b) {
            s.push(b as char);
        } else {
            s.push_str(&format!("%{b:02X}"));
        }
    }
    s
}

/// The folder part and the last-component prefix of a partly typed path, for completion
/// (TRD ADR-5): `/usr/lo` → (`/usr`, `lo`).
pub fn completion_parts(
    typed: &str,
    home: &Path,
    current: Option<&Path>,
) -> Option<(PathBuf, String)> {
    let expanded = if typed == "~" {
        return None;
    } else if let Some(rest) = typed.strip_prefix("~/") {
        home.join(rest).to_string_lossy().into_owned()
            + if rest.is_empty() || rest.ends_with('/') {
                "/"
            } else {
                ""
            }
    } else if typed.starts_with('/') {
        typed.to_string()
    } else {
        let cur = current?;
        format!("{}/{}", cur.to_string_lossy().trim_end_matches('/'), typed)
    };
    let at = expanded.rfind('/')?;
    let dir = if at == 0 { "/" } else { &expanded[..at] };
    Some((PathBuf::from(dir), expanded[at + 1..].to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interprets_paths_and_searches() {
        let home = Path::new("/home/u");
        let cur = Some(Path::new("/home/u/src"));
        let exists = |p: &Path| p == Path::new("/home/u/src/app");
        let f = |t: &str| interpret(t, cur, home, exists);
        assert_eq!(f("/etc/"), Typed::Path("/etc".into()));
        assert_eq!(f("~"), Typed::Path("/home/u".into()));
        assert_eq!(f("~/Downloads"), Typed::Path("/home/u/Downloads".into()));
        assert_eq!(f("file:///tmp/a%20b"), Typed::Path("/tmp/a b".into()));
        assert_eq!(f(".."), Typed::Path("/home/u".into()));
        assert_eq!(f("./x/../y"), Typed::Path("/home/u/src/y".into()));
        assert_eq!(f("app"), Typed::Path("/home/u/src/app".into()));
        assert_eq!(f("invoice 2024"), Typed::Search("invoice 2024".into()));
        assert_eq!(f("notthere"), Typed::Search("notthere".into()));
        assert_eq!(f("*.rs"), Typed::Search("*.rs".into()));
    }

    #[test]
    fn uris_round_trip() {
        assert_eq!(
            uri_to_path("file:///home/u/My%20File"),
            Some(PathBuf::from("/home/u/My File"))
        );
        assert_eq!(
            uri_to_path("file://localhost/tmp"),
            Some(PathBuf::from("/tmp"))
        );
        assert_eq!(uri_to_path("https://x/y"), None);
        let p = Path::new("/tmp/a b/ü#x");
        let uri = file_uri(p);
        assert_eq!(uri, "file:///tmp/a%20b/%C3%BC%23x");
        assert_eq!(
            interpret(&uri, None, Path::new("/"), |_| false),
            Typed::Path(p.into())
        );
    }

    #[test]
    fn completion() {
        let home = Path::new("/home/u");
        assert_eq!(
            completion_parts("/usr/lo", home, None),
            Some(("/usr".into(), "lo".into()))
        );
        assert_eq!(
            completion_parts("/u", home, None),
            Some(("/".into(), "u".into()))
        );
        assert_eq!(
            completion_parts("~/Do", home, None),
            Some(("/home/u".into(), "Do".into()))
        );
        assert_eq!(
            completion_parts("sr", home, Some(Path::new("/x"))),
            Some(("/x".into(), "sr".into()))
        );
    }
}
