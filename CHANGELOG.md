# Changelog

## 0.3.0 — 2026-12-20

First public release, under the name Everyfile (it was developed as Everywhere).

- Browse: tabs, navigation pane with pins and devices, address bar with breadcrumb menus,
  details view with sorting, grouping and column choice, Windows-style selection and keys.
- Search: the current folder or the whole computer, as you type, with match case, full
  path, regex and the query syntax of the earlier app; `ew` on the command line.
- File operations: copy, move, rename, new, trash and delete, the Trash with restore, a job
  queue with progress, conflict and error questions, and undo and redo for the whole app.
- Desktop: clipboard and drag and drop with other apps, Open with and default apps,
  removable drives with mount and eject, compress and extract, default file manager
  (`org.freedesktop.FileManager1`).
- Live index: folders that change are applied to the index without a rescan; the optional
  `everyfile-watchd` service (fanotify) reports changes from every program.
- Packages: .deb, .rpm and a portable tarball for x86_64 and aarch64.

Settings from the development name are copied once from `~/.config/everywhere` and
`~/.local/state/everywhere`.
