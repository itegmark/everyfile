//! EVERYFILE PATCH: file lists on the Linux clipboard (Wayland and X11).
//!
//! Upstream `gpui_platform_linux` 0.3.0 only writes text to the clipboard and only reads text or
//! images, although `gpui::ClipboardEntry::ExternalPaths` exists in the API. This module adds the
//! formats file managers use (Nautilus, COSMIC Files, Dolphin, Thunar, ...), without changing the
//! `gpui` crate. See `EVERYFILE-PATCH.md` at the crate root.
//!
//! # Convention (no `gpui` changes needed)
//!
//! A [`ClipboardItem`] is a *file list* when it contains at least one
//! `ClipboardEntry::ExternalPaths` entry with at least one path.
//!
//! * **Cut vs copy**: the item is a *cut* when it also contains a `ClipboardEntry::String` whose
//!   metadata is exactly [`CUT_MARKER`] (`"x-everyfile-cut"`). Otherwise it is a copy.
//! * **Plain text**: other programs that ask for text get the concatenated text of the item's
//!   `String` entries; when that is empty, the paths, one per line.
//!
//! Writing such an item offers, besides the usual text types:
//! `text/uri-list` (`file://` URIs, CRLF-terminated, RFC 2483),
//! `x-special/gnome-copied-files` (`copy` or `cut`, then one URI per line, LF-separated) and,
//! for a cut only, `application/x-kde-cutselection` (`1`).
//!
//! Reading from another program prefers `x-special/gnome-copied-files`, else `text/uri-list`
//! together with `application/x-kde-cutselection` (cut when its first byte is `1`). The result
//! is an item with two entries, in this order:
//!
//! 1. `ExternalPaths(paths)`
//! 2. `String { text, metadata }`, where `text` is the source's own plain text if it offered
//!    any (so `ClipboardItem::text()` behaves exactly as before for text callers), else the
//!    paths one per line; `metadata` is `Some(CUT_MARKER)` for a cut, else `None`.
//!
//! Anything else (text, images, our own in-process item) is handled exactly as upstream.
//!
//! # Validation (ROB-3)
//!
//! Incoming data is untrusted: payloads larger than [`MAX_PAYLOAD_BYTES`] or with more than
//! [`MAX_PATHS`] URIs are rejected as a whole (a silently truncated paste would be worse than
//! none); the payload must be UTF-8; blank lines and `#` comment lines are skipped; only
//! `file://` URIs with an empty or `localhost` host are accepted; lines that do not parse, paths
//! containing NUL and paths longer than [`MAX_PATH_BYTES`] are skipped with a log line. A list
//! with no valid path is not a file list, and reading falls back to text.

use std::path::{Path, PathBuf};

use gpui::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths};
use url::Url;

/// Metadata of a `ClipboardEntry::String` that marks a file-list item as *cut* (move on paste).
pub const CUT_MARKER: &str = "x-everyfile-cut";

/// RFC 2483 URI list. Also used by drag and drop.
pub(crate) const URI_LIST_MIME_TYPE: &str = "text/uri-list";
/// GNOME / GTK file managers (and COSMIC Files, Thunar, Nemo, Caja).
pub(crate) const GNOME_COPIED_FILES_MIME_TYPE: &str = "x-special/gnome-copied-files";
/// KDE: `1` when the URIs in `text/uri-list` were cut.
pub(crate) const KDE_CUT_SELECTION_MIME_TYPE: &str = "application/x-kde-cutselection";

/// Largest incoming payload accepted for one MIME type.
pub(crate) const MAX_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;
/// Most URIs accepted in one incoming payload.
pub(crate) const MAX_PATHS: usize = 100_000;
/// Longest decoded path accepted (Linux `PATH_MAX`).
pub(crate) const MAX_PATH_BYTES: usize = 4096;

/// A list of files on the clipboard, plus whether they were cut.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct FileList {
    pub paths: Vec<PathBuf>,
    pub cut: bool,
}

/// The bytes offered for each MIME type when writing a [`FileList`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EncodedFileList {
    /// `text/uri-list`
    pub uri_list: Vec<u8>,
    /// `x-special/gnome-copied-files`
    pub gnome_copied_files: Vec<u8>,
    /// `application/x-kde-cutselection`, only for a cut.
    pub kde_cut_selection: Option<Vec<u8>>,
    /// Text types (`text/plain;charset=utf-8`, `UTF8_STRING`, `text/plain`).
    pub text: Vec<u8>,
}

impl EncodedFileList {
    /// The file MIME types to offer, in order of preference.
    pub fn mime_types(&self) -> Vec<&'static str> {
        let mut types = vec![GNOME_COPIED_FILES_MIME_TYPE, URI_LIST_MIME_TYPE];
        if self.kde_cut_selection.is_some() {
            types.push(KDE_CUT_SELECTION_MIME_TYPE);
        }
        types
    }

    /// Bytes for one of the file MIME types; `None` for any other type (the caller then sends
    /// text).
    pub fn bytes_for_file_mime(&self, mime_type: &str) -> Option<&[u8]> {
        match mime_type {
            URI_LIST_MIME_TYPE => Some(&self.uri_list),
            GNOME_COPIED_FILES_MIME_TYPE => Some(&self.gnome_copied_files),
            KDE_CUT_SELECTION_MIME_TYPE => self.kde_cut_selection.as_deref(),
            _ => None,
        }
    }
}

/// `file://` URI for an absolute path; `None` for a relative path.
fn file_uri(path: &Path) -> Option<String> {
    Url::from_file_path(path).ok().map(String::from)
}

/// Encodes a file list for every MIME type. `text` is the plain text to offer; `None` means
/// "the paths, one per line". Returns `None` when no path can be expressed as a `file://` URI.
pub(crate) fn encode_file_list(list: &FileList, text: Option<String>) -> Option<EncodedFileList> {
    let uris: Vec<String> = list
        .paths
        .iter()
        .filter_map(|path| {
            let uri = file_uri(path);
            if uri.is_none() {
                log::warn!("clipboard: not offering relative path {path:?}");
            }
            uri
        })
        .collect();
    if uris.is_empty() {
        return None;
    }

    let mut uri_list = String::new();
    for uri in &uris {
        uri_list.push_str(uri);
        uri_list.push_str("\r\n");
    }

    // Nautilus writes no trailing newline; some readers turn a trailing empty line into an
    // empty URI.
    let mut gnome = String::from(if list.cut { "cut" } else { "copy" });
    for uri in &uris {
        gnome.push('\n');
        gnome.push_str(uri);
    }

    let text = text.unwrap_or_else(|| paths_as_text(&list.paths));

    Some(EncodedFileList {
        uri_list: uri_list.into_bytes(),
        gnome_copied_files: gnome.into_bytes(),
        kde_cut_selection: list.cut.then(|| b"1".to_vec()),
        text: text.into_bytes(),
    })
}

/// The paths one per line, without a trailing newline.
pub(crate) fn paths_as_text(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|path| path.to_string_lossy())
        .collect::<Vec<_>>()
        .join("\n")
}

/// Checks size and encoding of an incoming payload.
fn payload_str<'a>(bytes: &'a [u8], mime_type: &str) -> Option<&'a str> {
    if bytes.len() > MAX_PAYLOAD_BYTES {
        log::warn!(
            "clipboard: ignoring {mime_type} of {} bytes (limit {MAX_PAYLOAD_BYTES})",
            bytes.len()
        );
        return None;
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => Some(text),
        Err(err) => {
            log::warn!("clipboard: ignoring {mime_type} that is not UTF-8: {err}");
            None
        }
    }
}

/// Parses URI lines into local paths. Skips blank lines, `#` comments and bad URIs; returns
/// `None` when there are more than [`MAX_PATHS`] URIs.
fn parse_uri_lines<'a>(lines: impl Iterator<Item = &'a str>, mime_type: &str) -> Option<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for line in lines {
        let line = line.trim_matches(|c: char| c == '\r' || c == '\0' || c.is_ascii_whitespace());
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if paths.len() == MAX_PATHS {
            log::warn!("clipboard: ignoring {mime_type} with more than {MAX_PATHS} URIs");
            return None;
        }
        let url = match Url::parse(line) {
            Ok(url) => url,
            Err(err) => {
                log::warn!("clipboard: skipping malformed URI in {mime_type}: {err}");
                continue;
            }
        };
        if url.scheme() != "file" {
            log::info!("clipboard: skipping non-file URI in {mime_type}");
            continue;
        }
        // `to_file_path` fails for a host other than empty or `localhost`.
        let Ok(path) = url.to_file_path() else {
            log::warn!("clipboard: skipping file URI with a remote host in {mime_type}");
            continue;
        };
        let raw = path.as_os_str().as_encoded_bytes();
        if raw.contains(&0) || raw.len() > MAX_PATH_BYTES || !path.is_absolute() {
            log::warn!("clipboard: skipping invalid path in {mime_type}");
            continue;
        }
        paths.push(path);
    }
    Some(paths)
}

/// Decodes `x-special/gnome-copied-files`. `None` when malformed or without a valid path.
pub(crate) fn decode_gnome_copied_files(bytes: &[u8]) -> Option<FileList> {
    let text = payload_str(bytes, GNOME_COPIED_FILES_MIME_TYPE)?;
    let mut lines = text.split('\n');
    let cut = match lines.next().map(|line| line.trim()) {
        Some("copy") => false,
        Some("cut") => true,
        _ => {
            log::warn!("clipboard: {GNOME_COPIED_FILES_MIME_TYPE} without copy/cut header");
            return None;
        }
    };
    let paths = parse_uri_lines(lines, GNOME_COPIED_FILES_MIME_TYPE)?;
    (!paths.is_empty()).then_some(FileList { paths, cut })
}

/// Decodes `text/uri-list` (accepts CRLF or LF). `None` when invalid or without a valid path.
pub(crate) fn decode_uri_list(bytes: &[u8]) -> Option<Vec<PathBuf>> {
    let text = payload_str(bytes, URI_LIST_MIME_TYPE)?;
    let paths = parse_uri_lines(text.split('\n'), URI_LIST_MIME_TYPE)?;
    (!paths.is_empty()).then_some(paths)
}

/// Decodes `application/x-kde-cutselection`: cut when the first byte is `1` (as KIO reads it).
pub(crate) fn decode_kde_cut_selection(bytes: &[u8]) -> bool {
    bytes.first() == Some(&b'1')
}

/// The file list in an item written by the app, per the convention in the module docs.
pub(crate) fn file_list_from_item(item: &ClipboardItem) -> Option<FileList> {
    let mut paths = Vec::new();
    let mut cut = false;
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(external) => {
                paths.extend(external.paths().iter().cloned())
            }
            ClipboardEntry::String(string) => {
                cut |= string.metadata.as_deref() == Some(CUT_MARKER);
            }
            _ => {}
        }
    }
    (!paths.is_empty()).then_some(FileList { paths, cut })
}

/// Encodes an item written by the app if it is a file list; `None` for any other item, which
/// the backends then handle exactly as upstream.
pub(crate) fn encode_item(item: &ClipboardItem) -> Option<EncodedFileList> {
    let list = file_list_from_item(item)?;
    let text: String = item
        .entries()
        .iter()
        .filter_map(|entry| match entry {
            ClipboardEntry::String(string) => Some(string.text().as_str()),
            _ => None,
        })
        .collect();
    encode_file_list(&list, (!text.is_empty()).then_some(text))
}

/// Builds the item returned for a file list read from another program. `text` is the plain
/// text the source offered, if any.
pub(crate) fn item_from_file_list(list: FileList, text: Option<String>) -> ClipboardItem {
    let text = text
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| paths_as_text(&list.paths));
    let mut string = ClipboardString::new(text);
    if list.cut {
        string.metadata = Some(CUT_MARKER.to_string());
    }
    ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(list.paths.into_iter().collect())),
            ClipboardEntry::String(string),
        ],
    }
}

/// Reads a file list from another program, given which MIME types it offers and a way to fetch
/// one of them. Order: `x-special/gnome-copied-files`, else `text/uri-list` with
/// `application/x-kde-cutselection`. Shared by the Wayland and X11 backends.
pub(crate) fn read_file_list(
    has_mime_type: impl Fn(&str) -> bool,
    mut read: impl FnMut(&str) -> Option<Vec<u8>>,
) -> Option<FileList> {
    if has_mime_type(GNOME_COPIED_FILES_MIME_TYPE) {
        if let Some(list) = read(GNOME_COPIED_FILES_MIME_TYPE)
            .as_deref()
            .and_then(decode_gnome_copied_files)
        {
            return Some(list);
        }
    }
    if has_mime_type(URI_LIST_MIME_TYPE) {
        let paths = read(URI_LIST_MIME_TYPE).as_deref().and_then(decode_uri_list)?;
        let cut = has_mime_type(KDE_CUT_SELECTION_MIME_TYPE)
            && read(KDE_CUT_SELECTION_MIME_TYPE)
                .as_deref()
                .is_some_and(decode_kde_cut_selection);
        return Some(FileList { paths, cut });
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(paths: &[&str], cut: bool) -> FileList {
        FileList {
            paths: paths.iter().map(PathBuf::from).collect(),
            cut,
        }
    }

    #[test]
    fn encodes_copy() {
        let encoded = encode_file_list(&list(&["/tmp/a b", "/home/u/ü.txt"], false), None).unwrap();
        assert_eq!(
            encoded.uri_list,
            b"file:///tmp/a%20b\r\nfile:///home/u/%C3%BC.txt\r\n".to_vec()
        );
        assert_eq!(
            encoded.gnome_copied_files,
            b"copy\nfile:///tmp/a%20b\nfile:///home/u/%C3%BC.txt".to_vec()
        );
        assert_eq!(encoded.kde_cut_selection, None);
        assert_eq!(encoded.text, "/tmp/a b\n/home/u/ü.txt".as_bytes().to_vec());
        assert_eq!(
            encoded.mime_types(),
            vec![GNOME_COPIED_FILES_MIME_TYPE, URI_LIST_MIME_TYPE]
        );
        assert_eq!(encoded.bytes_for_file_mime(KDE_CUT_SELECTION_MIME_TYPE), None);
        assert_eq!(encoded.bytes_for_file_mime("text/plain"), None);
    }

    #[test]
    fn encodes_cut() {
        let encoded = encode_file_list(&list(&["/x"], true), Some("custom".into())).unwrap();
        assert_eq!(encoded.gnome_copied_files, b"cut\nfile:///x".to_vec());
        assert_eq!(encoded.kde_cut_selection.as_deref(), Some(&b"1"[..]));
        assert_eq!(encoded.text, b"custom".to_vec());
        assert_eq!(
            encoded.bytes_for_file_mime(KDE_CUT_SELECTION_MIME_TYPE),
            Some(&b"1"[..])
        );
        assert!(encoded.mime_types().contains(&KDE_CUT_SELECTION_MIME_TYPE));
    }

    #[test]
    fn encode_skips_relative_paths() {
        assert_eq!(encode_file_list(&list(&["relative"], false), None), None);
        let encoded = encode_file_list(&list(&["relative", "/abs"], false), None).unwrap();
        assert_eq!(encoded.uri_list, b"file:///abs\r\n".to_vec());
    }

    #[test]
    fn encodes_non_utf8_path() {
        use std::os::unix::ffi::OsStrExt;
        let path = PathBuf::from(std::ffi::OsStr::from_bytes(b"/tmp/\xff"));
        let encoded = encode_file_list(
            &FileList {
                paths: vec![path.clone()],
                cut: false,
            },
            None,
        )
        .unwrap();
        assert_eq!(encoded.uri_list, b"file:///tmp/%FF\r\n".to_vec());
        assert_eq!(decode_uri_list(&encoded.uri_list), Some(vec![path]));
    }

    #[test]
    fn round_trips() {
        for cut in [false, true] {
            let original = list(&["/tmp/a b", "/tmp/#hash", "/tmp/100%", "/tmp/new\nline"], cut);
            let encoded = encode_file_list(&original, None).unwrap();
            assert_eq!(
                decode_gnome_copied_files(&encoded.gnome_copied_files),
                Some(original.clone())
            );
            assert_eq!(decode_uri_list(&encoded.uri_list), Some(original.paths.clone()));
            assert_eq!(
                encoded
                    .kde_cut_selection
                    .as_deref()
                    .is_some_and(decode_kde_cut_selection),
                cut
            );
        }
    }

    #[test]
    fn decodes_gnome_variants() {
        // Trailing newline, CRLF, localhost host.
        assert_eq!(
            decode_gnome_copied_files(b"cut\r\nfile:///a\r\nfile://localhost/b\n"),
            Some(list(&["/a", "/b"], true))
        );
        assert_eq!(decode_gnome_copied_files(b"move\nfile:///a"), None);
        assert_eq!(decode_gnome_copied_files(b"copy"), None);
        assert_eq!(decode_gnome_copied_files(b"copy\n"), None);
        assert_eq!(decode_gnome_copied_files(b""), None);
    }

    #[test]
    fn decode_ignores_bad_lines() {
        let input = b"# comment\r\n\
            file:///ok\r\n\
            http://example.com/x\r\n\
            file://otherhost/share/x\r\n\
            not a uri\r\n\
            file:///bad%00nul\r\n\
            \r\n\
            file:///ok2\r\n";
        assert_eq!(
            decode_uri_list(input),
            Some(vec![PathBuf::from("/ok"), PathBuf::from("/ok2")])
        );
        assert_eq!(decode_uri_list(b"http://example.com/\r\n"), None);
        assert_eq!(decode_uri_list(b"\xff\xfe"), None);
        let long = format!("file:///{}", "a".repeat(MAX_PATH_BYTES + 1));
        assert_eq!(decode_uri_list(long.as_bytes()), None);
    }

    #[test]
    fn decode_enforces_limits() {
        let too_many = "file:///a\n".repeat(MAX_PATHS + 1);
        assert_eq!(decode_uri_list(too_many.as_bytes()), None);
        let at_limit = "file:///a\n".repeat(MAX_PATHS);
        assert_eq!(decode_uri_list(at_limit.as_bytes()).map(|p| p.len()), Some(MAX_PATHS));
        let too_big = vec![b'#'; MAX_PAYLOAD_BYTES + 1];
        assert_eq!(decode_uri_list(&too_big), None);
        assert_eq!(decode_gnome_copied_files(&too_big), None);
    }

    #[test]
    fn decodes_kde_cut() {
        assert!(decode_kde_cut_selection(b"1"));
        assert!(decode_kde_cut_selection(b"1\n"));
        assert!(!decode_kde_cut_selection(b"0"));
        assert!(!decode_kde_cut_selection(b""));
    }

    #[test]
    fn read_prefers_gnome_then_uri_list_with_kde_cut() {
        let offered = |types: &'static [&'static str]| move |m: &str| types.contains(&m);
        let source = |m: &str| -> Option<Vec<u8>> {
            Some(match m {
                GNOME_COPIED_FILES_MIME_TYPE => b"copy\nfile:///g".to_vec(),
                URI_LIST_MIME_TYPE => b"file:///u\r\n".to_vec(),
                KDE_CUT_SELECTION_MIME_TYPE => b"1".to_vec(),
                _ => return None,
            })
        };
        assert_eq!(
            read_file_list(
                offered(&[GNOME_COPIED_FILES_MIME_TYPE, URI_LIST_MIME_TYPE]),
                source
            ),
            Some(list(&["/g"], false))
        );
        assert_eq!(
            read_file_list(
                offered(&[URI_LIST_MIME_TYPE, KDE_CUT_SELECTION_MIME_TYPE]),
                source
            ),
            Some(list(&["/u"], true))
        );
        assert_eq!(
            read_file_list(offered(&[URI_LIST_MIME_TYPE]), source),
            Some(list(&["/u"], false))
        );
        // A malformed gnome payload falls back to the URI list.
        let bad_gnome = |m: &str| -> Option<Vec<u8>> {
            match m {
                GNOME_COPIED_FILES_MIME_TYPE => Some(b"garbage".to_vec()),
                _ => source(m),
            }
        };
        assert_eq!(
            read_file_list(
                offered(&[GNOME_COPIED_FILES_MIME_TYPE, URI_LIST_MIME_TYPE]),
                bad_gnome
            ),
            Some(list(&["/u"], false))
        );
        assert_eq!(read_file_list(offered(&["text/plain"]), source), None);
    }

    #[test]
    fn item_convention_round_trips() {
        let copy = item_from_file_list(list(&["/a", "/b"], false), None);
        assert_eq!(copy.text().as_deref(), Some("/a\n/b"));
        assert_eq!(file_list_from_item(&copy), Some(list(&["/a", "/b"], false)));

        let cut = item_from_file_list(list(&["/a"], true), Some("source text".into()));
        assert_eq!(cut.text().as_deref(), Some("source text"));
        assert_eq!(file_list_from_item(&cut), Some(list(&["/a"], true)));
        let encoded = encode_item(&cut).unwrap();
        assert_eq!(encoded.gnome_copied_files, b"cut\nfile:///a".to_vec());
        assert_eq!(encoded.text, b"source text".to_vec());

        // Plain text and images are not file lists.
        assert_eq!(file_list_from_item(&ClipboardItem::new_string("/a".into())), None);
        assert_eq!(
            encode_item(&ClipboardItem::new_string_with_metadata(
                "x".into(),
                CUT_MARKER.into()
            )),
            None
        );

        // An app item with only paths and the marker (empty text) offers the paths as text.
        let app_item = ClipboardItem {
            entries: vec![
                ClipboardEntry::ExternalPaths(ExternalPaths(
                    [PathBuf::from("/x"), PathBuf::from("/y")].into_iter().collect(),
                )),
                ClipboardEntry::String(ClipboardString {
                    text: String::new(),
                    metadata: Some(CUT_MARKER.into()),
                }),
            ],
        };
        let encoded = encode_item(&app_item).unwrap();
        assert_eq!(encoded.text, b"/x\n/y".to_vec());
        assert_eq!(encoded.kde_cut_selection.as_deref(), Some(&b"1"[..]));
    }
}
