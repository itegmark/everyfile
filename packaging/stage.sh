#!/bin/sh
# Lays out an installed Everyfile under DESTDIR, from release binaries already built
# (`cargo build --release -p everyfile -p ew -p everyfile-watchd`). Used by `make install`
# and by the .deb, .rpm and tarball scripts, so every package holds the same files.
#
#   packaging/stage.sh DESTDIR [PREFIX]      (PREFIX defaults to /usr)
#
# The desktop entry names `everyfile` on PATH when PREFIX is /usr or /usr/local, and the
# full path otherwise (for ~/.local). The watcher's systemd unit is installed but never
# enabled: the live index is opt-in.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
dest=${1:?usage: packaging/stage.sh DESTDIR [PREFIX]}
prefix=${2:-/usr}
target="${CARGO_TARGET_DIR:-$root/target}/release"
id=io.github.itegmark.Everyfile
d="$dest$prefix"

install -Dm755 "$target/everyfile" "$d/bin/everyfile"
install -Dm755 "$target/ew" "$d/bin/ew"
install -Dm755 "$target/everyfile-watchd" "$d/libexec/everyfile/everyfile-watchd"
strip "$d/bin/everyfile" "$d/bin/ew" "$d/libexec/everyfile/everyfile-watchd" 2>/dev/null || true

mkdir -p "$d/lib/systemd/system"
sed "s|^ExecStart=[^ ]*|ExecStart=$prefix/libexec/everyfile/everyfile-watchd|" \
  "$root/crates/everyfile-watchd/everyfile-watchd.service" > "$d/lib/systemd/system/everyfile-watchd.service"
chmod 644 "$d/lib/systemd/system/everyfile-watchd.service"

mkdir -p "$d/share/applications"
case $prefix in
  /usr | /usr/local) cp "$root/packaging/$id.desktop" "$d/share/applications/$id.desktop" ;;
  *) sed "s|^Exec=everyfile|Exec=$prefix/bin/everyfile|" "$root/packaging/$id.desktop" \
       > "$d/share/applications/$id.desktop" ;;
esac
chmod 644 "$d/share/applications/$id.desktop"
install -Dm644 "$root/packaging/$id.svg" "$d/share/icons/hicolor/scalable/apps/$id.svg"
install -Dm644 "$root/packaging/$id.metainfo.xml" "$d/share/metainfo/$id.metainfo.xml"
install -Dm644 "$root/LICENSE" "$d/share/doc/everyfile/LICENSE"
install -Dm644 "$root/NOTICE" "$d/share/doc/everyfile/NOTICE"
install -Dm644 "$root/README.md" "$d/share/doc/everyfile/README.md"
