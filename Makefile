# Build and install Everyfile for the current user (PREFIX=~/.local) or system-wide
# (sudo make install PREFIX=/usr/local).
PREFIX ?= $(HOME)/.local
CARGO ?= cargo

.PHONY: build install uninstall check deb rpm tar

build:
	$(CARGO) build --release --workspace

install: build
	packaging/stage.sh "$(DESTDIR)" "$(PREFIX)"

uninstall:
	rm -f $(DESTDIR)$(PREFIX)/bin/everyfile $(DESTDIR)$(PREFIX)/bin/ew \
	  $(DESTDIR)$(PREFIX)/libexec/everyfile/everyfile-watchd \
	  $(DESTDIR)$(PREFIX)/lib/systemd/system/everyfile-watchd.service \
	  $(DESTDIR)$(PREFIX)/share/applications/io.github.itegmark.Everyfile.desktop \
	  $(DESTDIR)$(PREFIX)/share/icons/hicolor/scalable/apps/io.github.itegmark.Everyfile.svg \
	  $(DESTDIR)$(PREFIX)/share/metainfo/io.github.itegmark.Everyfile.metainfo.xml
	rm -rf $(DESTDIR)$(PREFIX)/share/doc/everyfile
	-rmdir $(DESTDIR)$(PREFIX)/libexec/everyfile

check:
	$(CARGO) fmt --all --check
	$(CARGO) clippy --workspace --all-targets -- -D warnings
	$(CARGO) test --workspace

# Packages in target/dist (TRD CLI-8): .deb, .rpm (needs rpmbuild) and a portable tarball.
deb:
	packaging/deb.sh target/dist

rpm:
	packaging/rpm.sh target/dist

tar:
	packaging/tar.sh target/dist
