#!/bin/sh
# Builds an .rpm of Everyfile from release binaries with rpmbuild (Fedora, openSUSE):
#
#   packaging/rpm.sh OUT_DIR
#
# The same files as the .deb (packaging/stage.sh under /usr). Library requirements are
# found by rpmbuild from the binaries. The watcher's unit is installed but not enabled.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=$(realpath -m "${1:?usage: packaging/rpm.sh OUT_DIR}")
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
cargo build --release --manifest-path "$root/Cargo.toml" -p everyfile -p ew -p everyfile-watchd

top=$(mktemp -d)
trap 'rm -rf "$top"' EXIT
staged="$top/staged"
"$root/packaging/stage.sh" "$staged" /usr
mkdir -p "$top/SPECS" "$top/RPMS"
cat > "$top/SPECS/everyfile.spec" <<SPEC
Name:           everyfile
Version:        $version
Release:        1
Summary:        File explorer with instant whole-disk search
License:        Apache-2.0
URL:            https://github.com/itegmark/everyfile
Recommends:     xdg-utils
Suggests:       udisks2

%global debug_package %{nil}
%global __strip /bin/true

%description
Everyfile is a file explorer in the style of Windows 11's File Explorer, with an index of
every file name on the computer that searches as you type. ew is its command-line search.
The optional everyfile-watchd service keeps the index current
(sudo systemctl enable --now everyfile-watchd).

%install
mkdir -p %{buildroot}
cp -a $staged/. %{buildroot}/

%preun
if [ \$1 -eq 0 ] && command -v systemctl >/dev/null; then
  systemctl disable --now everyfile-watchd.service >/dev/null 2>&1 || :
fi

%files
%license /usr/share/doc/everyfile/LICENSE
%doc /usr/share/doc/everyfile/NOTICE
%doc /usr/share/doc/everyfile/README.md
/usr/bin/everyfile
/usr/bin/ew
/usr/libexec/everyfile
/usr/lib/systemd/system/everyfile-watchd.service
/usr/share/applications/io.github.itegmark.Everyfile.desktop
/usr/share/icons/hicolor/scalable/apps/io.github.itegmark.Everyfile.svg
/usr/share/metainfo/io.github.itegmark.Everyfile.metainfo.xml
SPEC
rpmbuild --define "_topdir $top" -bb "$top/SPECS/everyfile.spec" >/dev/null
mkdir -p "$out"
cp "$top"/RPMS/*/*.rpm "$out/"
ls "$out"/everyfile-"$version"-*.rpm
