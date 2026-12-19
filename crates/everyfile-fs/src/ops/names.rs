//! Rules for file names: what a rename accepts (TRD OPS-16), how "Keep both" numbers a copy
//! (OPS-4), what FAT, exFAT and NTFS refuse (OPS-20), and which part F2 selects.

/// Endings that count as one extension, so "Keep both" makes `a (2).tar.gz`.
const COMPOUND: [&[u8]; 9] = [
    b".tar.gz",
    b".tar.xz",
    b".tar.zst",
    b".tar.bz2",
    b".tar.lz",
    b".tar.lz4",
    b".tar.lzma",
    b".tar.br",
    b".tar.z",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NameProblem {
    Empty,
    /// `.` or `..`.
    Dots,
    Slash,
    Nul,
    /// More than 255 bytes.
    TooLong,
    /// Another item in the folder already has this name.
    Exists,
}

impl NameProblem {
    pub fn message(self) -> &'static str {
        match self {
            NameProblem::Empty => "A name is needed.",
            NameProblem::Dots => "\".\" and \"..\" cannot be used as names.",
            NameProblem::Slash => "A name cannot contain \"/\".",
            NameProblem::Nul => "A name cannot contain a NUL character.",
            NameProblem::TooLong => "The name is longer than 255 bytes.",
            NameProblem::Exists => "An item with this name already exists here.",
        }
    }
}

/// Checks a new name on its own (the caller checks [`NameProblem::Exists`]).
pub fn check(name: &[u8]) -> Result<(), NameProblem> {
    if name.is_empty() {
        Err(NameProblem::Empty)
    } else if name == b"." || name == b".." {
        Err(NameProblem::Dots)
    } else if name.contains(&b'/') {
        Err(NameProblem::Slash)
    } else if name.contains(&0) {
        Err(NameProblem::Nul)
    } else if name.len() > 255 {
        Err(NameProblem::TooLong)
    } else {
        Ok(())
    }
}

/// Whether the name makes the item hidden (a note, not an error).
pub fn is_hidden(name: &[u8]) -> bool {
    name.first() == Some(&b'.')
}

/// Splits a file name into stem and extension (with its dot). A leading dot is part of the
/// stem (`.bashrc` has no extension) and compound endings stay whole (`a` + `.tar.gz`).
pub fn split_ext(name: &[u8]) -> (&[u8], &[u8]) {
    let lower = name.to_ascii_lowercase();
    for c in COMPOUND {
        if lower.len() > c.len() && lower.ends_with(c) {
            let at = name.len() - c.len();
            return (&name[..at], &name[at..]);
        }
    }
    match name.iter().rposition(|&b| b == b'.') {
        Some(0) | None => (name, b""),
        Some(i) if i + 1 == name.len() => (name, b""),
        Some(i) => (&name[..i], &name[i..]),
    }
}

/// The name "Keep both" gives the `n`th copy: `name (n).ext`, or `name (n)` for a folder.
/// Stays within 255 bytes by shortening the stem (on a character boundary when it is
/// UTF-8).
pub fn numbered(name: &[u8], n: u32, is_dir: bool) -> Vec<u8> {
    let (stem, ext) = if is_dir {
        (name, &b""[..])
    } else {
        split_ext(name)
    };
    let suffix = format!(" ({n})");
    let room = 255usize.saturating_sub(suffix.len() + ext.len());
    let mut cut = stem.len().min(room);
    if let Ok(s) = std::str::from_utf8(stem) {
        while cut > 0 && !s.is_char_boundary(cut) {
            cut -= 1;
        }
    }
    let mut out = Vec::with_capacity(cut + suffix.len() + ext.len());
    out.extend_from_slice(&stem[..cut]);
    out.extend_from_slice(suffix.as_bytes());
    out.extend_from_slice(ext);
    out
}

/// The part of a name that F2 selects: the stem of a file, everything of a folder
/// (as character offsets in the displayed text).
pub fn rename_selection(name: &str, is_dir: bool) -> std::ops::Range<usize> {
    if is_dir {
        return 0..name.chars().count();
    }
    let (stem, _) = split_ext(name.as_bytes());
    let stem = String::from_utf8_lossy(stem);
    0..stem.chars().count()
}

/// File systems with Windows naming rules, by `statfs` magic number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limits {
    None,
    /// vfat: Windows names, no file of 4 GiB or more, case-insensitive.
    Fat,
    /// exFAT and NTFS: Windows names, case-insensitive.
    Windows,
}

impl Limits {
    pub fn of_fs_type(magic: i64) -> Limits {
        match magic {
            0x4d44 => Limits::Fat, // MSDOS_SUPER_MAGIC
            0x2011_bab0 | 0x7366_746e | 0x5346_544e => Limits::Windows, // exFAT, ntfs3, ntfs
            _ => Limits::None,
        }
    }

    pub fn case_insensitive(self) -> bool {
        self != Limits::None
    }

    /// Why `name` cannot be written here, if it cannot.
    pub fn name_problem(self, name: &[u8]) -> Option<String> {
        if self == Limits::None {
            return None;
        }
        if let Some(&c) = name
            .iter()
            .find(|&&c| c < 0x20 || br#"\:*?"<>|"#.contains(&c))
        {
            let shown = if c < 0x20 {
                "a control character".to_string()
            } else {
                format!("\"{}\"", c as char)
            };
            return Some(format!(
                "The name contains {shown}, which this drive does not allow."
            ));
        }
        if matches!(name.last(), Some(b'.') | Some(b' ')) {
            return Some(
                "The name ends with a dot or a space, which this drive does not allow.".into(),
            );
        }
        None
    }

    pub fn size_problem(self, size: u64) -> Option<String> {
        (self == Limits::Fat && size >= 1 << 32).then(|| {
            "The file is 4 GB or larger; FAT32 drives cannot store files that large.".into()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(b: &[u8]) -> &str {
        std::str::from_utf8(b).unwrap()
    }

    #[test]
    fn checks() {
        assert_eq!(check(b""), Err(NameProblem::Empty));
        assert_eq!(check(b".."), Err(NameProblem::Dots));
        assert_eq!(check(b"a/b"), Err(NameProblem::Slash));
        assert_eq!(check(b"a\0"), Err(NameProblem::Nul));
        assert_eq!(check(&[b'x'; 256]), Err(NameProblem::TooLong));
        assert_eq!(check(&[b'x'; 255]), Ok(()));
        assert_eq!(check(b".hidden"), Ok(()));
        assert!(is_hidden(b".hidden"));
    }

    #[test]
    fn extensions_and_numbers() {
        assert_eq!(split_ext(b"report.pdf"), (&b"report"[..], &b".pdf"[..]));
        assert_eq!(split_ext(b"a.tar.gz"), (&b"a"[..], &b".tar.gz"[..]));
        assert_eq!(split_ext(b".bashrc"), (&b".bashrc"[..], &b""[..]));
        assert_eq!(split_ext(b"noext"), (&b"noext"[..], &b""[..]));
        assert_eq!(split_ext(b"trailing."), (&b"trailing."[..], &b""[..]));
        assert_eq!(s(&numbered(b"a.tar.gz", 2, false)), "a (2).tar.gz");
        assert_eq!(s(&numbered(b"photo.JPG", 3, false)), "photo (3).JPG");
        assert_eq!(s(&numbered(b"v1.2", 2, true)), "v1.2 (2)");
        let long = "й".repeat(127); // 254 bytes
        let n = numbered(long.as_bytes(), 2, false);
        assert!(n.len() <= 255 && std::str::from_utf8(&n).is_ok());
        assert_eq!(rename_selection("photo.jpg", false), 0..5);
        assert_eq!(rename_selection("archive.tar.gz", false), 0..7);
        assert_eq!(rename_selection("my.folder", true), 0..9);
    }

    #[test]
    fn windows_limits() {
        let fat = Limits::of_fs_type(0x4d44);
        assert_eq!(fat, Limits::Fat);
        assert!(fat.name_problem(b"a:b").is_some());
        assert!(fat.name_problem(b"name.").is_some());
        assert!(fat.name_problem(b"fine name.txt").is_none());
        assert!(fat.size_problem(5 << 30).is_some());
        assert!(Limits::Windows.size_problem(5 << 30).is_none());
        assert!(Limits::None.name_problem(b"a:b").is_none());
    }
}
