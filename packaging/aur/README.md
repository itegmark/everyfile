# AUR package

`everyfile-bin/PKGBUILD` installs the release tarball. To publish or update it on the AUR
(needs an AUR account with an SSH key):

```sh
git clone ssh://aur@aur.archlinux.org/everyfile-bin.git aur-everyfile-bin
cp PKGBUILD aur-everyfile-bin/ && cd aur-everyfile-bin
makepkg --printsrcinfo > .SRCINFO
git add PKGBUILD .SRCINFO && git commit -m "everyfile-bin 0.3.0" && git push
```

For a new release, change `pkgver` and the two `sha256sums` (from the release's
`SHA256SUMS`). `.github/workflows/packages.yml` builds and runs this PKGBUILD in an Arch
Linux container.
