//! Icons: GPUI Kit's default set plus the extra Lucide icons Everyfile draws. Only the
//! listed SVGs are embedded.

use std::borrow::Cow;

use gpui_kit::*;

gpui_kit::assets::icon_assets!(
    ExtraIcons,
    [
        ArchiveRestore,
        ArrowUpDown,
        ClipboardPaste,
        FilePlus,
        FolderPlus,
        Pencil,
        Scissors,
        Trash,
        Download,
        FileArchive,
        FileCode,
        FileImage,
        FileMusic,
        FileSpreadsheet,
        FileSymlink,
        FileVideoCamera,
        House,
        Image,
        Link,
        Monitor,
        Music,
        Rows3,
        Terminal,
        Usb,
        Video,
        X
    ]
);

pub struct AppAssets;

impl AssetSource for AppAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if let Some(bytes) = ExtraIcons.load(path)? {
            return Ok(Some(bytes));
        }
        gpui_kit::assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut paths = gpui_kit::assets::Assets.list(path)?;
        paths.extend(ExtraIcons.list(path)?);
        paths.sort();
        paths.dedup();
        Ok(paths)
    }
}
