#!/bin/sh
# Builds a .deb of Everyfile (TRD CLI-8) from release binaries, without cargo-deb:
#
#   packaging/deb.sh OUT_DIR
#
# The package installs the files of packaging/stage.sh under /usr: everyfile, ew,
# everyfile-watchd, the desktop entry, icon, AppStream metadata and the watcher's unit.
# The unit is not enabled: the live index is opt-in
# (`sudo systemctl enable --now everyfile-watchd`).
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=$(realpath -m "${1:?usage: packaging/deb.sh OUT_DIR}")
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
arch=$(dpkg --print-architecture)
cargo build --release --manifest-path "$root/Cargo.toml" -p everyfile -p ew -p everyfile-watchd

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
pkg="$stage/everyfile_${version}_$arch"
"$root/packaging/stage.sh" "$pkg" /usr
# Debian keeps the licence as `copyright`.
mv "$pkg/usr/share/doc/everyfile/LICENSE" "$pkg/usr/share/doc/everyfile/copyright"

# Library dependencies from the binaries, when dpkg-shlibdeps is there; else a fixed list.
depends="libc6, libgcc-s1, libfontconfig1, libfreetype6, libwayland-client0, libxkbcommon0, libxkbcommon-x11-0, libx11-xcb1, libxcb1, libvulkan1"
if command -v dpkg-shlibdeps >/dev/null; then
  mkdir -p "$stage/debian" && : > "$stage/debian/control"
  found=$(cd "$stage" && dpkg-shlibdeps -O "$pkg/usr/bin/everyfile" "$pkg/usr/bin/ew" \
    "$pkg/usr/libexec/everyfile/everyfile-watchd" 2>/dev/null | sed -n 's/^shlibs:Depends=//p')
  [ -n "$found" ] && depends="$found, libvulkan1 | mesa-vulkan-drivers"
fi
size=$(du -sk "$pkg/usr" | cut -f1)
mkdir -p "$pkg/DEBIAN"
cat > "$pkg/DEBIAN/control" <<CONTROL
Package: everyfile
Version: $version
Architecture: $arch
Maintainer: Ilya Tegmark <1183629+itegmark@users.noreply.github.com>
Installed-Size: $size
Depends: $depends
Recommends: xdg-utils
Suggests: udisks2
Section: utils
Priority: optional
Homepage: https://github.com/itegmark/everyfile
Description: File explorer with instant whole-disk search
 Everyfile is a file explorer in the style of Windows 11's File Explorer, with an
 index of every file name on the computer that searches as you type. It has tabs,
 a navigation pane, file operations with undo, devices and archives. ew is its
 command-line search. The optional everyfile-watchd service keeps the index
 current (sudo systemctl enable --now everyfile-watchd).
CONTROL
cat > "$pkg/DEBIAN/postinst" <<'POST'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
  command -v update-desktop-database >/dev/null && update-desktop-database -q /usr/share/applications || true
  command -v gtk-update-icon-cache >/dev/null && gtk-update-icon-cache -q /usr/share/icons/hicolor || true
  command -v systemctl >/dev/null && systemctl daemon-reload >/dev/null 2>&1 || true
fi
POST
cat > "$pkg/DEBIAN/prerm" <<'PRE'
#!/bin/sh
set -e
if [ "$1" = remove ] && command -v systemctl >/dev/null; then
  systemctl disable --now everyfile-watchd.service >/dev/null 2>&1 || true
fi
PRE
chmod 755 "$pkg/DEBIAN/postinst" "$pkg/DEBIAN/prerm"
mkdir -p "$out"
fakeroot dpkg-deb --build --root-owner-group "$pkg" "$out/" >/dev/null
echo "$out/everyfile_${version}_$arch.deb"
