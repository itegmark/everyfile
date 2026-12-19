//! Commands and their keys (TRD 5.6). Window-wide keys live in the `Explorer` context; keys
//! that would also edit text (Backspace, Enter, Ctrl+A, letters) live in `FileList`, so they
//! never fire while a text field has focus (TRD KEY-11).

use gpui_kit::*;

gpui_kit::actions!(
    everyfile,
    [
        NewTab,
        CloseTab,
        ReopenTab,
        NextTab,
        PrevTab,
        GoBack,
        GoForward,
        GoUp,
        Refresh,
        EditAddress,
        FocusSearch,
        SearchEverywhere,
        Escape,
        OpenSelected,
        OpenInNewTab,
        CopyPath,
        SelectAll,
        ToggleHidden,
        ToggleFlat,
        ToggleNavPane,
        CycleFocus,
        CycleFocusBack,
        Quit,
        ShowSettings,
        ShowAbout,
        ShowSyntax,
        ShowShortcuts,
        Rescan,
        Cut,
        Copy,
        Paste,
        Rename,
        Delete,
        DeletePermanently,
        Undo,
        Redo,
        NewFolder,
        Properties,
        NewWindow,
        RestoreFromTrash,
        EmptyTrash,
    ]
);

/// Ctrl+1 … Ctrl+8 select a tab; Ctrl+9 the last (TRD TAB-3).
#[derive(Clone, PartialEq, Debug, serde::Deserialize, gpui_kit::Action)]
#[action(namespace = everyfile, no_json)]
pub struct SelectTab(pub usize);

pub const EXPLORER: &str = "Explorer";
pub const FILE_LIST: &str = "FileList";

pub fn bind(cx: &mut App) {
    let e = Some(EXPLORER);
    let l = Some(FILE_LIST);
    let mut keys = vec![
        KeyBinding::new("ctrl-t", NewTab, e),
        KeyBinding::new("ctrl-w", CloseTab, e),
        KeyBinding::new("ctrl-shift-t", ReopenTab, e),
        KeyBinding::new("ctrl-tab", NextTab, e),
        KeyBinding::new("ctrl-shift-tab", PrevTab, e),
        KeyBinding::new("ctrl-pagedown", NextTab, e),
        KeyBinding::new("ctrl-pageup", PrevTab, e),
        KeyBinding::new("alt-left", GoBack, e),
        KeyBinding::new("alt-right", GoForward, e),
        KeyBinding::new("alt-up", GoUp, e),
        KeyBinding::new("f5", Refresh, e),
        KeyBinding::new("ctrl-r", Refresh, e),
        KeyBinding::new("ctrl-l", EditAddress, e),
        KeyBinding::new("alt-d", EditAddress, e),
        KeyBinding::new("f4", EditAddress, e),
        KeyBinding::new("ctrl-f", FocusSearch, e),
        KeyBinding::new("ctrl-e", FocusSearch, e),
        KeyBinding::new("f3", FocusSearch, e),
        KeyBinding::new("ctrl-shift-f", SearchEverywhere, e),
        KeyBinding::new("ctrl-h", ToggleHidden, e),
        KeyBinding::new("ctrl-q", Quit, e),
        KeyBinding::new("f6", CycleFocus, e),
        KeyBinding::new("shift-f6", CycleFocusBack, e),
        KeyBinding::new("ctrl-shift-c", CopyPath, e),
        KeyBinding::new("ctrl-comma", ShowSettings, e),
        KeyBinding::new("f1", ShowShortcuts, e),
        KeyBinding::new("escape", Escape, e),
        KeyBinding::new("ctrl-n", NewWindow, e),
        // List only: these keys edit text elsewhere.
        KeyBinding::new("backspace", GoBack, l),
        KeyBinding::new("enter", OpenSelected, l),
        KeyBinding::new("ctrl-enter", OpenInNewTab, l),
        KeyBinding::new("ctrl-a", SelectAll, l),
        KeyBinding::new("tab", CycleFocus, l),
        KeyBinding::new("shift-tab", CycleFocusBack, l),
        // File operations (TRD 5.6, KEY-1): list only, so text fields keep their own.
        KeyBinding::new("ctrl-x", Cut, l),
        KeyBinding::new("ctrl-c", Copy, l),
        KeyBinding::new("ctrl-v", Paste, l),
        KeyBinding::new("f2", Rename, l),
        KeyBinding::new("delete", Delete, l),
        KeyBinding::new("ctrl-d", Delete, l),
        KeyBinding::new("shift-delete", DeletePermanently, l),
        KeyBinding::new("ctrl-z", Undo, l),
        KeyBinding::new("ctrl-y", Redo, l),
        KeyBinding::new("ctrl-shift-z", Redo, l),
        KeyBinding::new("ctrl-shift-n", NewFolder, l),
        KeyBinding::new("alt-enter", Properties, l),
        KeyBinding::new("menu", gpui_kit::component::menu::ShowContextMenu, l),
    ];
    for i in 1..=9 {
        keys.push(KeyBinding::new(format!("ctrl-{i}").leak(), SelectTab(i), e));
    }
    cx.bind_keys(keys);
}
