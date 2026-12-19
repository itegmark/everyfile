#!/bin/sh
# Builds a portable tarball of Everyfile for any Linux distribution:
#
#   packaging/tar.sh OUT_DIR      -> everyfile-VERSION-ARCH-linux.tar.gz
#
# Inside: bin/, libexec/, lib/systemd/, share/ and install.sh, which copies them into a
# prefix (~/.local by default, /usr/local as root). Homebrew and the AUR package use it.
set -eu
root=$(cd "$(dirname "$0")/.." && pwd)
out=$(realpath -m "${1:?usage: packaging/tar.sh OUT_DIR}")
version=$(sed -n 's/^version = "\(.*\)"/\1/p' "$root/Cargo.toml" | head -1)
arch=$(uname -m)
cargo build --release --manifest-path "$root/Cargo.toml" -p everyfile -p ew -p everyfile-watchd

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
name="everyfile-$version-$arch-linux"
"$root/packaging/stage.sh" "$stage/tree" /usr/local
mv "$stage/tree/usr/local" "$stage/$name"
cat > "$stage/$name/install.sh" <<'INSTALL'
#!/bin/sh
# Installs Everyfile into PREFIX: ~/.local by default, /usr/local when run as root.
#   ./install.sh [PREFIX]
set -eu
here=$(cd "$(dirname "$0")" && pwd)
if [ "$(id -u)" = 0 ]; then prefix=${1:-/usr/local}; else prefix=${1:-$HOME/.local}; fi
for f in $(cd "$here" && find bin libexec lib share -type f); do
  install -Dm"$( [ -x "$here/$f" ] && echo 755 || echo 644 )" "$here/$f" "$prefix/$f"
done
id=io.github.itegmark.Everyfile
case $prefix in
  /usr | /usr/local) ;;
  *) sed -i "s|^Exec=everyfile|Exec=$prefix/bin/everyfile|" "$prefix/share/applications/$id.desktop" ;;
esac
sed -i "s|^ExecStart=[^ ]*|ExecStart=$prefix/libexec/everyfile/everyfile-watchd|" \
  "$prefix/lib/systemd/system/everyfile-watchd.service"
command -v update-desktop-database >/dev/null && update-desktop-database -q "$prefix/share/applications" || true
echo "Installed Everyfile into $prefix. Run: everyfile"
INSTALL
chmod 755 "$stage/$name/install.sh"
mkdir -p "$out"
tar -C "$stage" -czf "$out/$name.tar.gz" --owner=0 --group=0 "$name"
echo "$out/$name.tar.gz"
