# Everyfile patch to `gpui_platform_linux`

Vendored copy of the published crate **`gpui_platform_linux` 0.3.0** (crates.io, checksum
`661f1ddbc3dd778f083f4bdffc931dfc13ad02c6d4c1b6b434c4b85dbcf12f51`), with two small changes. The first is
**file lists on the clipboard** (TRD DND-2, trial T7, risk R3, question Q12); the second, handed-over activation tokens, is described under "Second change" below. It is wired into
the build by the workspace `Cargo.toml`:

```toml
[patch.crates-io]
gpui_platform_linux = { path = "vendor/gpui_platform_linux" }
```

The `gpui` crate itself is **not** patched: `gpui::ClipboardEntry::ExternalPaths` already exists in
0.3.0; only the Linux backend ignored it.

## Why

GPUI 0.3.0's Linux backends write text only (`text/plain;charset=utf-8`, `UTF8_STRING`,
`text/plain`) and read text or images (TRD 4.2.1). File managers exchange files through other
MIME types, so files copied in Everyfile pasted into Nautilus, COSMIC Files or Dolphin as text at
best, and files copied there never reached Everyfile as files.

## What changed

| File | Change |
|---|---|
| `src/linux/file_clipboard.rs` (new) | Pure encode/decode of the payloads, the cut/copy convention, input validation, unit tests. Shared by both backends. |
| `src/linux.rs` | `mod file_clipboard;` (+3 lines) |
| `src/linux/wayland/clipboard.rs` | Keeps the encoded file list next to `contents`; `send` answers file MIME types; `read` tries a file list before text and images (+39/-2) |
| `src/linux/wayland/client.rs` | `write_to_clipboard` also offers the file MIME types (+4) |
| `src/linux/x11/clipboard.rs` | Three atoms; `set_files`; `get_file_list` (+73/-1) |
| `src/linux/x11/client.rs` | `write_to_clipboard` uses `set_files` for file lists; `read_from_clipboard` tries `get_file_list` first (+21) |

Every change is marked with an `EVERYFILE PATCH` comment. The full diff against the published
crate is `everyfile.patch` in this directory (apply with `patch -p1` from the crate root).

Untouched: the primary selection (text only, as upstream), drag and drop, images, and every item
that has no `ExternalPaths` entry: such items take exactly the upstream code path, so text
clipboard behaviour is unchanged for all other callers.

## Convention (app side)

Documented in the module doc of `src/linux/file_clipboard.rs`.

* An item is a **file list** when it has a `ClipboardEntry::ExternalPaths` entry with paths.
* It is a **cut** when it also has a `ClipboardEntry::String` whose metadata is exactly
  `"x-everyfile-cut"` (`file_clipboard::CUT_MARKER`); otherwise a copy.
* Plain text offered to other programs: the item's `String` entries concatenated, or the paths
  one per line when those are empty.
* Read from another program, a file list comes back as
  `[ExternalPaths(paths), String { text, metadata }]`: `text` is the source's own plain text if
  it offered one (so `item.text()` is what it was before the patch), else the paths one per line;
  `metadata` is `Some("x-everyfile-cut")` for a cut, else `None`.
* In-process reads (our own clipboard) return the item exactly as written, as upstream.

## Formats

Written for a file list, besides the text types:

| MIME type | Content |
|---|---|
| `x-special/gnome-copied-files` | `copy` or `cut`, then `\n` + one `file://` URI per line, no trailing newline (as Nautilus) |
| `text/uri-list` | one `file://` URI per line, each ending in `\r\n` (RFC 2483) |
| `application/x-kde-cutselection` | `1`, offered only for a cut |

Read: `x-special/gnome-copied-files` first; if absent or malformed, `text/uri-list` plus
`application/x-kde-cutselection` (cut when its first byte is `1`, as KIO reads it). If neither
yields a valid path, the upstream text/image read runs.

On X11 the file list is offered as `UTF8_STRING`, `x-special/gnome-copied-files`,
`text/uri-list` (+ `application/x-kde-cutselection`).

## Validation of incoming data (ROB-3)

Payloads over 16 MiB or with more than 100,000 URIs are rejected whole (a silently truncated
paste would be worse). Non-UTF-8 payloads are rejected. Blank and `#` lines are skipped. Only
`file://` URIs with an empty or `localhost` host are kept; malformed lines, other schemes, remote
hosts, paths containing NUL and paths over 4096 bytes are skipped with a log line.

## Limitations

* **Wayland**: full read and write. Writing needs a recent keyboard or pointer serial, as upstream
  (`write_to_clipboard` is ignored otherwise, with a warning).
* **X11**: read and write work through the same code, but with upstream's X11 limits: payloads
  are sent in one property (no INCR on the serving side), so very large lists may fail with some
  X servers; upstream advertises `text/plain;charset=utf-8` in TARGETS but only serves
  `UTF8_STRING` (unchanged by this patch). Each read from another program opens one extra X
  connection for the TARGETS query (as upstream does per read).
* Reading a file list costs one or two extra pipe reads (Wayland) or conversions (X11) on the
  main thread, with upstream's timeouts.
* A side effect for text callers: if another program offers a file list but no plain text, a
  paste into a text field now yields the paths one per line instead of nothing.
* Interoperability with other apps **cannot be tested headlessly**; only the pure encode/decode
  functions have unit tests. Run TEST-9 below on the real machine.

## Tests

```sh
# Pure functions (encode/decode, limits, convention), in this crate:
#   needs the crate's `test-support` feature because upstream's own tests use #[gpui::test];
#   cargo refuses --features for a non-member, so run it from a throwaway workspace whose
#   Cargo.toml depends on this path with features = ["test-support"] (copy the main Cargo.lock
#   there to keep versions), then:
cargo test -p gpui_platform_linux --lib file_clipboard
```

### Manual test list (TEST-9), clipboard interoperability

Run on COSMIC (Wayland) first, then GNOME (Nautilus) and, if available, KDE (Dolphin) and an X11
session. Use files whose names contain a space, `#`, `%` and a non-ASCII letter.

1. Everyfile → other: select two files, Copy. In COSMIC Files / Nautilus / Dolphin, Paste into
   another folder: both are copied, originals stay.
2. Same with Cut: the other file manager moves the files (originals gone).
3. Paste in a text editor after step 1: the absolute paths appear, one per line.
4. Other → Everyfile: Copy two files in COSMIC Files, Paste in Everyfile: copied.
5. Cut in COSMIC Files / Nautilus (gnome-copied-files `cut`), Paste in Everyfile: moved.
6. Cut in Dolphin (uri-list + `application/x-kde-cutselection` = `1`), Paste in Everyfile: moved;
   Copy in Dolphin: copied.
7. Copy plain text (a path typed in an editor), Paste in Everyfile's address bar: plain text
   still pastes as before; Paste in the file list does not treat it as files unless the app does
   so on purpose.
8. Copy a URL in a browser, paste in Everyfile's text fields: unchanged.
9. Copy in Everyfile, quit Everyfile, paste elsewhere (clipboard manager handover; X11 only, and
   on Wayland only with a clipboard manager).
10. Copy 5,000 files, paste elsewhere and back (performance, no truncation).
11. Repeat 1, 4, 5 in an X11 session.

## Re-applying on a GPUI upgrade (DEP-1)

A GPUI upgrade is its own change. For `gpui_platform_linux` version `X`:

1. Copy the new published sources:
   `cp -r ~/.cargo/registry/src/index.crates.io-*/gpui_platform_linux-X vendor/gpui_platform_linux.new`
   (`cargo fetch` first if absent), delete `.cargo-ok`.
2. `cd vendor/gpui_platform_linux.new && patch -p1 < ../gpui_platform_linux/everyfile.patch`;
   resolve rejects by hand, searching the old tree for `EVERYFILE PATCH`.
3. Check upstream first: if it now writes and reads `ExternalPaths` itself, drop the patch and the
   `[patch.crates-io]` entry, and adapt the app to upstream's cut/copy representation.
4. Copy over this file and `src/linux/file_clipboard.rs`, regenerate `everyfile.patch` against
   the new published sources, replace the old directory, update the version and checksum above.
5. Run the unit tests, `cargo build -p everyfile`, and TEST-9.

Upstream: offer this to `zed-industries/gpui` (T7 asks for an upstream discussion); a proper
upstream API would carry cut/copy explicitly instead of the metadata marker.

## Second change: activation tokens handed over (CLI-3, CLI-6)

Upstream uses an XDG activation token only from the app's own start-up environment. The
single-instance hand-over and the `org.freedesktop.FileManager1` methods bring a token from
another process. `gpui_platform_linux::hand_activation_token(token)` stores it; the next
window opened (`consume_startup_activation_token` in `wayland/client.rs`) or activated
(`WaylandWindow::activate` in `wayland/window.rs`) passes it to `xdg_activation_v1.activate`
instead. Files: `src/gpui_platform_linux.rs`, `src/linux.rs`, `src/linux/wayland/client.rs`,
`src/linux/wayland/window.rs`; all marked `EVERYFILE PATCH`. X11 ignores the token.
Manual test: with Everyfile running and focused elsewhere, run `everyfile ~/Documents`
from a launcher; the existing app's new window must come to the front, not only flash.
