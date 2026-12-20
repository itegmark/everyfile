#!/bin/sh
# Renders Everyfile off screen over a made-up home folder (TRD TEST-6, APP-8) and saves
# PNG files: both themes and both densities, a folder view and a search.
#
#   scripts/screenshot.sh OUT_DIR
#
# Nothing of the real home is read or written: HOME and every XDG folder point into a
# temporary demo tree.
set -eu
out=$(realpath -m "${1:?usage: scripts/screenshot.sh OUT_DIR}")
root=$(cd "$(dirname "$0")/.." && pwd)
mkdir -p "$out"
cargo build --manifest-path "$root/Cargo.toml" -p everyfile --features screenshot
bin="${CARGO_TARGET_DIR:-$root/target}/debug/everyfile"

demo=$(mktemp -d)
trap 'rm -rf "$demo"' EXIT
h="$demo/home"
mk() { mkdir -p "$(dirname "$1")"; head -c "${2:-1200}" /dev/zero > "$1"; }
for d in Desktop Documents Downloads Music Pictures Videos Projects; do mkdir -p "$h/$d"; done
mk "$h/Documents/Annual report 2024.pdf" 482000
mk "$h/Documents/Annual report 2025.pdf" 517000
mk "$h/Documents/Budget 2026.xlsx" 38000
mk "$h/Documents/Meeting notes.md" 4100
mk "$h/Documents/Contracts/Lease agreement.pdf" 210000
mk "$h/Documents/Contracts/Supplier terms.docx" 52000
mk "$h/Documents/Taxes/2025/Receipt 1.pdf" 61000
mk "$h/Documents/Taxes/2025/Receipt 2.pdf" 64000
mk "$h/Documents/Taxes/2025/Receipt 10.pdf" 59000
mk "$h/Documents/Letters/Cover letter.odt" 18000
mk "$h/Documents/.backup.tar" 900000
( cd "$h/Documents" && python3 -c 'import sys,zipfile
z=zipfile.ZipFile(sys.argv[1],"w")
for n in ("photos/beach.jpg","photos/sunset.png","notes.txt"): z.writestr(n, b"x"*2000)
z.close()' "$h/Downloads/archive-2026.zip" )
mk "$h/Downloads/installer.AppImage" 88000000
mk "$h/Downloads/paper-on-indexing.pdf" 1200000
mk "$h/Pictures/Holiday/beach-01.jpg" 2400000
mk "$h/Pictures/Holiday/beach-02.jpg" 2300000
mk "$h/Pictures/Holiday/sunset.png" 4100000
mk "$h/Pictures/Screenshots/report-draft.png" 310000
mk "$h/Music/Album/01 Opening.flac" 31000000
mk "$h/Music/Album/02 Report from the coast.flac" 29000000
mk "$h/Videos/trip.mp4" 154000000
mk "$h/Projects/atlas/Cargo.toml" 640
mk "$h/Projects/atlas/README.md" 3100
mk "$h/Projects/atlas/src/main.rs" 8200
mk "$h/Projects/atlas/src/report.rs" 5100
mk "$h/Projects/atlas/src/index.rs" 12400
mk "$h/Desktop/todo.txt" 300
mk "$h/Documents/Letters/Meeting notes.md" 2900
# Two items in the trash, as gio would leave them.
mkdir -p "$h/.local/share/Trash/files" "$h/.local/share/Trash/info"
for n in "Old draft.docx" "Unused photos"; do
  case $n in *.docx) mk "$h/.local/share/Trash/files/$n" 24000 ;; *) mkdir -p "$h/.local/share/Trash/files/$n"; mk "$h/.local/share/Trash/files/$n/img-1.jpg" 900000 ;; esac
  case $n in *.docx) when=2026-12-14T10:20:00 ;; *) when=2026-12-17T16:45:00 ;; esac
  printf '[Trash Info]\nPath=%s\nDeletionDate=%s\n' "$h/Documents/$(printf %s "$n" | sed 's/ /%20/g')" "$when" > "$h/.local/share/Trash/info/$n.trashinfo"
done
mkdir -p "$h/.config/everyfile"
cat > "$h/.config/user-dirs.dirs" <<'X'
XDG_DESKTOP_DIR="$HOME/Desktop"
XDG_DOWNLOAD_DIR="$HOME/Downloads"
XDG_DOCUMENTS_DIR="$HOME/Documents"
XDG_MUSIC_DIR="$HOME/Music"
XDG_PICTURES_DIR="$HOME/Pictures"
XDG_VIDEOS_DIR="$HOME/Videos"
X
printf 'roots = ["%s"]\n' "$h" > "$h/.config/everyfile/config.toml"
# Spread the dates a little.
i=0
find "$h" -mindepth 1 | sort | while read -r f; do
  i=$((i + 1)); touch -d "2026-12-$(( (i % 18) + 1 )) $(( i % 24 )):$(( (i * 7) % 60 ))" "$f"
done

shoot() { # name theme density args... (DO=state picks an M2 view; ANSWERS: see below)
  name=$1 theme=$2 density=$3; shift 3
  printf 'theme = "%s"\ndensity = "%s"\nrestore_tabs = false\n' "$theme" "$density" > "$h/.config/everyfile/settings.toml"
  rm -rf "$h/.local/state/everyfile"
  (cd "$h" && env -u XDG_CONFIG_HOME -u XDG_CACHE_HOME -u XDG_STATE_HOME -u XDG_DATA_HOME \
    HOME="$h" EVERYFILE_SCREENSHOT="$out/$name.png" EVERYFILE_SCREENSHOT_DO="${DO:-}" \
    EVERYFILE_SCREENSHOT_ANSWERS="${ANSWERS:-}" "$bin" "$@")
  echo "$out/$name.png"
}
shoot folder-palenight palenight compact "$h/Documents"
shoot folder-blueberry blueberry compact "$h/Documents"
shoot search-palenight palenight comfortable --search report
shoot search-blueberry blueberry comfortable --search report
DO=trash shoot trash-palenight palenight compact "$h"
DO=rename shoot rename-palenight palenight compact "$h/Documents"
DO=properties shoot properties-palenight palenight compact "$h/Documents"
DO=conflict shoot conflict-blueberry blueberry compact "$h/Documents"
DO=progress shoot after-copy-palenight palenight compact "$h/Desktop"
DO=group shoot group-type-blueberry blueberry compact "$h/Documents"
DO=group-date shoot group-date-palenight palenight compact "$h/Downloads"
DO=devices shoot devices-palenight palenight compact "$h"
DO=settings shoot settings-palenight palenight compact "$h"
DO=extract shoot extract-palenight palenight compact "$h/Downloads"
# What another app's "Show in folder" asks for (CLI-6): a folder selected in its parent.
DO= shoot select-palenight palenight compact --select "$h/Documents/Contracts"
# Settings where Everyfile is the default file manager (CLI-4): the files the button
# writes, in the demo home. ANSWERS names who holds "Show in folder" in the picture, since
# a render never asks the real session: Everyfile, or a desktop's own file manager.
mkdir -p "$h/.local/share/applications" "$h/.local/share/dbus-1/services"
printf '[Desktop Entry]\nType=Application\nName=Everyfile\nExec=everyfile %%U\nMimeType=inode/directory;\n' \
  > "$h/.local/share/applications/io.github.itegmark.Everyfile.desktop"
printf '[Default Applications]\ninode/directory=io.github.itegmark.Everyfile.desktop;\n' > "$h/.config/mimeapps.list"
printf '# Written by Everyfile (Settings, make default file manager).\n[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=/usr/bin/everyfile --dbus-service\n' \
  > "$h/.local/share/dbus-1/services/org.freedesktop.FileManager1.service"
DO=settings ANSWERS=everyfile shoot settings-default-palenight palenight compact "$h"
DO=settings ANSWERS=other shoot settings-default-waiting-blueberry blueberry compact "$h"
