# Changelog

## Unreleased

- The "…" menu (undo, shortcuts, Settings, About) sits directly after View in the command
  bar. At the window's far right edge it was too easy to overlook.
- Settings shows which theme and row height are chosen.
- "Show in folder" and "Open containing folder" in other apps open Everyfile when it is
  the default file manager, also on COSMIC, where the desktop's own file manager used to
  answer them. A background service without a window (`everyfile --dbus-service`) holds
  `org.freedesktop.FileManager1` from login on; "Make Everyfile the default" in Settings
  installs its login entry and starts it, "Stop being the default" removes both. If
  Everyfile already is your default file manager, the next start adds the login entry.
- Settings says who answers "Show in folder" in the current session.
- New on the command line: `--select PATH` opens PATH's folder with PATH selected,
  `--properties PATH` also shows its properties, `--folder PATH` opens PATH as a folder.
- Fixed: started where no display is set, Everyfile stayed behind as a process with a
  window nobody could see. It now says so and ends; a second start still hands its
  request to the running app.
- Fixed: a warning written after the terminal that started Everyfile was closed could
  stop one of its threads.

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
