//! Files on the system clipboard (TRD DND-2), through the patched GPUI Linux backend
//! (vendor/gpui_platform_linux, EVERYFILE-PATCH.md): a file list is written as
//! `text/uri-list`, `x-special/gnome-copied-files` and `application/x-kde-cutselection`,
//! so other file managers paste it, and theirs paste here.

use std::path::PathBuf;

use gpui_kit::{ClipboardEntry, ClipboardItem, ClipboardString, ExternalPaths};

/// Marks a cut. Must equal `CUT_MARKER` in vendor/gpui_platform_linux/src/linux/file_clipboard.rs.
const CUT_MARKER: &str = "x-everyfile-cut";

/// The paths one per line: what programs that take only text get.
pub fn text_of(paths: &[PathBuf]) -> String {
    paths
        .iter()
        .map(|p| p.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("\n")
}

/// A clipboard item holding `paths`, cut or copied.
pub fn file_item(paths: &[PathBuf], cut: bool) -> ClipboardItem {
    ClipboardItem {
        entries: vec![
            ClipboardEntry::ExternalPaths(ExternalPaths(paths.iter().cloned().collect())),
            ClipboardEntry::String(ClipboardString {
                text: text_of(paths),
                metadata: cut.then(|| CUT_MARKER.to_string()),
            }),
        ],
    }
}

/// The files on the clipboard and whether they were cut, if it holds files.
pub fn files_of(item: &ClipboardItem) -> Option<(Vec<PathBuf>, bool)> {
    let (mut paths, mut cut) = (Vec::new(), false);
    for entry in item.entries() {
        match entry {
            ClipboardEntry::ExternalPaths(p) => paths.extend(p.paths().iter().cloned()),
            ClipboardEntry::String(s) => cut |= s.metadata.as_deref() == Some(CUT_MARKER),
            _ => {}
        }
    }
    (!paths.is_empty()).then_some((paths, cut))
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::{file_item, files_of};

    #[test]
    fn round_trip_keeps_cut() {
        let paths = vec![PathBuf::from("/a b/c"), PathBuf::from("/d")];
        assert_eq!(
            files_of(&file_item(&paths, true)),
            Some((paths.clone(), true))
        );
        assert_eq!(files_of(&file_item(&paths, false)), Some((paths, false)));
    }
}
