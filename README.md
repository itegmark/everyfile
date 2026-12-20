# Everyfile

A file explorer for Linux in the spirit of the Windows 11 File Explorer, with instant
whole-disk search built in. Type in the search box and every file name on the computer is
searched as you type, in about a millisecond.

![A folder in Everyfile](docs/screenshots/folder-palenight.png)

![Searching the whole computer](docs/screenshots/search-blueberry.png)

Everyfile is written in Rust with [GPUI](https://github.com/zed-industries/gpui) and GPUI
Kit. It runs on Linux (Wayland and X11); macOS and Windows are not supported yet.

> **Status: 0.3, early.** Everything below is built and covered by tests where a test can
> reach it, but the app is new and has had little use on real desktops. Keep backups while
> you try its file operations. Bug reports are welcome.

## Install

Download from the [latest release](https://github.com/itegmark/everyfile/releases/latest)
(x86_64 and aarch64):

```sh
# Debian, Ubuntu, Pop!_OS, Mint
sudo apt install ./everyfile_0.3.0_amd64.deb

# Fedora, openSUSE
sudo dnf install ./everyfile-0.3.0-1.x86_64.rpm

# Any distribution: into ~/.local (or /usr/local as root)
tar xzf everyfile-0.3.0-x86_64-linux.tar.gz
everyfile-0.3.0-x86_64-linux/install.sh
```

Homebrew on Linux:

```sh
brew install itegmark/tap/everyfile
```

The tarball and Homebrew use the desktop libraries your distribution already has
(libxkbcommon, Wayland, libxcb, fontconfig, a Vulkan driver); the .deb and .rpm install
them when missing.

Then start **Everyfile** from your app menu, or run `everyfile`. The first start indexes
the disk in the background; browsing works at once.

### Keeping the index current (optional)

Everyfile applies its own changes and those in open folders to the index at once; changes
made by other programs elsewhere appear at the next rescan (every 30 minutes, and when the
window comes back into focus). The optional `everyfile-watchd` service reports every change
on the indexed disks as it happens. It needs root once to enable:

```sh
sudo systemctl enable --now everyfile-watchd
```

It uses fanotify, runs as a dynamic user with only `CAP_SYS_ADMIN`, and tells each user
only about folders that user can read. The status bar says "live" while it is connected.

## What it does

**Browse**

- Tabs in the title bar; Back, Forward, Up; an address bar with breadcrumbs (each separator
  opens a menu of subfolders) that also takes typed paths.
- A navigation pane with pinned folders, Everywhere (search), devices and the Trash.
- A details view: sort, resize and choose columns, group by type, date or size, folder
  sizes from the index. Selection and keys as in Windows.
- Palenight (dark) and Blueberry (light) themes; compact and comfortable rows.

**Search**

- The current folder and below, or the whole computer (Ctrl+Shift+F). Match case, full
  path, regex, and a query syntax: `ext:pdf`, `size:>100mb`, `!word`, … (… → Search syntax).
- `ew`, the same search on the command line: `ew report ext:pdf`.

**Work with files**

- Cut, copy, paste, rename in place, new folder or file from templates, trash and delete,
  the Trash with restore.
- A job queue with progress, pause and cancel; name conflicts ask Replace, Skip or Keep
  both; undo and redo for the whole app.
- Copies appear under their final name only when complete; a move across drives deletes
  each original only after its copy is on disk.
- Compress to zip, tar.zst or tar.gz; extract here or into a folder.

**Work with the desktop**

- Copy and paste, and drag and drop, with other file managers and apps.
- Open with and the default app for each type; Open in terminal.
- Removable drives appear when plugged in; mount, eject and a Devices overview.
- Settings ▸ File manager makes Everyfile the default: folders opened by other apps open
  in it, and "Show in folder" or "Open containing folder" in other apps shows the item in
  Everyfile. A small background service without a window, started at login, answers those
  requests (`org.freedesktop.FileManager1`); on COSMIC it takes over from the desktop's
  own file manager.

![Grouping by type](docs/screenshots/group-type-blueberry.png)

## Build from source

Rust 1.95 or later, and on Debian or Ubuntu:

```sh
sudo apt install build-essential pkg-config libfontconfig-dev libwayland-dev \
  libx11-xcb-dev libxcb-randr0-dev libxcb-xfixes0-dev libxkbcommon-dev \
  libxkbcommon-x11-dev mesa-vulkan-drivers
```

Then:

```sh
cargo run --release -p everyfile          # the explorer
cargo run --release -p everyfile -- ~/Documents --search report
make install                              # into ~/.local; sudo make install PREFIX=/usr/local
make check                                # fmt, clippy -D warnings, tests
make deb rpm tar                          # packages in target/dist
```

`scripts/screenshot.sh OUT_DIR` renders the window off screen over a made-up home folder,
so pictures never show real files. `scripts/test-casefold.sh` runs the test that needs a
case-insensitive folder (in a user namespace, without root).

Files: settings in `~/.config/everyfile/settings.toml`, indexed folders in
`~/.config/everyfile/config.toml` (`ew config` shows them), tabs and window state in
`~/.local/state/everyfile/state.toml`, the index in `~/.cache/everyfile/index.bin`.

## How it is built

| Crate | What it is |
|---|---|
| `everyfile-core` | The engine: parallel scanner, in-memory name index, search, incremental updates, saved index |
| `everyfile-fs` | Folder listing, watching, file operations with undo, trash, devices, file types |
| `everyfile-archive` | Compress and extract, with safe paths |
| `everyfile-system` | UDisks2, mount-table watching, the FileManager1 D-Bus service |
| `everyfile-desktop` | Desktop entries, default apps, launching, terminals |
| `everyfile-watchd` | The optional change service (fanotify) and its client |
| `everyfile` | The GPUI app |
| `ew` | The command-line search |

GPUI's Linux platform crate is vendored with two small patches (file lists on the
clipboard, activation tokens); see `vendor/gpui_platform_linux/EVERYFILE-PATCH.md`. The
design, requirements and the status of each part are in [TRD.md](TRD.md).

## Contributing

Issues and pull requests are welcome. Please run `make check` before sending a change.
Pictures in issues and in this repository must not show real file names: use
`scripts/screenshot.sh`.

## License

Apache-2.0, see [LICENSE](LICENSE). Third-party notices are in [NOTICE](NOTICE).
