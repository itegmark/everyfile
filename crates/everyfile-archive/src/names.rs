//! Formats, names and entry paths: format detection (TRD OPS-18), the folder name for
//! Extract to "name/" (CTX-4), the default archive name, "Keep both" names (OPS-4), and the
//! check that turns an entry name into a safe relative path (OPS-21).

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

use crate::Error;

/// An archive format that can be extracted (TRD OPS-18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Format {
    Zip,
    Tar,
    TarGz,
    TarXz,
    TarZst,
    TarBz2,
}

/// An archive format that can be created (TRD OPS-18).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CompressFormat {
    /// Zip with deflate.
    Zip,
    /// Tar compressed with zstd.
    TarZst,
    /// Tar compressed with gzip.
    TarGz,
}

impl Format {
    /// The usual file name extension, with its leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            Format::Zip => ".zip",
            Format::Tar => ".tar",
            Format::TarGz => ".tar.gz",
            Format::TarXz => ".tar.xz",
            Format::TarZst => ".tar.zst",
            Format::TarBz2 => ".tar.bz2",
        }
    }
}

impl CompressFormat {
    /// The file name extension, with its leading dot.
    pub fn extension(self) -> &'static str {
        match self {
            CompressFormat::Zip => ".zip",
            CompressFormat::TarZst => ".tar.zst",
            CompressFormat::TarGz => ".tar.gz",
        }
    }
}

/// Extensions recognised as archives, longest first so `.tar.gz` wins over `.gz`.
const EXTENSIONS: &[(&str, Format)] = &[
    (".tar.zstd", Format::TarZst),
    (".tar.bz2", Format::TarBz2),
    (".tar.zst", Format::TarZst),
    (".tar.gz", Format::TarGz),
    (".tar.xz", Format::TarXz),
    (".tbz2", Format::TarBz2),
    (".tzst", Format::TarZst),
    (".tbz", Format::TarBz2),
    (".tgz", Format::TarGz),
    (".txz", Format::TarXz),
    (".tar", Format::Tar),
    (".zip", Format::Zip),
];

/// Compound extensions kept together when a name gets a number (`a (2).tar.gz`, OPS-4).
const COMPOUND: &[&str] = &[
    ".tar.zstd",
    ".tar.bz2",
    ".tar.zst",
    ".tar.gz",
    ".tar.xz",
    ".tar.lz",
    ".tar.lzma",
    ".tar.Z",
];

fn ends_with_ignore_case(name: &[u8], ext: &str) -> bool {
    name.len() >= ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
}

/// The format named by a file name's extension.
pub fn format_from_name(name: &OsStr) -> Option<Format> {
    let b = name.as_bytes();
    EXTENSIONS
        .iter()
        .find(|(ext, _)| ends_with_ignore_case(b, ext))
        .map(|&(_, f)| f)
}

/// The format told by the first bytes of a file: zip, gzip, xz, zstd, bzip2 or a ustar
/// header. Compressed streams are taken to hold a tar archive.
pub fn format_from_magic(head: &[u8]) -> Option<Format> {
    if head.starts_with(b"PK\x03\x04")
        || head.starts_with(b"PK\x05\x06")
        || head.starts_with(b"PK\x07\x08")
    {
        Some(Format::Zip)
    } else if head.starts_with(&[0x1f, 0x8b]) {
        Some(Format::TarGz)
    } else if head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0]) {
        Some(Format::TarXz)
    } else if head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        Some(Format::TarZst)
    } else if head.len() >= 4 && head.starts_with(b"BZh") && (b'1'..=b'9').contains(&head[3]) {
        Some(Format::TarBz2)
    } else if head.get(257..262) == Some(b"ustar") {
        Some(Format::Tar)
    } else {
        None
    }
}

/// Detects an archive's format: by its first bytes, else by its extension (old tar files
/// carry no magic). Errors with [`Error::UnknownFormat`] when neither tells.
pub fn detect_format(archive: &Path) -> Result<Format, Error> {
    let mut f = File::open(archive)?;
    let mut head = [0u8; 512];
    let mut n = 0;
    while n < head.len() {
        match f.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    format_from_magic(&head[..n])
        .or_else(|| archive.file_name().and_then(format_from_name))
        .ok_or(Error::UnknownFormat)
}

/// The folder name for Extract to "name/" (TRD CTX-4): the archive's name without its
/// archive extension, compound ones included (`a.tar.gz` → `a`, `b.zip` → `b`). A name that
/// would be empty becomes `Archive`.
pub fn suggested_folder_name(archive: &Path) -> OsString {
    let Some(name) = archive.file_name() else {
        return OsString::from("Archive");
    };
    let b = name.as_bytes();
    let stem = EXTENSIONS
        .iter()
        .find(|(ext, _)| ends_with_ignore_case(b, ext))
        .map(|(ext, _)| &b[..b.len() - ext.len()])
        .unwrap_or(b);
    if stem.is_empty() || stem == b"." || stem == b".." {
        OsString::from("Archive")
    } else {
        OsString::from_vec(stem.to_vec())
    }
}

/// The default name for a new archive (TRD OPS-18): one item gives `name.zip` (its whole
/// name, so `report.pdf` gives `report.pdf.zip`), several give `Archive.zip`.
pub fn default_archive_name(items: &[PathBuf], format: CompressFormat) -> OsString {
    let mut out = match items {
        [one] => one
            .file_name()
            .map(|n| n.to_os_string())
            .unwrap_or_else(|| OsString::from("Archive")),
        _ => OsString::from("Archive"),
    };
    out.push(format.extension());
    out
}

/// The name for "Keep both" (TRD OPS-4): `name (n).ext`, keeping compound extensions
/// together (`a (2).tar.gz`) and treating a leading dot as part of the name (`.bashrc (2)`).
pub fn keep_both_name(name: &OsStr, n: u32) -> OsString {
    let b = name.as_bytes();
    let split = COMPOUND
        .iter()
        .find(|ext| b.len() > ext.len() && ends_with_ignore_case(b, ext))
        .map(|ext| b.len() - ext.len())
        .or_else(|| {
            b.iter()
                .rposition(|&c| c == b'.')
                .filter(|&i| i > 0 && i + 1 < b.len())
        })
        .unwrap_or(b.len());
    let mut out = b[..split].to_vec();
    out.extend_from_slice(format!(" ({n})").as_bytes());
    out.extend_from_slice(&b[split..]);
    OsString::from_vec(out)
}

/// Turns an entry name from an archive into a relative path with `/` between components,
/// dropping empty and `.` components. Refuses absolute names, `..` components and NUL bytes
/// (TRD OPS-21); the text says why. An empty result means the target folder itself.
pub(crate) fn clean_entry_path(raw: &[u8]) -> Result<Vec<u8>, &'static str> {
    if raw.is_empty() {
        return Err("the entry has no name");
    }
    if raw.contains(&0) {
        return Err("the name contains a NUL byte");
    }
    if raw[0] == b'/' {
        return Err("absolute paths are not extracted");
    }
    let mut out = Vec::with_capacity(raw.len());
    for comp in raw.split(|&b| b == b'/') {
        match comp {
            b"" | b"." => {}
            b".." => return Err("paths containing \"..\" are not extracted"),
            c => {
                if !out.is_empty() {
                    out.push(b'/');
                }
                out.extend_from_slice(c);
            }
        }
    }
    Ok(out)
}

/// Splits a cleaned path into its folder and last name.
pub(crate) fn split_last(path: &[u8]) -> (&[u8], &[u8]) {
    match path.iter().rposition(|&b| b == b'/') {
        Some(i) => (&path[..i], &path[i + 1..]),
        None => (&[], path),
    }
}

pub(crate) fn path_from_bytes(b: &[u8]) -> PathBuf {
    PathBuf::from(OsStr::from_bytes(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn folder_names() {
        let s = |p: &str| suggested_folder_name(Path::new(p));
        assert_eq!(s("/x/a.tar.gz"), "a");
        assert_eq!(s("a.TGZ"), "a");
        assert_eq!(s("b.zip"), "b");
        assert_eq!(s("c.d.tar.zst"), "c.d");
        assert_eq!(s("e.tar"), "e");
        assert_eq!(s("noext"), "noext");
        assert_eq!(s(".zip"), "Archive");
    }

    #[test]
    fn archive_names() {
        let one = [PathBuf::from("/a/report.pdf")];
        assert_eq!(
            default_archive_name(&one, CompressFormat::Zip),
            "report.pdf.zip"
        );
        let two = [PathBuf::from("/a/x"), PathBuf::from("/a/y")];
        assert_eq!(
            default_archive_name(&two, CompressFormat::TarZst),
            "Archive.tar.zst"
        );
    }

    #[test]
    fn keep_both() {
        let k = |n: &str| keep_both_name(OsStr::new(n), 2);
        assert_eq!(k("a.tar.gz"), "a (2).tar.gz");
        assert_eq!(k("photo.jpg"), "photo (2).jpg");
        assert_eq!(k(".bashrc"), ".bashrc (2)");
        assert_eq!(k("folder"), "folder (2)");
        assert_eq!(k("trailing."), "trailing. (2)");
    }

    #[test]
    fn magic_and_extension() {
        assert_eq!(format_from_magic(b"PK\x03\x04rest"), Some(Format::Zip));
        assert_eq!(format_from_magic(&[0x1f, 0x8b, 8]), Some(Format::TarGz));
        assert_eq!(format_from_magic(b"BZh9"), Some(Format::TarBz2));
        assert_eq!(format_from_magic(b"hello"), None);
        assert_eq!(
            format_from_name(OsStr::new("x.TAR.XZ")),
            Some(Format::TarXz)
        );
        assert_eq!(format_from_name(OsStr::new("x.tbz2")), Some(Format::TarBz2));
        assert_eq!(format_from_name(OsStr::new("x.txt")), None);
    }

    #[test]
    fn entry_paths() {
        assert_eq!(clean_entry_path(b"./a//b/./c").unwrap(), b"a/b/c");
        assert_eq!(clean_entry_path(b"dir/").unwrap(), b"dir");
        assert_eq!(clean_entry_path(b"./").unwrap(), b"");
        assert!(clean_entry_path(b"/etc/passwd").is_err());
        assert!(clean_entry_path(b"a/../../b").is_err());
        assert!(clean_entry_path(b"..").is_err());
        assert!(clean_entry_path(b"a\0b").is_err());
        assert!(clean_entry_path(b"").is_err());
        assert_eq!(split_last(b"a/b/c"), (&b"a/b"[..], &b"c"[..]));
        assert_eq!(split_last(b"c"), (&b""[..], &b"c"[..]));
    }
}
