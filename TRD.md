# Everyfile — Technical Requirements Document

| | |
|---|---|
| Status | Draft 5: M1 to M4 built and published as Everyfile 0.3.0 (9.5); M2 to M4 await the owner's trial (9.1 to 9.4) |
| Date | 2026-12-20 |
| Product name | Everyfile |
| Repository | <https://github.com/itegmark/everyfile> |
| Earlier name | Everywhere: the project was renamed Everyfile before its first public release (R10). It replaces a search-only egui app, also called Everywhere, which is deprecated. |

## 1. Summary

Everyfile is a file explorer for Linux with instant whole-disk search built in. It combines two
things in one application:

1. **The file explorer workflow of Windows 11**: a navigation pane with pinned folders and a
   folder tree, tabs, a clickable and typeable address bar, a details view, a full right-click
   menu, and copy and move with progress, conflict handling and undo.
2. **Everything the old search-only app does**: an in-memory index of every file name, searched on
   each keystroke in about a millisecond, with its query syntax and its `ew` command.

The window is rebuilt on GPUI. The engine crate of the old project is carried over and
extended.

## 2. Background and fixed decisions

These decisions were made by the project owner and are not open for the review to reverse. The
review may record a disagreement in section 14.

| # | Decision |
|---|---|
| D1 | The UI toolkit is GPUI (<https://github.com/zed-industries/gpui>), not egui. |
| D2 | The old egui Everywhere is deprecated. The new project is one application that does both search and file management. |
| D3 | Direction is "Explorer plus instant search": a familiar Windows 11 layout, powered by the index. It is neither a strict clone nor a search-only tool. |
| D4 | Linux only. |
| D5 | Open source, Apache-2.0, same as the old project. |
| D6 | The priorities come from the owner's answers: navigation pane, tabs, address bar, details view, right-click menu, copy and move. The preview pane and a Home page with recent files were not chosen and are out of 1.0. |
| D7 | The owner rejected Dolphin and COSMIC Files for three reasons: look and density, behaviour that differs from Windows habits, and missing features. Each is a requirement area here (5.15, 5.6 and the whole of section 5). |

### 2.1 Top ten features and where they are specified

| # | Feature | Section |
|---|---|---|
| 1 | Navigation pane: pins, drives, folder tree | 5.2 |
| 2 | Tabs | 5.3 |
| 3 | Address bar | 5.4 |
| 4 | Details view | 5.5 |
| 5 | Windows selection, keyboard and mouse habits | 5.6 |
| 6 | Right-click menu | 5.7 |
| 7 | Copy and move with progress, conflicts and undo | 5.8 |
| 8 | Instant search in place | 5.10 |
| 9 | Drag and drop and clipboard, inside the app and with other apps | 5.12 |
| 10 | Drives and devices | 5.13 |

Three features go beyond Windows and come from the index: folder sizes in the Size column, a
flat view of any subtree, and an address bar that also accepts a search (5.11, 5.4).

## 3. Goals and non-goals

### 3.1 Goals

- G1. A daily-driver file explorer on Pop!_OS and Ubuntu that a Windows 11 user can operate
  from muscle memory.
- G2. Search parity with the old Everywhere: same syntax, same speed, same `ew` command.
- G3. A clean, compact look: quiet neutral surfaces, one accent colour, no toolbar clutter.
- G4. The window never freezes: no file system call runs on the UI thread.
- G5. File operations never lose data silently: every destructive step is either undoable or
  confirmed.

### 3.2 Non-goals for 1.0

- Windows or macOS builds.
- A pixel copy of Windows File Explorer, or any use of Microsoft's icons or artwork. The
  workflow is the model; the look is Everyfile's own.
- Preview pane, Home page with recent files, icon or thumbnail grid view (see "Later" in
  section 9).
- Connecting to network servers (SMB, SFTP, WebDAV) from inside the app. Mounts that already
  exist are browsable like any folder.
- Searching file contents.
- File operations that need root.
- Plugins or scripting.

## 4. Platform and dependencies

### 4.1 Target platform

| Item | Requirement |
|---|---|
| Primary target | Pop!_OS 26.04 with COSMIC on Wayland (the reference machine) |
| Also supported | Ubuntu 26.04 with GNOME on Wayland |
| Secondary | X11 sessions. Everything works except dragging files out to other apps: GPUI 0.3.0's X11 backend does not implement it (4.2.1, R2). Files dropped in from other apps work on X11. |
| Architecture | x86-64. aarch64 must build; it is not tested. |
| Graphics | GPUI 0.3.0 renders through wgpu 31, with Vulkan or, where Vulkan is not usable, OpenGL ES through EGL. A GPU driver is required (Mesa is enough); software rendering is not a target. |
| Window decorations | GPUI negotiates server-side decorations through `xdg-decoration` where the compositor offers it and falls back to client-side ones. Everyfile always requests client-side decorations, so the tab strip can share the title-bar row (WIN-3). GNOME offers no server-side decorations to Wayland clients in any case. |
| Privileges | The app runs as the user. The only privileged part is the optional index watcher of M4 (7.6). |

### 4.2 Toolkit, checked on 2026-12-20

| Crate | Version | Licence | Role |
|---|---|---|---|
| `gpui` | 0.3.0 | Apache-2.0 | UI framework. Pre-1.0: releases can break the API. No minimum Rust version is promised; it tracks latest stable. |
| `gpui_platform`, `gpui_platform_linux`, `gpui_renderer_wgpu` | 0.3.0 | Apache-2.0 | OS backend (Wayland and X11 features) and renderer. Move together with `gpui`. |
| `gpui-kit` | 1.0.0 | Apache-2.0 | Component library from Longbridge (formerly gpui-component). The one crate the application lists; `use gpui_kit::*` is GPUI. |
| `gpui-component`, `gpui-base` | 1.0.0 | Apache-2.0 | Parts of GPUI Kit: styled components, and behaviour. |
| `gpui-kit-assets` | 1.0.0 | Apache-2.0; icons ISC | Bundled Lucide icons. |

What `gpui-kit` 1.0.0 pulls in (from its manifest): `gpui =0.3.0`; `gpui_platform =0.3.0` with
`wayland`, `font-kit` and `runtime_shaders` always on; `gpui-base`, `gpui-component` and
`gpui-kit-assets` as `^1.0.0`; `gpui-pre-macros =0.3.16`. Default features: `gpui-pre`,
`component`, `assets`, `x11`, `web-threads` (the last affects web builds only). An optional
`gpui-fast` feature swaps in a different GPUI build ("GPUI Fast"); this project does not use it.

Requirements:

- DEP-1. `gpui-kit` is pinned exactly (`=1.0.0`) and `Cargo.lock` is committed; the lock file
  pins the Kit's caret dependencies, and running `cargo update` on any GPUI or Kit crate counts
  as a toolkit upgrade. A toolkit upgrade is a change of its own, never mixed with feature
  work, and must pass the full check suite and the manual test list of section 10.
- DEP-2. Dependency setup, settled from the crate sources:
  `gpui-kit = { version = "=1.0.0", default-features = false, features = ["gpui-pre",
  "component", "assets", "x11"] }`, and the same with `"test-support"` added under
  `[dev-dependencies]`. Wayland is always on through the Kit; `x11` adds the X11 backend.
  `gpui` and `gpui_platform` are not listed directly; where GPUI macros need the crate name
  `gpui`, the Kit is aliased (`extern crate gpui_kit as gpui;`), as the Kit's source documents.
  The trial (T1) confirms it builds.
- DEP-3. Code that does not draw (file operations, trash, watching, devices, MIME types,
  clipboard payloads, the index) must not depend on GPUI. This keeps a toolkit change or a
  breaking GPUI release from touching it (7.1).
- DEP-4. The `[patch.crates-io]` entries GPUI's README recommends for Linux are applied,
  pinned by revision: `calloop` (caps idle callbacks so a flood of them cannot starve input,
  relevant to streamed listings and results) and `khronos-egl` (an error instead of a panic on
  some EGL drivers). See Q13.

#### 4.2.1 What GPUI 0.3.0 provides on Linux

Read in the published crate sources (`gpui`, `gpui_platform_linux`, `gpui_renderer_wgpu`
0.3.0). Behaviour at run time is still checked in the trial.

| Area | What the code does | Where |
|---|---|---|
| Outbound file drag | Wayland only. An element calls `on_drag(value, …)` and then `external_drag_payload(\|v, window, cx\| Some(ExternalDragPayload::Files(FileDragPaths::new([(path, is_dir)]))))`. When the pointer leaves the window with the left button held, GPUI hands the drag to the compositor and the internal drag ends. It offers `text/uri-list` only, with actions Copy and Move, and no drag image. X11: `can_start_external_drag` is false. | `gpui/src/elements/div.rs`, `window.rs`; `wayland/client.rs` `start_external_drag` |
| Inbound file drop | Wayland accepts `text/uri-list` only and always answers with action Copy; X11 uses XDND. Events `FileDropEvent::{Entered, Pending, Submit, Exited}` carry `ExternalPaths`. | `wayland/client.rs`, `x11/client.rs`, `gpui/src/interactive.rs` |
| Clipboard | Write offers text only (`text/plain;charset=utf-8`, `UTF8_STRING`, `text/plain`, plus a private `pid/<pid>` type that marks the app's own data). Read returns text or an image. `ClipboardEntry::ExternalPaths` exists in the API, but neither Linux backend writes or reads it, and no other MIME type can be set. In-process reads return the item as written, metadata included. | `wayland/clipboard.rs`, `wayland/client.rs` `write_to_clipboard`, `x11/clipboard.rs` |
| Lists | `uniform_list` (one row height; row positions computed in f64; an upstream test scrolls 10,000,000 rows of 24 px) and `list` (variable heights). Scroll offsets are f32: at 1.5 million 24 px rows (36 M px) the offset moves in 4 px steps. | `gpui/src/elements/uniform_list.rs`, `list.rs` |
| Accessibility | AccessKit, with the AT-SPI adapter `accesskit_unix` 0.22 on Wayland and X11. | `gpui_platform_linux` manifest |
| Executors | Foreground: the main thread's calloop loop. Background: one thread per CPU plus a timer thread, shared with GPUI's own work (such as reading drop data). | `linux/dispatcher.rs` |
| D-Bus and async | Already in the dependency tree: `ashpd` 0.13 with `async-io` (zbus 5), `accesskit_unix`, `notify-rust`, `oo7` (zbus 6), `smol` 2. A native build pulls no tokio. | manifests, `gpui-kit` `Cargo.lock` |
| Dark or light | The portal's `color-scheme` is read and watched; windows get it as their appearance. | `linux/xdg_desktop_portal.rs` |
| Launching | `open_url`, `open_with_system` and `reveal_path` run the `open` crate's commands (such as `xdg-open`) and fall back to the OpenURI portal, passing an `XDG_ACTIVATION_TOKEN`. There is no public call that hands an app a token for processes it starts itself. | `linux/platform.rs` |
| Input | Mouse buttons 4 and 5 arrive as `MouseButton::Navigate(Back/Forward)`. Element drags start on the left button only; `App::stop_active_drag` cancels one. | `interactive.rs`, `div.rs`, `app.rs` |
| Tests | `test-support`: `TestAppContext`, `VisualTestContext`, test windows (they record outbound drags). The Kit adds `#[gpui_kit::test]`, headless windows, simulated input and element snapshots. | `gpui/src/platform/test`, `gpui-kit` README |

GPUI Kit 1.0.0 modules the design uses (from `gpui-component` sources): `table` (DataTable:
sortable, resizable and movable columns, fit-to-content on double-click of a header edge, a
context menu per row, labels for screen readers; its own selection is single-row, and a
delegate may keep its own multi-row selection), `tree` (virtualised; the whole item tree is
supplied and replaced on change; single selection), `virtual_list`, `list`, `tab`, `dock`,
`resizable`, `sidebar`, `status_bar`, `toolbar`, `title_bar`, `window_border`, `menu`
(context, dropdown and popup menus with submenus), `breadcrumb`, `input`, `dialog`, `popover`,
`notification`, `progress`, `tooltip`, `kbd`, `command`, `setting`, `theme`, `icon`. Not in
the Kit, so built here: the multi-row selection model, rubber-band selection, the address
bar's edit mode with completion and overflow menu, inline rename in a row, and file drag
sources and drop targets.

### 4.3 Build prerequisites

GPUI's CI (`.github/actions/linux-deps/action.yml` on the main branch) installs these packages
on Ubuntu with `--no-install-recommends`; the project documents the same list:

```
build-essential libfontconfig-dev libwayland-dev libx11-xcb-dev libxcb-randr0-dev
libxcb-xfixes0-dev libxkbcommon-dev libxkbcommon-x11-dev mesa-vulkan-drivers pkg-config
```

On the development machine only `build-essential` and `libvulkan1` were installed on
2026-12-20, and `pkg-config` is absent. Installing the list with `sudo apt install` is a
prerequisite of the trial and needs the owner.

Rust: the current stable toolchain (1.100.1 on the development machine). The project's
`rust-version` is raised whenever a GPUI upgrade needs it.

## 5. Functional requirements

Priority is the milestone in which a requirement must be complete: **M1** to **M4** (section 9),
or **Later** (wanted, not in 1.0). Each requirement is written so that it can be tested.

### 5.1 Window layout

| ID | Requirement | Pri |
|---|---|---|
| WIN-1 | One window holds, from top to bottom: the title-bar row with the tab strip; a row with Back, Forward, Up, Refresh, the address bar and the search box; a command bar; the navigation pane on the left and the file list on the right; a status bar. | M1 |
| WIN-2 | The divider between navigation pane and file list is draggable, its position is remembered, and the pane can be hidden. | M1 |
| WIN-3 | The app draws its own title bar (client-side decorations; Kit `title_bar` and `window_border`) on COSMIC, GNOME and X11, with the tabs in that row as in Windows 11. Dragging empty title-bar space moves the window, double-click maximises, right-click opens the window menu, edges and corners resize, and the compositor's tiling works. | M1 |
| WIN-4 | There is no classic menu bar. Commands that do not fit the command bar are in a "…" menu that ends its row of commands, directly after View, where Windows 11 has "See more". (Until 2026-12-20 it sat at the window's far right edge, away from every other command, and the owner did not find it.) | M1 |
| WIN-5 | The status bar shows: number of items; number and total size of selected items; in search, result count and search time; index state (loading, scanning with entry count, age, or failure); a warning when the settings file has errors; free space of the current volume. | M1 |
| WIN-6 | Several windows can be open (Ctrl+N). They are one process and share one index, one operation queue, one undo history and one in-app clipboard. | M2 |
| WIN-7 | The "…" menu holds Search syntax (the old app's syntax table), Keyboard shortcuts, Settings and About (version, settings and index file paths, entry and folder counts, index memory, last scan timings), as the old app's Help and File menus do. | M1 |

### 5.2 Navigation pane

| ID | Requirement | Pri |
|---|---|---|
| NAV-1 | Sections, in order: **Pinned**, **Everyfile** (search across all indexed roots), **Devices**, **Trash**. | M1 (Trash M2) |
| NAV-2 | Pinned starts with the user's home folder and the XDG user folders that exist (Desktop, Documents, Downloads, Pictures, Music, Videos), read from `xdg-user-dirs`. | M1 |
| NAV-3 | The user can pin a folder (context menu, or dropping it on the section), unpin, rename the label and reorder by dragging. Pins persist. | M1 (drop M2) |
| NAV-4 | Devices lists the volumes of DEV-1, with name, an icon by kind and, for removable media, an eject button. | M1 list, M3 eject |
| NAV-5 | Every pinned folder and every device is the root of an expandable folder tree. Children load on expand, in the background; the tree shows folders only. | M1 |
| NAV-6 | The tree follows the file list: when the current folder changes, the matching node is revealed and highlighted. A setting turns this off. | M1 |
| NAV-7 | Clicking a node opens it in the current tab; middle-click or Ctrl+click opens it in a new tab. | M1 |
| NAV-8 | Tree nodes, pins and devices are drop targets for files (5.12). | M2 |
| NAV-9 | Expanded nodes stay in step with the disk through the same watching as the file list (7.4). | M1 |
| NAV-10 | On first run, existing GTK bookmarks (`~/.config/gtk-3.0/bookmarks`) are offered as pins. | Later |
| NAV-11 | Navigation is logical: a folder entered through a symbolic link keeps the link's path in the address bar, tab title and history, and Up goes to the link's parent. The resolved path is shown in Properties and is what search scope and folder sizes use (ENG-2). | M1 |

### 5.3 Tabs and windows

| ID | Requirement | Pri |
|---|---|---|
| TAB-1 | Each tab has its own location, back and forward history, selection, scroll position, sort order and grouping. | M1 |
| TAB-2 | New tab (Ctrl+T, "+" button) opens the default location (home folder, configurable). Close with Ctrl+W, middle-click or the tab's close button. Closing the last tab closes the window. | M1 |
| TAB-3 | Ctrl+Tab and Ctrl+Shift+Tab cycle tabs; Ctrl+1 to Ctrl+8 select a tab by position, Ctrl+9 the last one. | M1 |
| TAB-4 | Tabs reorder by dragging. Tab menu: Duplicate, Close, Close others, Close tabs to the right. | M1 |
| TAB-5 | Ctrl+Shift+T reopens the most recently closed tab with its history. | M1 |
| TAB-6 | Open tabs and their locations, the window size and the maximised state are restored on next start. Position is not restored: Wayland does not let a client place its window. A setting chooses between "restore" and "start with one tab". | M1 |
| TAB-7 | Dragging files onto a tab switches to it after a short hover, so the drop can continue into its list. Dropping on the tab itself moves or copies into that tab's folder. | M2 |
| TAB-8 | The tab title is the folder name, or the query for a search tab. The tooltip shows the full path. | M1 |
| TAB-9 | Dragging a tab out of the strip makes a new window. | Later |

### 5.4 Address bar

| ID | Requirement | Pri |
|---|---|---|
| ADR-1 | In its resting state the bar shows the path as segments. Clicking a segment opens that folder. | M1 |
| ADR-2 | Clicking the empty part of the bar, or Ctrl+L, Alt+D or F4, switches to edit mode with the full path selected. Esc restores the segments. | M1 |
| ADR-3 | Edit mode accepts absolute paths, `~`, paths relative to the current folder and `file://` URIs. Enter opens the folder. A path to a file opens its folder and selects the file. | M1 |
| ADR-4 | An invalid path shows an inline message under the bar. No modal dialog. | M1 |
| ADR-5 | Edit mode completes folder names as the user types, from a live listing of the parent folder. | M1 |
| ADR-6 | Text in edit mode that is not a path (no leading `/`, `~`, `.` and no existing relative path) runs as a search in the current scope. | M1 |
| ADR-7 | When the path is wider than the bar, leading segments collapse into a "…" menu. | M1 |
| ADR-8 | The separator after a segment opens a menu of that folder's subfolders. | M2 |
| ADR-9 | Back, Forward (with a history menu on long press or right-click), Up and Refresh buttons sit left of the bar. | M1 |
| ADR-10 | Segments are drop targets for files (5.12). | M2 |

### 5.5 File list (details view)

| ID | Requirement | Pri |
|---|---|---|
| LST-1 | Details view is the default and the only view in 1.0. Columns: Name, Date modified, Type, Size. Optional columns: Date created, Permissions, Owner. Search results add Folder (the containing path). | M1 |
| LST-2 | Columns resize by dragging the header edge, reorder by dragging the header, and show or hide from the header's context menu. Double-clicking a header edge fits the column. The layout persists. | M1 |
| LST-3 | Clicking a header sorts by it; clicking again reverses. The first click on Size or Date modified sorts descending (largest, newest first), as in the old app; other columns sort ascending first. Folders are listed before files, in folder views and in search results. Name order ignores case and compares digit runs as numbers (`file2` before `file10`). | M1 |
| LST-4 | Group by: none, type, date modified (Today, Yesterday, Earlier this week, and so on), size. Groups have collapsible headers. | M2 |
| LST-5 | The list is virtualised: per-frame work depends on the visible rows only, for folders and result lists of any size (6.1). | M1 |
| LST-6 | A folder's rows appear as soon as its names are read; sizes and dates fill in as they arrive. Loading never blocks input. | M1 |
| LST-7 | The list reflects changes on disk (create, delete, rename, modify) within 200 ms on local file systems, without losing selection or scroll position (7.4). | M1 |
| LST-8 | Each row has an icon by file category (folder, image, video, audio, document, archive, code, and so on). Symbolic links carry an overlay; a broken link has its own overlay and its tooltip shows the target. | M1 |
| LST-9 | Type is a readable description derived from the file name (for example "PNG image"), from the shared MIME database, without reading file contents. | M1 |
| LST-10 | Size uses the old project's format (`1.4 KB`, powers of 1024). For folders it shows the index total (IDX-1) when the folder is indexed and the metadata pass has run; otherwise it stays empty. | M1 |
| LST-11 | Hidden files (leading dot) are hidden by default in folder views. Ctrl+H toggles. | M1 |
| LST-12 | Names that are not valid UTF-8 are displayed with replacement characters and remain fully operable: every operation uses the original bytes. An inline rename that leaves the displayed text unchanged renames nothing. | M1 |
| LST-13 | An empty folder, a folder that cannot be read and a location that is still loading each show a distinct, plain message in the list area. Entries whose metadata cannot be read still show their names. | M1 |
| LST-14 | Icon and thumbnail views. | Later |

### 5.6 Selection, keyboard and mouse

Selection and mouse:

| ID | Requirement | Pri |
|---|---|---|
| KEY-1 | Click selects one item. Ctrl+click toggles one. Shift+click selects a range from the anchor. Ctrl+Shift+click adds a range. | M1 |
| KEY-2 | Dragging from empty space draws a selection rectangle; with Ctrl it adds to the selection. The list scrolls when the pointer nears an edge. | M1 |
| KEY-3 | Clicking empty space clears the selection. | M1 |
| KEY-4 | Double-click, or Enter, opens: a folder in the current tab, a file with its default application. With more than 10 files selected, Enter asks before opening them all. | M1 |
| KEY-5 | Middle-click on a folder opens it in a new tab. | M1 |
| KEY-6 | Mouse buttons 4 and 5 go Back and Forward. | M1 |
| KEY-7 | Typing in the list jumps to the first item whose name starts with the typed text; the buffer resets after one second. A setting changes typing to "start a search" instead. | M1 |
| KEY-8 | Arrow keys move the focus and selection; Shift extends; Ctrl moves focus without selecting; Ctrl+Space toggles the focused item. Home, End, PgUp, PgDn work, with Shift; Ctrl+Home and Ctrl+End as well (the old app's keys). | M1 |
| KEY-9 | A second, slow click on the name of an already selected item starts renaming. A setting turns this off. | M2 |
| KEY-10 | Every command in this section and in 5.7 is reachable without a mouse. Tab and F6 cycle between navigation pane, address bar, search box and list. | M1 |
| KEY-11 | While a text field has focus (address bar, search box, rename, dialogs), editing keys act on the text: Backspace, Delete, Ctrl+A, Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+Z, Ctrl+Y, Home, End and the arrows never reach the file list. | M1 |

Keyboard shortcuts (all must match; rebinding is Later):

| Keys | Action | Pri |
|---|---|---|
| Alt+Left, Backspace / Alt+Right / Alt+Up | Back / Forward / Up | M1 |
| Ctrl+L, Alt+D, F4 | Edit the address bar | M1 |
| Ctrl+F, Ctrl+E, F3 | Focus the search box | M1 |
| Ctrl+Shift+F | Search everywhere (all indexed roots), from any tab | M1 |
| Esc | In search: clear the query and return to the folder. During rename or an internal drag: cancel. | M1 |
| F5 | Refresh the view; in a search or flat view, also rescan the index | M1 |
| Ctrl+T / Ctrl+W / Ctrl+Shift+T / Ctrl+N | New tab / close tab / reopen tab / new window | M1 (Ctrl+N M2) |
| Ctrl+Tab, Ctrl+Shift+Tab, Ctrl+1…9 | Switch tabs | M1 |
| Ctrl+Q | Quit (asks first if jobs are running, OPS-1) | M1 |
| Enter | Open | M1 |
| Ctrl+Enter | Folder: open in a new tab. Search result: open its folder in a new tab with the item selected ("Open file location"). | M1 |
| Ctrl+Shift+C | Copy as path: absolute paths, one per line, unquoted (as the old app) | M1 |
| Ctrl+A | Select all | M1 |
| Ctrl+H | Show or hide hidden files | M1 |
| F2 | Rename; the name without its extension is selected. Tab and Shift+Tab commit and rename the next or previous item. | M2 |
| Delete, Ctrl+D / Shift+Delete | Move to trash / delete permanently after confirmation | M2 |
| Ctrl+C / Ctrl+X / Ctrl+V | Copy / cut / paste | M2 |
| Ctrl+Z / Ctrl+Y, Ctrl+Shift+Z | Undo / redo | M2 |
| Ctrl+Shift+N | New folder, in rename mode | M2 |
| Alt+Enter | Properties | M2 |
| Shift+F10, Menu key | Context menu for the selection | M2 |

Change from the old Everywhere: Ctrl+L now edits the address bar instead of focusing the search
box, and Ctrl+Enter opens a tab instead of showing the item in another file manager, to match
Windows. Ctrl+F still focuses the search box.

### 5.7 Context menu and command bar

| ID | Requirement | Pri |
|---|---|---|
| CTX-1 | Menu on a file: Open; Open with ▸; Cut; Copy; Copy as path; Rename; Delete; Compress to ▸; Properties. | M2 (Open with, Compress M3) |
| CTX-2 | Menu on a folder: the file menu plus Open in new tab, Open in new window, Open in terminal, Pin, Paste. | M2 |
| CTX-3 | Menu on empty space: Sort by ▸; Group by ▸; Refresh; Paste; Undo; New ▸ (Folder, Text document, and each file in the XDG Templates folder); Open in terminal; Properties. | M2 |
| CTX-4 | Menu on an archive adds Extract here and Extract to "name/". | M3 |
| CTX-5 | Menu on a search result adds Open file location. | M1 |
| CTX-6 | With several items selected, the menu acts on all of them and leaves out single-item entries (Rename becomes available only if batch rename exists; it is Later). | M2 |
| CTX-7 | The menu opens within one frame of the click; it never waits for disk or D-Bus. Entries that need slow data (Open with) fill in when ready. | M2 |
| CTX-8 | Before M2 the menu offers what the old Everywhere offers: Open, Open file location, Copy path, Copy name, Copy folder. | M1 |
| CTX-9 | The command bar is one compact row: New ▸, Cut, Copy, Paste, Rename, Delete, Sort ▸, View ▸ (grouping, hidden files, columns), "…". Buttons are disabled when they do not apply. | M2 |
| CTX-10 | Open in terminal starts the configured terminal in that folder. Default: `xdg-terminal-exec --dir=FOLDER` if installed (it is not on the development machine), else the first found of a documented list that starts with `cosmic-term`, `kgx`, `gnome-terminal` and `konsole`; the process is also started with the folder as its working directory. | M2 |

### 5.8 File operations

Operations: copy, move, rename, new folder, new file, move to trash, delete permanently,
restore from trash, compress, extract.

| ID | Requirement | Pri |
|---|---|---|
| OPS-1 | Every operation that can take time runs as a job in one queue, off the UI thread. Jobs continue when their tab or window closes. Quitting with jobs running asks first. | M2 |
| OPS-2 | A progress panel lists jobs with: source and destination, items and bytes done and total, speed, estimated time left, Pause or Resume, Cancel. A job that finishes within 500 ms shows no panel. | M2 |
| OPS-3 | Totals are counted in the background while copying starts; the job does not wait for the count. When the count shows that the remaining bytes exceed the destination's free space, the job pauses and asks. | M2 |
| OPS-4 | Name conflicts stop that job and ask: Replace, Skip, Keep both, with size and date of both files shown, and "Do this for all conflicts in this job". "Keep both" names the new file `name (2).ext`, keeping compound extensions (`a (2).tar.gz`). Folders merge; conflicts inside them follow the same rule. A file never replaces a folder or the reverse; that conflict offers Keep both or Skip only. Other jobs keep running. | M2 |
| OPS-5 | Errors (permission denied, no space, source vanished, name too long, read error) stop that job and ask: Retry, Skip, Skip all of this kind, Cancel. | M2 |
| OPS-6 | A file is never left half-written under its final name. A copy is written to an unnamed temporary file (`O_TMPFILE`) linked into place when complete, where the destination supports it; elsewhere to a hidden temporary name in the destination folder, renamed when complete. Temporary files are created with mode 0600 and get their final mode only when complete. On cancel or error the partial file is removed. | M2 |
| OPS-7 | Replacing a file is atomic: the new copy is complete (and, across file systems, on disk) before it is renamed over the old one, so a crash leaves either the old or the new file. | M2 |
| OPS-8 | Copy preserves modification time and permission bits, except setuid and setgid, which are dropped. Owner and group are not preserved (the app runs as the user). Extended attributes and ACLs are preserved where the destination supports them; failure to do so is not an error. | M2 |
| OPS-9 | Symbolic links are copied as links, never followed. FIFOs, sockets and device nodes are never opened or read: FIFOs are recreated, the others are skipped with a message. Recursive delete never follows links or crosses into another mount. Deletion works relative to open directory handles, so a path swapped during the operation cannot redirect it. | M2 |
| OPS-10 | Copy uses the fastest safe kernel path: reflink where the file system offers it, else `copy_file_range`, else read and write. Sparse files stay sparse. Hard links inside one copied set become independent files; a move within one file system keeps them. | M2 |
| OPS-11 | Move within one file system is a rename. When the rename fails with `EXDEV` (another file system, or another btrfs subvolume), the item is copied, the copy and its folder are flushed to disk (`fsync`), and only then is the source deleted. | M2 |
| OPS-12 | Copying or moving a folder into itself or its own descendant is refused with a message. | M2 |
| OPS-13 | Undo (Ctrl+Z, in any window) reverses the most recent operation of the app: rename, move, new, move to trash (restores), copy (removes the copies, after a confirmation naming how many). It touches only items the operation created or moved, never a folder that existed before (a merge is undone item by item). Redo reapplies it. At least 50 steps, kept for the session. A notification names what was undone. Replace, permanent delete and emptying the trash cannot be undone and say so in their confirmation. | M2 |
| OPS-14 | Undo refuses, naming the items, when any item it would touch no longer has the device, inode, size and modification time recorded when the operation finished. | M2 |
| OPS-15 | Delete moves to trash without asking. Shift+Delete always asks. If a file cannot be trashed (5.9), the app asks whether to delete it permanently. | M2 |
| OPS-16 | Rename validates as the user types: empty names, `.` and `..`, `/`, NUL, names longer than 255 bytes, and names that already exist are flagged inline; a leading dot gets a note that the item will be hidden. Changing the extension does not ask for confirmation. A change of letter case only, on a case-insensitive file system, renames through a temporary name. | M2 |
| OPS-17 | After an operation the affected items are selected and scrolled into view in the destination (pasted files, a new folder, a renamed file). | M2 |
| OPS-18 | Compress creates zip and tar.zst or tar.gz; extract reads zip, tar, tar.gz, tar.xz, tar.zst, tar.bz2. Both run as jobs. Extraction follows OPS-21. | M3 |
| OPS-19 | 7z and rar extraction; batch rename; operations that need root. | Later |
| OPS-20 | Destination limits that can be known in advance are reported before writing: names invalid on FAT, exFAT or NTFS (`\ : * ? " < > \|`, trailing dot or space), files of 4 GiB or more onto FAT32, and names that differ only in case on a case-insensitive destination (FAT, exFAT, NTFS, ext4 casefold folders), which count as conflicts. Links and permissions the destination cannot store are reported once per job, not per file. | M2 |
| OPS-21 | Extraction writes only beneath its target folder. Entry paths are resolved relative to the target with no absolute paths, no `..` and no traversal through symbolic links, including links created earlier by the same archive (`openat2` with `RESOLVE_BENEATH`). Device nodes and FIFOs are not created; setuid and setgid bits and owners are dropped; hard-link entries must point inside the archive. Extraction stops with an error when written bytes exceed the free space or an entry exceeds its declared size. Zip names without the UTF-8 flag are decoded as CP437. Extract to "name/" works in a temporary folder that is renamed into place when complete. | M3 |
| OPS-22 | A job that writes to a removable volume is reported complete only after its data is flushed (`syncfs`), so the drive can be unplugged when the panel says done. | M2 |

### 5.9 Trash

| ID | Requirement | Pri |
|---|---|---|
| TRS-1 | Trash follows the FreeDesktop Trash specification 1.0: the home trash in `$XDG_DATA_HOME/Trash` for files on its file system; for other volumes `$topdir/.Trash/$uid` when `$topdir/.Trash` exists, has the sticky bit and is not a link, else `$topdir/.Trash-$uid`, where `$topdir` is the mount point from the mount table. The `.trashinfo` file is created first with `O_EXCL`; `Path` is absolute in the home trash and relative to `$topdir` elsewhere, percent-encoded from the raw bytes; `DeletionDate` is local time. `directorysizes` is updated through a temporary file and rename. Files trashed here are restorable from other file managers and the reverse. | M2 |
| TRS-2 | The Trash location lists items from the home trash and the trash directories of every mounted volume, with extra columns Original location and Date deleted. Commands: Restore, Delete permanently, Empty trash. | M2 |
| TRS-3 | Restore recreates missing parent folders and applies the conflict rule of OPS-4. | M2 |
| TRS-4 | When a volume has no usable trash (neither top-directory trash can be created, or the rename into it fails with `EXDEV`, as across btrfs subvolumes), the user is told and offered permanent deletion; nothing is copied across file systems to trash it, and nothing is erased without that confirmation. | M2 |

### 5.10 Search

Carried over from the old Everywhere without loss:

| ID | Requirement | Pri |
|---|---|---|
| SRC-1 | The whole query syntax of the old project: words (AND), `\|` (OR), `!` (NOT), quoted phrases, path matching for words containing `/`, wildcards `*` and `?`, `ext:`, `file:`, `folder:`, `size:` with comparisons, ranges and named sizes, `case:`, `path:`, `wfn:`, `regex:`, and the forms `nocase:`, `nopath:`, `exact:`, `dir:`, `files:`, `folders:`. | M1 |
| SRC-2 | Three toggles next to the search box: match case, match full path, regular expression. They persist. | M1 |
| SRC-3 | Results update on every keystroke. A newer keystroke cancels an older search. | M1 |
| SRC-4 | Results are sortable by name, path (Folder), size and date modified. | M1 |
| SRC-5 | Matched parts of the name and path are highlighted. | M1 |
| SRC-6 | Matching ignores case, Unicode-aware, unless asked otherwise. | M1 |

New:

| ID | Requirement | Pri |
|---|---|---|
| SRC-7 | Results appear in the same details view as a folder, in the same tab, and every file operation, the context menu and drag and drop work on them. | M1 (operations M2) |
| SRC-8 | Scope: a search typed in a folder covers that folder and everything below it. The Everywhere location, and Ctrl+Shift+F from anywhere, cover all indexed roots. A control beside the search box shows and switches the scope. | M1 |
| SRC-9 | Clearing the query, or Esc, returns to the folder exactly as it was (selection and scroll kept). | M1 |
| SRC-10 | A search in a folder that is not indexed (excluded, a skipped mount such as a network share, or outside the roots) says so and offers a live recursive search of that folder, which streams results, never follows links and can be cancelled. | M2 |
| SRC-11 | Results that no longer exist are detected when acted on, removed from the list, and trigger a background rescan. | M1 |
| SRC-12 | Search includes hidden files regardless of the Ctrl+H setting (as the old project does). See open question Q3. | M1 |
| SRC-13 | Date filter `dm:` (`dm:today`, `dm:thisweek`, `dm:2026-12`, ranges). | M2 |
| SRC-14 | Saved searches as pins. | Later |
| SRC-15 | Entries inside trash directories (TRS-1) are left out of search results unless the search runs in the Trash location. See Q11. | M1 |

### 5.11 Index-backed views

| ID | Requirement | Pri |
|---|---|---|
| IDX-1 | The Size column shows a folder's total from the index: the sum of the apparent sizes (`st_size`) of everything below it, as the old engine computes it. Hard links count once per link; links count as themselves; unreadable and excluded subfolders count as zero, so the total is a lower bound. The value is dimmed when the folder's index data is older than the last change the app has seen there. | M1 |
| IDX-2 | Flat view: a toggle that lists everything under the current folder as one sortable list (an empty query in folder scope). | M1 |
| IDX-3 | Browsing never depends on the index: a folder opens and lists correctly while the index is loading, scanning, absent or stale. | M1 |
| IDX-4 | The index lifecycle of the old project is kept: load the saved index at start, rescan in the background at low CPU priority, rescan on focus when older than a configured age, rescan on a timer, rescan on demand. A new snapshot swaps in without disturbing the list. | M1 |
| IDX-5 | After the app's own file operations finish, a rescan is scheduled (debounced), so search and sizes catch up without the user asking. | M2 |
| IDX-6 | Live index updates from the file system (7.6). | M4 |

### 5.12 Clipboard and drag and drop

| ID | Requirement | Pri |
|---|---|---|
| DND-1 | Cut, copy and paste of files work inside the app, across tabs and windows, through an in-app clipboard record (paths, cut or copy). At the same time the system clipboard receives the paths as plain text, which is all GPUI 0.3.0 can offer (4.2.1); while the system clipboard still holds that text, Paste uses the in-app record. Cut items are shown dimmed until pasted or another program takes the clipboard. | M2 |
| DND-2 | Files copied or cut in Everyfile paste into other file managers and desktop apps, and the reverse. Written: `text/uri-list`, `x-special/gnome-copied-files` (`copy` or `cut`, then one URI per line), `application/x-kde-cutselection` (`1` for cut), plain text paths. Read: `x-special/gnome-copied-files` first, else `text/uri-list` with `application/x-kde-cutselection`. Needs clipboard MIME support that GPUI 0.3.0 lacks on Linux (R3, T7, Q12). | M3 |
| DND-3 | Pasting when the clipboard holds an image or text, not files, offers to create a file from it. | Later |
| DND-4 | Items drag from the file list and search results onto: a folder row, empty list space, a tree node, a pin, a device, an address bar segment, a tab. | M2 |
| DND-5 | Default action is move within one file system and copy across file systems. Ctrl forces copy, Shift forces move, Ctrl+Shift makes a symbolic link. The pointer shows the action and the target folder name. Esc cancels. | M2 |
| DND-6 | Hovering over a collapsed tree node or a folder row during a drag expands or opens it after a delay. | M2 |
| DND-7 | Files dropped from other applications (`text/uri-list` with `file://` URIs) are accepted on every target of DND-4 and follow DND-5's default rule. Modifiers do not apply: a Wayland drop target gets no keyboard state, and GPUI 0.3.0 accepts every external drop as Copy. | M3 |
| DND-8 | Files drag out to other applications on Wayland through GPUI's outbound drag (4.2.1): `text/uri-list`, actions Copy and Move, the receiving app performs the operation. | M3 |
| DND-9 | Drag out on X11. Depends on GPUI (R2). | Later |
| DND-10 | A drag that leaves the window and comes back arrives as an external drop (GPUI hands it to the compositor on exit) and is handled as DND-7; dropping onto the items' own folder does nothing. | M3 |
| DND-11 | Right-button drag with a Copy here, Move here, Link here menu. GPUI's element drag starts on the left button only. | Later |

### 5.13 Drives and devices

| ID | Requirement | Pri |
|---|---|---|
| DEV-1 | Devices lists, from `/proc/self/mountinfo`: the root file system, `/home` if separate, mounts under `/media`, `/run/media/$USER` and `/mnt`, and FUSE or network mounts the desktop made for the user (gvfs, MTP). Pseudo, container, snap and bind-duplicate mounts are hidden. This is a different rule from the scan's skip list (`mounts.rs`), which also leaves network file systems out of the index. | M1 |
| DEV-2 | Volumes appear and disappear in the navigation pane within one second of being plugged in or removed, with no polling (mount table changes through `poll` on mountinfo; drives through UDisks2 signals). | M3 |
| DEV-3 | Unmounted partitions of removable drives are listed and mount on click, through UDisks2 on the system D-Bus. | M3 |
| DEV-4 | Eject unmounts, and powers the drive off when it supports that. If files are in use the user is told which job or which error; tabs showing the volume move to the home folder. | M3 |
| DEV-5 | A Devices overview lists volumes with a usage bar and free and total space. | M3 |
| DEV-6 | Encrypted volumes prompt for the passphrase and unlock through UDisks2. | Later |
| DEV-7 | Phones (MTP) and network shares appear when the desktop has already mounted them under a path. Connecting to them from the app is Later. | M3 |
| DEV-8 | The app keeps no file descriptors open on a volume between operations (inotify watches do not block an unmount; open directory handles do) and never changes its own working directory, so it never blocks an eject by itself. | M1 |

### 5.14 Opening files and properties

| ID | Requirement | Pri |
|---|---|---|
| OPN-1 | Open uses the user's default application for the file type. M1 uses GPUI's `open_with_system`, which runs `xdg-open`-style commands, falls back to the OpenURI portal and passes an activation token. | M1 |
| OPN-2 | Open with lists the applications registered for the type, from desktop entries, `mimeinfo.cache` and the `mimeapps.list` files in the specification's order, where desktop-specific files (`cosmic-mimeapps.list`, `gnome-mimeapps.list`) come first. "Choose another app" with "Always use this app" writes `$XDG_CONFIG_HOME/mimeapps.list` and warns when a desktop-specific file overrides it. | M3 |
| OPN-3 | Launched applications are detached: they survive Everyfile closing and are never blocked by it. | M1 |
| OPN-4 | Executable files and `.desktop` files are not run on double-click. A dialog naming the file offers Run, Open (with the default app for the type, such as a text editor for a script) and Cancel. Run is not offered on `noexec` mounts. | M1 |
| OPN-5 | Properties shows: name (editable), type, location (logical and resolved), size and size on disk, item count for folders, dates modified, accessed and created, link target, owner and group, permission bits (editable by the owner), and the default application with Change. For several items it shows totals. Folder totals are computed live in the background without following links, seeded from the index. | M2 |
| OPN-6 | Programs the app starts itself (Open with, Open in terminal) get an `XDG_ACTIVATION_TOKEN` so they come to the front on Wayland. GPUI 0.3.0 does this only inside its own launch calls and offers no public way to request a token (T15). | M2 |
| OPN-7 | Applications start from their desktop entries without a shell: `Exec` field codes are expanded into an argument list as the Desktop Entry specification says; `Path`, `Terminal` and `TryExec` are honoured; entries with `DBusActivatable=true` are started over D-Bus. | M3 |

### 5.15 Appearance

| ID | Requirement | Pri |
|---|---|---|
| APP-1 | Two themes carried over from the old project: Palenight (dark) and Blueberry (light), plus "Follow system", the default, which tracks the desktop's dark or light preference while running (GPUI's window appearance, fed by the portal setting). | M1 |
| APP-2 | Surfaces are quiet neutrals with one accent colour used for selection, focus and primary actions. No gradients or decorative colour. | M1 |
| APP-3 | Two densities: Compact (default; details rows about 24 px at scale 1) and Comfortable (about 32 px). | M1 |
| APP-4 | Text and icons are crisp at fractional display scales; the layout does not break from 1.0 to 2.0. | M1 |
| APP-5 | The UI font is the system UI font. Dates use the old app's format (`2026-12-09 14:05`, local time) and counts use thousands separators, as today; locale-dependent formats are Later (Q9). | M1 |
| APP-6 | Interface icons come from one consistent set (Lucide, bundled with GPUI Kit). File-category icons are a small set of the project's own. Desktop icon themes and thumbnails are Later. | M1 |
| APP-7 | The interface is in English. Strings are kept in one place so that translation can be added later. | M1 |
| APP-8 | Screenshots published with the project never show the owner's real folders or file names. | M1 |

### 5.16 Settings and state

| ID | Requirement | Pri |
|---|---|---|
| CFG-1 | `~/.config/everyfile/config.toml` (copied once from `~/.config/everywhere/` of the earlier name) keeps the old app's keys and meaning (`roots`, `exclude`, `skip_special_mounts`, `threads`, `rescan_on_focus_after_secs`, `rescan_every_mins`). No key is added to it, because the old app rejects unknown keys. A file that does not parse gives the defaults and the status-bar warning of WIN-5, as today; it is never overwritten. | M1 |
| CFG-2 | Application settings (theme, density, default location, terminal, typing behaviour, confirmations, restore tabs) live in `~/.config/everyfile/settings.toml`, with a Settings page in the app that edits the same file. | M1 |
| CFG-3 | Session state (tabs, window size, column layout, pins, search toggles) lives under `$XDG_STATE_HOME/everyfile/`. A corrupt or missing state file gives defaults, never an error dialog. | M1 |
| CFG-4 | The index cache stays at `~/.cache/everyfile/index.bin`. A format change bumps its version (ENG-3 does); an unreadable or older cache is rebuilt silently. Writers use a unique temporary name before the atomic rename, so the app and `ew` cannot damage each other's write (today both use `index.tmp`). | M1 |
| CFG-5 | All four XDG base directories are honoured, so tests and development builds can run against scratch directories without touching the installed app's files. Development builds always do, so they never fight the installed old app over the cache format. | M1 |
| CFG-6 | Everything the app writes about the user (index, state, settings, logs) is created mode 0600 in folders of mode 0700. | M1 |

### 5.17 Command line and desktop integration

| ID | Requirement | Pri |
|---|---|---|
| CLI-1 | The `ew` command is carried over unchanged, including `ew scan`, `ew bench`, `ew config` and `--root` with its separate index file. | M1 |
| CLI-2 | `everyfile PATH…` opens each folder in a tab (a file path opens its folder with the file selected). `everyfile --search QUERY` opens a search across all roots. An argument that is not an existing path is treated as a query, as today. `--rescan`, `--version` and `--help` work as today. `--new-window` forces a window. Three flags say what a path is instead of looking at the disk: `--folder PATH` opens it as a folder, `--select PATH` opens its folder with it selected (also when it is a folder), `--properties PATH` does the same and shows its properties. The background service of CLI-6 passes other apps' requests on with them. | M1 (`--new-window` M2, the three flags M3) |
| CLI-3 | Single instance: a second launch hands its arguments and its `XDG_ACTIVATION_TOKEN` to the running app, which opens them and raises its window; then the second process exits. The hand-over needs no display of its own. A start that would become the instance ends with an error when the environment names no display (neither `WAYLAND_DISPLAY` nor `DISPLAY`): the toolkit would otherwise start headless and keep a window nobody can see or close. | M2 |
| CLI-4 | The desktop entry declares `inode/directory` and an action "Search everywhere". The app never makes itself the default file manager; Settings offers a button that does. The button sets the folder default in the user's `mimeapps.list` and writes the two files of CLI-6; its undo removes all three, each only if it is Everyfile's. Where the default was set by a version that had no login entry, the next start of the app adds the entry (once: an entry that exists is never rewritten, also one the user switched off with `Hidden=true`). The line under the button says who answers "Show in folder" in this session. | M3 |
| CLI-5 | The Wayland app ID equals the desktop entry's file name (`everyfile` today; Q1), so the dock and task switcher show the right icon. | M1 |
| CLI-6 | `org.freedesktop.FileManager1` (ShowFolders, ShowItems, ShowItemProperties) is served by a background service, `everyfile --dbus-service`: one process without a window, in which the toolkit is never started. It runs only while Everyfile is the default file manager (CLI-4), and leaves at once when started otherwise. Three things start it: an XDG autostart entry at login (`~/.config/autostart/io.github.itegmark.Everyfile.FileManager1.desktop`), the session bus on demand (a D-Bus service file in `~/.local/share/dbus-1/services`), and the app itself when it finds none on the bus. The service asks for the name with `ReplaceExisting` and without `AllowReplacement` or `DoNotQueue`: it takes the name from an owner that allows replacement, waits in the bus's queue behind one that does not, and is not replaced once it has the name. (COSMIC's `cosmic-files-applet`, which the session starts at login, asks with zbus's default flags, 7, so it is replaced, and refused when it asks again.) Of two services started together the later one leaves. Each request goes to the running app over the single-instance socket (CLI-3) with the call's `StartupId` as the activation token; when no app runs, the service starts one with the flags of CLI-2. The app's windows never hold the name. The service and a window it starts each get a systemd scope of their own where systemd is on the bus, so neither ends with the other's unit. "Stop being the default" asks the service to end over its own interface (`io.github.itegmark.Everyfile.Service1`, method `Quit`) and has the bus reload its service files; the service also ends with the session's bus. | M3 |
| CLI-7 | `make install` installs `everyfile`, `ew`, the desktop entry and the icon under a prefix, as today; `make uninstall` removes them. | M1 |
| CLI-8 | A `.deb` package. | M4 |

## 6. Non-functional requirements

Reference machine for every number: a desktop with 24 hardware threads, an NVMe SSD,
integrated Radeon graphics and an ext4 root; release build, warm page cache, an index of about 1.5
million entries. Frame times are measured with GPUI's `profiler` feature.

### 6.1 Performance

| ID | Requirement |
|---|---|
| PERF-1 | Warm start (binaries and fonts in the page cache): the window is drawn and a folder is browsable within 300 ms of launch. Cold start after a reboot: within 1 s. Loading the saved index (98 ms today) happens in the background and must not delay this. |
| PERF-2 | Opening a folder of 10,000 entries shows its first rows within 50 ms and is fully listed and sorted within 150 ms. A folder of 100,000 entries is fully listed within 1 s. |
| PERF-3 | Keystroke to updated results on screen: within 16 ms for the `ew bench` query set over 1.5 million entries (the engine needs 0.6 to 2 ms today). Slower queries (regex over full paths, sorting a million results by size) show a busy mark, are cancelled by the next keystroke and never delay input. |
| PERF-4 | Scrolling any list, including 1.5 million results: over a scripted 10-second scroll, 99 % of frames finish within one refresh interval (60 Hz minimum; 120 Hz where the display offers it) and none takes more than two. Touchpad scrolling still moves at the end of such a list. |
| PERF-5 | Engine numbers do not regress against the old project's published figures (walk, index build, metadata pass, search, load, memory), measured with `ew bench` and `ew scan`. |
| PERF-6 | Memory: the index stays within today's footprint (169 MiB for 1.47 million entries with sizes and dates). During a rescan the old and the new index coexist, so the index peak is about twice that; the old snapshot is freed as soon as no view uses it. Everything else (window, ten tabs, a 1.5-million-row result list) stays under 200 MiB of resident memory. |
| PERF-7 | Local copy throughput is within 10 % of `cp --reflink=auto` for the same files (copy only; cross-file-system moves also pay for OPS-11's flush). |
| PERF-8 | An idle app uses no CPU: no polling, no repaint without input or change. A blinking text cursor is the only periodic repaint allowed, at most twice a second. |

### 6.2 Responsiveness and robustness

| ID | Requirement |
|---|---|
| ROB-1 | No file system call, D-Bus call or process launch runs on the UI thread. Blocking calls run on threads the app owns, never on GPUI's executors (7.5). A hung network or FUSE mount leaves the window fully usable; the affected tab shows "still loading" with Cancel. This includes `statvfs` for free space, the tree, completion and the Devices list. |
| ROB-2 | A panic in a background job is caught, reported in the job's row, and does not close the app. |
| ROB-3 | Inputs from outside (state files, cache, archives, `.desktop` files, `.trashinfo` files, clipboard and drop data, D-Bus calls) are validated; malformed input is ignored with a log line. |
| ROB-4 | A folder of 1,000,000 entries lists completely within 10 s, sorts and scrolls. |
| ROB-5 | Logs go to stderr and to a size-capped file under `$XDG_STATE_HOME/everyfile/`. No file names are sent anywhere. |
| ROB-6 | A call that does not return (a dead mount) is abandoned, not joined: at most four abandoned threads per mount, after which the mount is marked unresponsive until it answers again. Metadata calls use `AT_NO_AUTOMOUNT` and `AT_STATX_DONT_SYNC`, so listing a parent never triggers or waits for an automount. |

### 6.3 Data safety

| ID | Requirement |
|---|---|
| SAFE-1 | The only actions that destroy data without a way back are: permanent delete, empty trash, Replace in a conflict, and undo of a copy. Each needs an explicit confirmation or an explicit choice. |
| SAFE-2 | No operation follows a symbolic link out of the tree it was asked to act on. |
| SAFE-3 | A crash or power loss during a job leaves sources intact and at most one temporary file per running copy (none where `O_TMPFILE` is used). A cross-file-system move deletes a source only after its copy is on disk (OPS-11). |

### 6.4 Security and privacy

| ID | Requirement |
|---|---|
| SEC-1 | The app makes no network connection and has no telemetry. |
| SEC-2 | It runs with the user's own privileges; it lists and indexes only what the user can read. |
| SEC-3 | The privileged watcher of M4 never sends file names or paths. A client registers directories by file handle, obtained as the user with `name_to_handle_at` (so it can only register what it can reach); the watcher reports only "this registered directory changed" or "events were lost, rescan". Peers are identified with `SO_PEERCRED`; each client's registrations and queue are bounded. It is optional; the app is complete without it. |
| SEC-4 | Third-party crates are checked for licence compatibility with Apache-2.0 and for known advisories in CI. |
| SEC-5 | The watcher runs as a system service holding only `CAP_SYS_ADMIN`, with `NoNewPrivileges`, a read-only view of the file system and no network, and gets its own security review before release (R8). |

### 6.5 Accessibility

| ID | Requirement |
|---|---|
| ACC-1 | Everything is operable by keyboard, with a visible focus indicator. |
| ACC-2 | Both themes meet WCAG AA contrast for text. |
| ACC-3 | Controls and list rows carry accessible names (the Kit table's `cell_label` and `row_label`), exposed through GPUI's AccessKit adapter for AT-SPI. Whether Orca reads them is measured in the trial (T13). |

## 7. Architecture

### 7.1 Workspace

```
everyfile/
  crates/
    everyfile-core/      engine: scan, index, metadata, query, search, store, config,
                         incremental updates                                          (no GPUI)
    everyfile-fs/        live listing, watching, operations, undo, trash, devices,
                         MIME types                                                   (no GPUI)
    everyfile-archive/   compress and extract                                         (no GPUI)
    everyfile-system/    UDisks2, mount-table watching, FileManager1 over D-Bus       (no GPUI)
    everyfile-desktop/   desktop entries, default apps, launching, terminals          (no GPUI)
    everyfile/           the GPUI application: views, view state, actions, keymap, theme
    ew/                  command-line tool
    everyfile-watchd/    optional privileged index watcher and its client             (M4)
  vendor/gpui_platform_linux/   GPUI's Linux backend with Everyfile's two patches
```

- ARCH-1. `everyfile-core` is copied from the old project, not referenced by path, so this
  workspace builds on its own. Its tests come with it.
- ARCH-2. Anything that can be tested without a window lives outside the `everyfile` crate.
- ARCH-3. The application crate keeps view state (what is listed, selected, sorted) in plain
  Rust types that tests can drive; GPUI elements render that state.

### 7.2 Two sources of truth

| Purpose | Source | Why |
|---|---|---|
| Listing a folder, the tree, completion in the address bar | A live read of the directory, kept current by watching | Always correct, works for unindexed locations |
| Search, flat view, folder sizes | The index snapshot | Instant, covers the whole disk |

Rules:

- ARCH-4. A folder view never waits for the index and never shows index data in place of a
  live listing.
- ARCH-5. Index-derived values shown in a folder view (folder size) are labelled as possibly
  stale when the app knows of a later change.
- ARCH-6. Rows in a search view are index entries; acting on one resolves it to a path and
  checks it on disk first.

### 7.3 Engine changes needed

Facts from the old engine (read in full): the scan lists everything the user can read,
hidden files included, without following links; it crosses into other mounted file systems
except the skipped types (pseudo, image, network, bind duplicates); nested roots fold into the
outer one and roots are canonical paths. Metadata is only size and modification time.

| ID | Change | Pri |
|---|---|---|
| ENG-1 | Scoped search. `by_path` is a depth-first walk with each folder's children in name order (not byte-wise path order), so a subtree is the contiguous range from `path_rank[d]` up to the rank of the first entry after it, found through the next sibling of `d` or of an ancestor (O(depth); or stored per directory, 4 bytes each). The name arena is in scan order, so the search runs as today and keeps hits whose `path_rank` lies in the range; a small subtree may be evaluated directly instead. | M1 |
| ENG-2 | Path lookup, to connect folder views to index data. No map exists, but children are sorted by (folded name, raw name), so a lookup is one binary search per path component from the root whose path is a prefix, with no new memory. The path is canonicalised first, because roots are. Folders reachable only through a skipped bind mount are not found. | M1 |
| ENG-3 | Name order. Today it is the byte order of the length-preserving case fold, then raw bytes: no digit-run order and no folders-first. `by_name`, the child lists and so `by_path` derive from it, and `by_name` is stored in the cache. Change: the comparison of LST-3, and folders-first as a stable partition when results are ordered. Cost: the parallel sort of 1.5 million names with a slower comparison, measured in T16; cache version bump. Fallback: keep the engine order and apply LST-3's order only in folder views and to result sets under 100,000. | M1 |
| ENG-4 | `dm:` date filter, from the stored modification time. | M2 |
| ENG-5 | Incremental updates for M4 (7.6): the watcher reports changed directories; the app re-reads each one and applies the difference. The index is immutable arrays today; options are an overlay of added and removed entries merged at search time, or partial rebuild, decided when M4 starts. The app saves the updated index periodically, because `ew` reads only the cache file. | M4 |
| ENG-6 | Columns the index does not hold (created date, permissions, owner) are filled in search views by `statx` for visible rows only. | M1 |

### 7.4 Live listing and watching

- A directory is read on a background thread and delivered in batches: names and types first
  (`getdents64`, no `stat`), then metadata (`statx`) for visible rows first.
- Each directory shown in a tab or expanded in the tree has one inotify watch, removed when
  nothing shows it. Events are coalesced for 50 to 100 ms and applied as row changes, keeping
  selection and scroll. An overflow event (`IN_Q_OVERFLOW`) re-reads every watched folder.
- On file systems where inotify does not report remote changes (network, some FUSE), the view
  refreshes on F5 and when the window regains focus.
- If the watch limit is reached, the view falls back to refresh on focus and says so in the
  status bar.

### 7.5 Threads and async

- The UI runs on GPUI's foreground executor (the main thread). GPUI's background executor, one
  thread per CPU shared with GPUI's own work, runs only short computations that never block.
- Directory reads, `statx`, `statvfs`, file jobs and process launches run on threads the app
  owns, with blocking system calls (ROB-1, ROB-6). Each job has a cancellation flag checked
  between files and between chunks. Results return as messages that update view state.
- The scan keeps its own thread pool at low priority, as today; searches run on a pool of
  their own, not on GPUI's executors.
- D-Bus (UDisks2, FileManager1, single instance) uses zbus with its default `async-io`
  backend, driven from GPUI's background executor. GPUI's Linux backend already depends on
  zbus 5 through `ashpd` 0.13 and on `smol`, so no second runtime is added; the project uses
  the same zbus major version as `ashpd`, or `ashpd` itself for portal calls. Dark or light
  comes from GPUI, not from an own D-Bus call.

### 7.6 Live index updates (M4)

- A small system service watches whole file systems with fanotify (`FAN_MARK_FILESYSTEM`,
  `FAN_REPORT_DFID_NAME`), which needs `CAP_SYS_ADMIN`; unprivileged fanotify allows inode
  marks only.
- It tells each client which of its registered directories changed, over a Unix socket,
  subject to SEC-3 and SEC-5. Names never leave the service.
- The app re-reads those directories and applies the result to the index (ENG-5) and to open
  views.
- File systems the service cannot mark (network, most FUSE; btrfs subvolumes to be checked
  when M4 starts) keep the rescans of M1 to M3.
- Without the service the app behaves as in M1 to M3: rescans on focus, timer, demand and
  after its own operations.

### 7.7 Desktop integration

| Area | Mechanism |
|---|---|
| File types and descriptions | shared-mime-info glob database, matched on the file name |
| Default and candidate applications | Desktop Entry files, `mimeinfo.cache` and `mimeapps.list` files per the XDG MIME Applications specification (OPN-2); launching per OPN-7 |
| Trash | FreeDesktop Trash specification 1.0 (TRS-1) |
| Devices | mount table from `/proc/self/mountinfo`; UDisks2 over the system D-Bus |
| User folders | `xdg-user-dirs` configuration |
| Dark or light | GPUI window appearance (portal `color-scheme`) |
| Show in folder from other apps | `org.freedesktop.FileManager1` on the session D-Bus (CLI-6) |
| Clipboard and drag payloads | DND-1, DND-2, DND-7, DND-8 |
| Terminal | `xdg-terminal-exec` or a documented list (CTX-10) |
| Focus of launched apps | `XDG_ACTIVATION_TOKEN` (OPN-1, OPN-6, CLI-3, CLI-6) |

## 8. Technical trial (M0)

Before any feature work, a throwaway application proves that GPUI 0.3.0 and GPUI Kit 1.0.0 can
carry this design on the target machine. Each item has a pass condition. Items marked
**blocking** stop the project if they fail; the others have a fallback. The results are written
back into this section and into 4.2.1.

| ID | Question | Pass condition | If it fails |
|---|---|---|---|
| T1 | **Blocking.** Does it build with DEP-2 and run on Pop!_OS 26.04, COSMIC, Wayland? | Window opens with the client-side title bar and tabs in it (WIN-3); moves, resizes, maximises, tiles, shows the window menu; scales at 1.0, 1.5 and 2.0. Smoke test in an X11 session and on GNOME. | Stop and return to the owner. |
| T2 | **Blocking.** Can a table show 1.5 million rows from the index? | Kit DataTable (on `uniform_list`) with resizable, movable, sortable columns and a delegate-held multi-row selection meets PERF-4, including touchpad scrolling at the end of the list. | Own table on `uniform_list`. If `uniform_list` itself fails, stop. |
| T3 | Layout skeleton | Tabs, navigation tree, split pane, command bar and status bar assemble from Kit components at Compact density. | Custom elements for the parts that do not fit. |
| T4 | Start time | Empty window in under 150 ms warm; cold number recorded. | Record the real numbers; revisit PERF-1. |
| T5 | Drag files out, Wayland (present in the source, 4.2.1) | A row dragged to COSMIC Files, to Nautilus on GNOME and to a browser upload field arrives as a file. A Flatpak target is tried and the result recorded. | Patch `gpui_platform_linux` (as T7); else DND-8 moves to Later. |
| T6 | Drop files in | Files dropped from COSMIC Files arrive with their paths at the right row; a drag out of the window and back in behaves as DND-10. | As T5. |
| T7 | Clipboard with file formats (missing in the source, 4.2.1) | A patched `gpui_platform_linux` 0.3.0, applied through `[patch.crates-io]`, puts and reads `text/uri-list` and `x-special/gnome-copied-files`; copy and cut here paste in COSMIC Files and the reverse. The patch size is recorded and an upstream discussion is opened. | DND-2 moves to Later; other apps get text paths only (DND-1). |
| T8 | Context menu and inline edit | A context menu opens at the pointer with submenus; a table cell switches to a text input and back. | Custom elements. |
| T9 | Keyboard | Every shortcut in 5.6 can be bound, including Alt+arrows, F-keys, Menu key and mouse buttons 4 and 5; Esc cancels an internal drag; KEY-11 routing holds. | List the gaps; find per-key workarounds. |
| T10 | Text | Names in non-Latin scripts, emoji, right-to-left text and invalid UTF-8 render without breaking row layout. | Record limits. |
| T11 | **Blocking.** Engine hookup | `everyfile-core` loads the real index and a search box filters the table per keystroke within PERF-3. | Stop and return to the owner. |
| T12 | D-Bus without a second runtime (settled for dependencies, 7.5) | One UDisks2 call and an exported FileManager1 object work from GPUI's background executor; `cargo tree` shows no tokio. | Add a runtime on one background thread. |
| T13 | Screen reader | Orca reads the focused row and control names. | Record; ACC-3 becomes Later. |
| T14 | **Blocking.** Hung mount | With a FUSE file system that stops answering (a small test program, mounted through `fusermount3`), opening it, its parent, the tree and Devices leaves the window responsive (PERF-4 frame times hold) and the tab offers Cancel. | Stop and redesign 7.5. |
| T15 | Activation | An app started through `open_with_system`, and one started by the app's own launcher, comes to the front on COSMIC. | OPN-6 is limited to GPUI's own launch calls; request an API upstream. |
| T16 | Natural name order cost | Index build with ENG-3's comparison on the real index is at most 50 % slower than today. | ENG-3's fallback. |
| T17 | Memory | Resident memory with ten tabs and a 1.5-million-row result list is within PERF-6. | Record; revisit PERF-6. |

### 8.1 Results so far (2026-12-20)

The trial was folded into the first M1 build instead of a throwaway app. What was checked, and how:

| ID | Result |
|---|---|
| T1 | **Partly checked.** Builds with DEP-2 (first build 3 min, dev profile). The window starts on the owner's Wayland session (COSMIC) and runs without errors or panics. Moving, resizing, maximising, tiling, the window menu and the scales have **not** been checked by hand yet; X11 and GNOME not tried. |
| T2 | **Fallback taken.** Kit DataTable keeps a single selected row, so the list is Everyfile's own table on `uniform_list`, with a bitset selection, resizable and sortable columns. Not yet measured with 1.5 million rows (PERF-4). |
| T3 | **Passes in off-screen renders.** Tabs in the title bar, address bar, search box, command bar, navigation tree, split pane and status bar, in both themes and both densities (`scripts/screenshot.sh`). |
| T11 | **Passes on the demo index.** The engine loads, scans and searches; a search for `report` took 0.11 ms over 267 entries. Not yet timed on the real index. |
| T12 | **Partly.** `cargo tree -i tokio` is empty; the UDisks2 and FileManager1 calls are not written yet (M3). |
| T4–T10, T13–T17 | Not run yet. |

Notes from the build:

- GPUI Kit's `Assets` embeds only 101 default icons. Everyfile adds the Lucide icons it draws through `icon_assets!` (`crates/everyfile/src/assets.rs`).
- `UniformListScrollHandle::logical_scroll_top_index` exists only with `test-support`; the app reads the scroll state itself.
- Headless rendering (`HeadlessAppContext` with `gpui_renderer_wgpu`) works on this machine, which is how TEST-6 is done; real Linux windows do not render to an image.

## 9. Milestones

No dates are set. Each milestone ends when its exit condition holds and `make check` is clean.

| Milestone | Content | Exit condition |
|---|---|---|
| **M0 Trial** | Section 8. | Every blocking item passes; every other item passes or its fallback is accepted by the owner. |
| **M1 Browse and search** | Window, navigation pane, tabs, address bar, details view, selection and keyboard, opening files, search with scope, flat view, folder sizes, themes, settings, session restore, `ew`. Read-only: no user file is changed. | The owner can use it instead of the old Everywhere for search and instead of COSMIC Files for browsing and opening. |
| **M2 File operations** | Rename, new, trash and delete, the Trash location with restore, copy and move with the job queue, conflicts, errors, undo, the full context menu, command bar, properties, drag and drop inside the app, in-app clipboard, several windows, single instance. | A scripted test of every operation, conflict and undo passes; a week of the owner's daily use without data loss. |
| **M3 Desktop integration** | Clipboard and drag and drop with other apps, Open with, devices with mount and eject, compress and extract, default file manager, FileManager1. | It can be set as the default file manager on the reference machine. |
| **M4 Live index and release** | The fanotify watcher and incremental index, `.deb`, README with benchmarks and screenshots, deprecation of the old project. | 1.0 tagged. |
| **M5 macOS and Windows** | The explorer on macOS and Windows: trash and Recycle Bin, change watching (FSEvents, ReadDirectoryChangesW), drives (DiskArbitration, Windows volumes), Open with (LaunchServices, the registry), clipboard file lists, the scanner without Unix-only calls; signed and notarized builds; Homebrew cask, winget and Scoop. The live-index service stays Linux-only. | The owner, or a tester, uses it on each system; builds are signed. |
| **Later** | Preview pane; Home with recent files; icon and thumbnail views; connecting to network servers; encrypted volumes; per-folder view settings; batch rename; root operations; rebinding keys; tab tear-off; right-button drag; saved searches; locale date formats; global hotkey (on Wayland only through the GlobalShortcuts portal) and tray search; dual pane. | |

### 9.1 M2 status (2026-12-20)

Built, and `make check` is clean. The exit condition is **not** met yet: the week of daily use has not started.

**Done and covered by tests.** The engine (`everyfile-fs::ops`, `trash`): copy, move (rename, or copy-flush-delete across drives), link, rename, new folder and file (with templates), trash, delete, restore, erase, undo and redo, conflicts, errors, cancel and pause, free-space check, FAT and NTFS name and size limits. `tests/ops.rs` has 23 scripted tests against real temporary folders (TEST-3), including a real cross-drive move (`/tmp` to `/dev/shm`) and interop with `gio trash`.

**Independent engine review.** A separate review of the engine for data loss found five problems, all fixed, four with a regression test that fails without the fix (the mount cases were checked in a user and mount namespace, which the tests cannot set up):

1. A cross-drive move deleted originals that were edited after they were copied (OPS-11). Each original is now compared with what was copied (device, inode, size, mtime, ctime) before deletion, and originals are deleted in batches of 64 soon after copying.
2. Delete and erase entered bind mounts, which share the device number (OPS-9). The mount itself is now compared (`statx` mount id and mount-root flag).
3. Undoing a folder copy deleted files saved inside the copy later (OPS-13). Undo now refuses if anything inside changed after the operation ended.
4. A cross-drive folder move cancelled midway left a record undo could not reverse. It now keeps each moved item's step.
5. A cross-drive move went into a drive mounted inside the moved folder and emptied it. Mounted drives are now left in place, with a warning.

Also fixed: Replace is not offered when the source is a link to the item it would replace; a FIFO swapped in mid-copy cannot hang a job; `$top/.Trash` must be a real sticky folder (TRS-1); the message for a non-empty folder.

**Left open by the review, fixed since (9.4):** undo of a case-only rename on a case-insensitive drive did nothing (now goes through a temporary name; tested on a case-insensitive tmpfs by `scripts/test-casefold.sh`, which fails without the fix); an undo that stopped partway dropped the steps it did not reach (they now stay in the history: `stopped_undo_keeps_the_rest`); `.trashinfo` files are now flushed, with their folder, before the item is moved (TRS-1); on a cross-drive move a failed flush of a new folder or its parent now keeps the originals.

**Done in the app, checked only in off-screen renders** (`scripts/screenshot.sh`): job queue and progress panel (OPS-1, OPS-2), conflict and error questions, inline rename (OPS-16), cut, copy and paste with the in-app clipboard (DND-1), Delete and Shift+Delete (OPS-15), the Trash location (TRS-2), undo and redo with the confirmation for copies, New ▸ with templates, context menus (CTX-1 to CTX-3, CTX-6), command bar (CTX-9), Properties (OPN-5), drag and drop inside the app onto rows, empty space, tree, pins, devices, tabs, crumbs and Trash (DND-4 to DND-6, NAV-8, TAB-7, ADR-10), several windows (WIN-6), single instance (`$XDG_RUNTIME_DIR/everyfile.sock`), asking before quitting with jobs running (OPS-1).

**Not tried in a real window yet:** typing in the rename field (Esc, Tab), drag and drop, the keys, single instance with two starts. These need the owner's hands.

**Not done at first, done since (9.4):** LST-4 Group by, ADR-8 crumb separator menus, KEY-9 slow-click rename, NAV-3 pinning by drop, "Open in new window" in CTX-2, Sort and Group by in the empty-space menu, CTX-10's terminal list; the drag chip now clears its target when the pointer leaves every target.

Notes: off-screen renders turn GPUI Kit's motion off (`set_reduce_motion`), so dialogs are painted at rest; with the animation they could be missing from the picture. In screenshot mode the trash lists only the demo home's trash, and the Devices overview shows the demo home's free space, so no real file name or disk appears (APP-8).

### 9.2 M3 status (2026-12-20)

Built; `make check` is clean. The exit condition is **partly** met. Checked on the reference machine on 2026-12-20, with the installed 0.3.0 package and scratch config and data folders (the owner's settings untouched): the code behind the "Make Everyfile the default" button makes Everyfile the folder handler as `xdg-mime`, GIO and `xdg-open` see it (COSMIC's Super+F runs `xdg-open ~`, so it follows), the system's `cosmic-mimeapps.list` causes no false override warning, and the undo brings COSMIC Files back. The owner then clicked the button in the real session (0.3.0): the folder default and the service file were written as in the scratch run.

**"Show in folder" on COSMIC (CLI-6), corrected on 2026-12-20.** An earlier text here said that this cannot work on COSMIC because `cosmic-files-applet` takes `org.freedesktop.FileManager1` at login without allowing replacement. That was wrong: it came from reading zbus's default name-request flags as empty. They are `AllowReplacement | ReplaceExisting | DoNotQueue`. Checked on the reference machine: the installed `cosmic-files-applet` (cosmic-files 1.12.0), run on a private bus with a scratch home and no display, sent `RequestName("org.freedesktop.FileManager1", 7)`. CLI-6 was rebuilt on that (the background service, the login entry, the three flags of CLI-2), and the app no longer serves the name from its windows. Tested: on a private `dbus-daemon`, the service takes the name from a stand-in that asks through zbus's connection builder as the applet does, the stand-in is refused when it asks again, a service behind an owner that refuses replacement gets the name when that owner leaves, and a second service steps aside (`filemanager1_bus`, 8 tests); the real binary with a scratch home hands ShowItems, ShowFolders and ShowItemProperties to a running app with the caller's token, starts `everyfile --select …` when no app takes the request, does not serve unless Everyfile is the default file manager, ends on `Quit` and with the bus, and a start without a display ends at once (`show_in_folder`, 5 tests). The scope call was tried against the real user systemd with a `sleep` process, and the login entry was given to systemd's autostart generator on scratch folders, which made `app-io.github.itegmark.Everyfile.FileManager1@autostart.service` from it. The packaged binary, run as the service on a private bus: the takeover and the three kinds of request as in the tests, about 13 MB resident (10 MB of it private), 6 threads, no CPU time at rest. **Not tried:** the takeover in the owner's real session (it happens at the first start of a build with this change, since Everyfile already is the default there), a real call from VS Code or a browser, and a real login with the autostart entry; the session bus there is dbus-broker, the tests use dbus-daemon. **Known gap:** after "Stop being the default" nobody holds the name until the next login, because the desktop's helper asked without queueing; a request in between falls to whatever the bus can start (Dolphin's service file on the reference machine) or to the caller's own fallback.

**Done and covered by tests:**

- `everyfile-desktop` (36 tests): desktop entries with locales, `mimeapps.list` read and write by the spec's precedence, the default app, Open with lists, `Exec` field codes without a shell (OPN-7), terminals (CTX-10), and making or undoing the default file manager with the warning when a desktop-specific list overrides it, the login entry (it parses back as a desktop entry, also for odd paths) and its one-time completion (CLI-4).
- `everyfile-system` (31 tests): UDisks2 client (list, mount, unmount, eject and power off, signals) against a fake UDisks2, and the FileManager1 service with its two ways of asking for the name and the background service around it (CLI-6), both on a private `dbus-daemon`; mount-table watching (DEV-2); joining volumes with UDisks objects.
- `everyfile` (`show_in_folder`, 5 tests): the background service as the real binary on a private bus, with a scratch home, no display, and the test in the place of the running app (CLI-6, CLI-3, TEST-8).
- `everyfile-archive` (32 tests): extracts zip, tar, tar.gz, tar.xz, tar.bz2 and tar.zst; creates zip, tar.zst and tar.gz. Path traversal, absolute paths and links out of the folder are refused, and output is capped against archive bombs (OPS-21, TEST-10); extract here, extract to a new folder.
- Compress and extract as jobs (`everyfile-fs::ops`): progress, pause, cancel, conflicts with "for all", undo and redo (`compress_extract_undo_redo`, `hostile_archive_through_the_job`).
- The clipboard patch: file lists offered as `text/uri-list`, `x-special/gnome-copied-files` and, for a cut, `application/x-kde-cutselection`; the app's side of cut and copy round-trips (`clipboard::round_trip_keeps_cut`).

**Done in the app, checked only in off-screen renders:** Group by (LST-4), the Devices overview (DEV-5), Extract to a folder, Properties' "Opens with" with Change… (OPN-5).

**Built, not tried on a real desktop:** clipboard exchange with other file managers (DND-2, trial T7), dragging files out and in (DND-3), mounting, ejecting and the device list following plug and unplug (DEV-1 to DEV-4), Open with launching and "Always use this app", activation tokens for launched apps (OPN-6; GPUI's own token request is reused through the vendored patch's private `x-everyfile-token:` URL, on Wayland only), the background service on the real session bus with a real caller and `StartupId` (CLI-6, see above), ShowItemProperties opening Properties.

**Notes:** the GPUI Linux platform crate is vendored with two marked changes (clipboard file lists; handed-over and requested activation tokens), documented in `vendor/gpui_platform_linux/EVERYFILE-PATCH.md` with the full diff in `everyfile.patch`. DEV-7 relies on gvfs already having mounted phones and shares under a path.

### 9.3 M4 status (2026-12-20)

Built; `make check` is clean, and `make deb` produces a package. The exit condition (1.0 tagged) is the owner's.

**Done and covered by tests:**

- ENG-5 incremental updates (`everyfile-core::update`): a changed folder's listing is applied to the snapshot, and every result is compared with a fresh scan (10 tests in `tests/live_update.rs`, unit tests including a 300-step randomized one). In the app (`live.rs`), dirty folders are batched every 400 ms (longer if a batch was slow), new subtrees are read, updates made on an older snapshot are dropped, and folders changed during a scan are read again on its result; the index is saved at most every minute. Sources: the app's own operations (replacing IDX-5's rescan after each job) and the open folders' inotify watches. Checked off screen: an extracted archive's files are in the index without a rescan.
- `everyfile-watchd` (24 tests, 9 of them over a real socket): protocol, per-user routing with `SO_PEERCRED` checks (TEST-11 simulated with fake peers), refused forged registrations, slow clients get `Lost`, reconnection. The app's client registers every indexed folder, rescans on `Lost`, and shows "live" in the status bar while connected.
- Packaging: `packaging/deb.sh` (`make deb`) builds the app, `ew` and the service with the systemd unit, desktop entry, icon, licence and NOTICE; `.github/workflows/ci.yml` runs `make check` and `make deb` on Ubuntu 24.04.

**Tried on the reference machine (2026-12-20):** the owner installed the 0.3.0 .deb and enabled the service. The unit runs under its hardening (about 700 KiB of memory, no restarts, nothing in its log but "listening"). A throwaway client of the client library registered a scratch folder and its subfolder on the ext4 root: creating, renaming, appending to and deleting a file and making a folder were each reported for the right folder about 50 ms later, a move between the two folders reported both, a change in a sibling folder that was not registered was not reported, and `/root` was refused on the client's side (permission denied).

**Not tried:** the app itself fed by the service (the status bar's "live", a whole index of folders registered, a long session), the mount-point fallback, btrfs subvolumes, network and FUSE file systems. The app connects when it receives a new index, so an app started before the service joins at its next rescan.

**Open:** the service checks registrations on its one thread; `fstatfs` on a folder of a user's own FUSE mount can block and stall it for every user. Checking on a worker thread with a timeout (as ROB-6 does) is for the security review (R8). Benchmarks in the README and deprecating the old project are left for the owner.

### 9.4 What was built on 2026-12-20 after M2

The M2 leftovers listed in 9.1, M3 (9.2) and M4 (9.3) in one day. Tests: 216 in `make check` plus `scripts/test-casefold.sh`.

### 9.5 Public release (2026-12-20)

Renamed Everyfile (R10, Q1) and published at <https://github.com/itegmark/everyfile> under Apache-2.0, version 0.3.0, Linux only (M5 is the port). Application ID `io.github.itegmark.Everyfile` for the desktop entry, icon, AppStream metadata and the Wayland app ID. Settings of the development name are copied once from `~/.config/everywhere` and `~/.local/state/everywhere` (`config::adopt_earlier_name`); the old app's files are not touched, and the index is rebuilt.

Packages (`packaging/`): `stage.sh` lays out the installed files once for `make install`, the .deb, the .rpm and a portable tarball with `install.sh`. `.github/workflows/release.yml` builds all three for x86_64 and aarch64 on Ubuntu 24.04 on every `v*` tag and publishes them with `SHA256SUMS`. A Homebrew tap (`itegmark/homebrew-tap`) installs the tarball on Linux; an AUR `PKGBUILD` is kept in `packaging/aur/` for the owner to publish. Not done: Flathub (the sandbox cannot hold the root service, and a file manager needs the whole file system), a PPA, crates.io (`cargo install` would not apply the vendored GPUI patch).

## 10. Testing

| ID | Requirement |
|---|---|
| TEST-1 | `make check` runs formatting, clippy with warnings as errors, and all tests, as in the old project. CI runs it on every push on Ubuntu with the packages of 4.3. |
| TEST-2 | The engine's end-to-end tests are carried over; every engine change (7.3) comes with a test. |
| TEST-3 | `everyfile-fs` operations are tested against real temporary directories: every operation, every conflict choice, every error class (through injected failures), symbolic link loops, FIFOs and sockets, cross-file-system moves (a tmpfs or a second file system where available), cancellation at each stage, a simulated crash at each step of a move or replace, and undo and redo round trips. |
| TEST-4 | Trash behaviour is checked for interoperability against `gio trash` in both directions. |
| TEST-5 | View state (selection model, sort and group, tab history, address parsing, keymap) has unit tests that need no window. Views have UI tests on GPUI Kit's test support (`#[gpui_kit::test]`, headless windows, simulated input). |
| TEST-6 | A screenshot mode, as in the old project, renders the window for a prepared demo tree for visual checks of both themes and both densities. It does not connect to the system's change service and does not ask the session bus who answers "Show in folder" (the render names the answer to show), so a picture does not depend on what runs on the machine that takes it. |
| TEST-7 | Performance budgets of 6.1 are measured by `ew bench` and a UI benchmark; results are recorded per milestone. |
| TEST-8 | Tests and screenshots run with the XDG directories pointed at temporary locations and never read or write the user's real configuration, cache, state or trash. |
| TEST-9 | A manual test list covers what cannot be automated: drag and drop with other apps, clipboard interoperability, device plug and eject, display scales, a dead network mount. It is run before each milestone exit and after each toolkit upgrade. |
| TEST-10 | Extraction is tested with hostile archives: absolute paths, `..`, a link followed by a file through it, hard links out of the tree, device entries, an entry larger than declared, a zip bomb. |
| TEST-11 | The watcher is tested with two users: one user never receives events for directories only the other can reach. |

## 11. Build, packaging and licensing

- BLD-1. One Cargo workspace; release profile as in the old project (fat LTO, one codegen unit).
- BLD-2. Build prerequisites are documented in the README (4.3).
- BLD-3. Licence Apache-2.0. GPUI and GPUI Kit are Apache-2.0. The Lucide icons bundled by
  `gpui-kit-assets` are ISC; they and any bundled fonts are listed in a `NOTICE` file.
- BLD-4. Binary names `everyfile` and `ew`, the desktop entry and the icon keep their names, so
  installing the new app replaces the old one in place.

## 12. Deprecating the old project

| Step | When |
|---|---|
| Copy the old app's engine crate and `ew` into the new workspace. The old app is not changed by this project. | Start of M1 |
| The old README gets a notice pointing to the new project. | M1 exit (search parity reached) |
| `make install` of the new app replaces the old binaries. `config.toml` keeps working (CFG-1); the cache is rebuilt once if its version changed (CFG-4). | M1 exit |
| The old folder is kept as reference until 1.0, then archived. | M4 |

Carried over: the engine, `ew`, the query syntax, configuration file, cache location, both
themes, size and date formatting, the syntax help and About contents, the screenshot aid, the
`make` targets. Dropped: the egui window and its saved preferences.

## 13. Risks

| ID | Risk | Effect | Mitigation |
|---|---|---|---|
| R1 | GPUI is pre-1.0 and its API changes between releases. | Upgrades cost rework. | Exact pins (DEP-1); logic outside the UI crate (DEP-3); upgrade as a separate task. |
| R2 | Dragging files out exists in GPUI 0.3.0 on Wayland only, and offers only `text/uri-list`, no drag image and no feedback on the action taken; X11 is missing. Sandboxed (Flatpak) targets may not be able to open the files. | DND-8 limited; DND-9 blocked. | Trial T5; patch the Linux backend if needed; X11 stays Later. |
| R3 | GPUI 0.3.0's Linux clipboard carries text and images only; file formats need a patch to `gpui_platform_linux` or an upstream change. | DND-2 needs a carried patch, which every GPUI upgrade must rebase. | Trial T7; keep the patch small and offer it upstream; in-app copy and paste (DND-1) does not depend on it. |
| R4 | GPUI Kit's table has single-row selection and no rubber band; the tree takes its whole item list up front. | More custom UI code. | Trial T2, T3, T8; build on `uniform_list`. |
| R5 | The file operation engine is the largest and most dangerous part: data loss bugs. | Loss of user files. | Section 6.3; TEST-3; M1 ships read-only; M2 exit needs a week of real use. |
| R6 | Desktop integration is a long tail (applications, devices, trash, clipboard formats), each with its own specification and quirks. | M3 grows. | Each area is isolated in `everyfile-fs` with its own tests; M3 items are independently shippable. |
| R7 | Incremental index updates change the engine's core data structure. | M4 slips. | Kept out of M1 to M3; rescans are cheap enough meanwhile (about 0.3 s for the full disk with warm caches: 107 ms walk and build, 211 ms metadata; cold caches are slower and unmeasured). |
| R8 | The privileged watcher could leak file names across users. | Security defect. | SEC-3 (no names leave the service), SEC-5; separate review before release; optional install. |
| R9 | COSMIC is a young desktop; window decorations, portals or data transfer may behave differently from GNOME. | Target-specific bugs. | Trial on the real machine first (T1, T5 to T7); GNOME as second test target. |
| R10 | The name "Everywhere" is generic and may clash with existing packages. | Renaming before publication. | Resolved: renamed Everyfile on 2026-12-20 (another desktop app called Everywhere is packaged on the AUR; `everywhere` was taken on crates.io). |
| R11 | GPUI Kit is coupled to one exact GPUI release, depends on a snapshot macro crate (`gpui-pre-macros`) and also targets a separate GPUI build ("GPUI Fast"). | A GPUI fix can only be used once a matching Kit release exists. | Watch both projects before each upgrade; DEP-3 limits the blast radius. |
| R12 | A thread stuck in a dead mount cannot be cancelled or killed. | Leaked threads; a mount that never answers. | ROB-1, ROB-6; trial T14. |
| R13 | On Wayland, apps started by Everyfile may not get focus without an activation token, and GPUI exposes none. | Launched windows open behind or only notify. | OPN-6; trial T15; upstream request. |

## 14. Open questions for the owner

| # | Question | Default used in this document |
|---|---|---|
| Q1 | Published name and application ID (reverse-DNS), and the final folder and repository name. | Answered 2026-12-20: Everyfile, ID `io.github.itegmark.Everyfile`, repository `itegmark/everyfile`, licence Apache-2.0. |
| Q2 | One box or two? Windows has an address bar and a separate search box. | Two fields as in Windows, and the address bar also accepts a search (ADR-6). |
| Q3 | Should search include hidden files when they are hidden in folder views? | Yes, as the old app does (SRC-12). |
| Q4 | Rename on slow second click, as Windows does, on by default? | On, with a setting (KEY-9). |
| Q5 | Which archive formats matter? | zip and tar variants in 1.0; 7z and rar later (OPS-18, OPS-19). |
| Q6 | How much X11 support is wanted, given the drag-out gap? | Works, without drag out. |
| Q7 | Oldest distribution to support. | Ubuntu 26.04 and Pop!_OS 26.04 only. |
| Q8 | Should typing in a folder jump to a name (Windows) or start a search (old Everywhere)? | Jump, with a setting (KEY-7). |
| Q9 | Dates: the old app's fixed `YYYY-MM-DD HH:MM`, or the locale's format as Windows does? | The old format in 1.0 (APP-5); locale Later. |
| Q10 | Should Replace move the replaced file to the trash, making it recoverable, instead of overwriting as Windows does? | Overwrite, confirmed by the conflict choice (SAFE-1). |
| Q11 | Should files inside trash folders appear in search results? | No, except when searching the Trash location (SRC-15). |
| Q12 | Is carrying a patch to GPUI's Linux backend acceptable, to get file copy and paste with other apps before upstream supports it? | Yes for M3, kept small and offered upstream (T7, R3). |
| Q13 | Apply the git-revision patches GPUI's README recommends (`calloop`, `khronos-egl`)? They make the build depend on two git repositories. | Yes (DEP-4). |

## 15. Sources and what was verified

Checked on 2026-12-20. "First-hand" means the source itself was read, not a summary.

| Fact | Source | How |
|---|---|---|
| Versions and licences of `gpui`, `gpui_platform`, `gpui-kit`, `gpui-component`, `gpui-base` | crates.io | `cargo info` |
| Everything in 4.2 and 4.2.1: dependency graph, features, drag out and drop in, clipboard, lists, AccessKit, executors, D-Bus crates, appearance, launching, input, test support, Kit modules | published crate sources of `gpui`, `gpui_platform`, `gpui_platform_linux`, `gpui_renderer_wgpu` 0.3.0 and `gpui-kit`, `gpui-component`, `gpui-base`, `gpui-kit-assets` 1.0.0 from static.crates.io | first-hand, read only (nothing built or run) |
| GPUI is pre-1.0, tracks latest stable Rust, recommended `[patch.crates-io]` entries | `README.md` on the main branch of <https://github.com/zed-industries/gpui> | first-hand |
| Build packages | `.github/actions/linux-deps/action.yml` on the main branch (not the 0.3.0 tag) | first-hand |
| Trash specification details (TRS-1, TRS-4) | <https://specifications.freedesktop.org/trash/latest/> (version 1.0, 2014-01-02) | first-hand |
| COSMIC Files clipboard formats | `src/clipboard.rs` on the master branch of `pop-os/cosmic-files` | first-hand |
| `xdg-terminal-exec --dir=` | the script on the master branch of `Vladimir-csp/xdg-terminal-exec` | first-hand |
| Old project: engine, `ew`, app features, numbers, configuration, cache format | the old app's README, its engine crate, `ew/src/main.rs`, the app's `main.rs`, `actions.rs`, `format.rs` and most of `app.rs` | first-hand |
| Reference machine: Pop!_OS 26.04, COSMIC, Wayland, Rust 1.100.1, installed packages, ext4 root, no `xdg-terminal-exec`, `cosmic-term` and `fusermount3` present, inotify limits, FileManager1 taken at login by `cosmic-files-applet`, which asks with flags 7 and so allows replacement (Dolphin's service file is installed too); the session bus is dbus-broker, which did not notice a service file written while it ran; the session starts XDG autostart entries through systemd's generator; launched apps run in units with `ExitType=cgroup` | the machine | commands |

Not verified first-hand: GNOME (Nautilus) and KDE clipboard formats; the UDisks2 API; the MIME
Applications and Desktop Entry specifications (stated from knowledge); which compositors offer
`xdg-decoration`; GPUI issue #43 (not re-read, no longer needed for the 0.3.0 facts); the
GPUI Kit website. Everything in 4.2.1 is known from code only, so run-time behaviour is still
assigned to the trial: drag out and drop in (T5, T6), the clipboard patch (T7), table capacity
and the f32 scroll step (T2), start time (T4), Orca (T13), hung mounts (T14), activation (T15),
the cost of natural order (T16) and memory (T17).

## Revision history

| Version | Date | Change |
|---|---|---|
| Draft 1 | 2026-12-20 | First version. |
| Draft 2 | 2026-12-20 | Independent review. GPUI facts checked in the crate sources: drag out on Wayland present (X11 absent), clipboard file formats absent (DND-1 redesigned, DND-2 needs a patch), GL fallback, decorations, AccessKit, executors, zbus; DEP-2 settled, DEP-4 added; new 4.2.1. Engine claims checked in the old code; ENG-1 to ENG-3 corrected, ENG-6 added. New: WIN-7, NAV-11, KEY-11, OPS-20 to OPS-22, DND-10, DND-11, DEV-8, OPN-6, OPN-7, SRC-15, CFG-6, ROB-6, SEC-5, TEST-10, TEST-11, T14 to T17, R11 to R13, Q9 to Q13. Tightened: data safety in OPS-3 to OPS-16, TRS-1, TRS-4, SAFE-3, the watcher's design (SEC-3, 7.6), performance budgets, TAB-6, LST-3, CLI-2, CLI-6. Moved to M2: Trash location and restore (TRS-2, TRS-3, NAV-1). `--new-window` moved to M2. Nothing deleted. |
| Draft 3 | 2026-12-20 | M2 built: 9.1 records what is done, what the engine review found and fixed, and what is open. |
| Draft 4 | 2026-12-20 | M2 leftovers, M3 and M4 built: 9.1 updated, 9.2 to 9.4 added. |
| Draft 5 | 2026-12-20 | Renamed Everyfile and published (9.5); M5 macOS and Windows added; R10 and Q1 resolved. |
| Draft 6 | 2026-12-20 | After the release: WIN-4 (the "…" menu sits after View), TEST-6, the watchd trial (9.3). CLI-6 rebuilt as a background service that takes the name also on COSMIC; CLI-2 gains `--folder`, `--select`, `--properties`; CLI-4 gains the login entry. 9.2's "not possible on COSMIC" was wrong and is corrected. CLI-3: no start without a display stays behind. `make check`: 233 tests. |
