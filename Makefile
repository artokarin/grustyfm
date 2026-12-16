# SPDX-License-Identifier: GPL-3.0-or-later

PREFIX ?= /usr/local
DESTDIR ?=

BIN_DIR    = $(DESTDIR)$(PREFIX)/bin
SCHEMA_DIR = $(DESTDIR)$(PREFIX)/share/glib-2.0/schemas
APP_ID     = io.github.artokarin.GrustyFM
SCHEMA     = data/$(APP_ID).gschema.xml
# The id the application had before, com.github.grustyfm: what an earlier install left
# under it goes, or the menu would hold two of it.
OLD_ID     = com.github.grustyfm
LOCALE_DIR = $(DESTDIR)$(PREFIX)/share/locale
APPS_DIR   = $(DESTDIR)$(PREFIX)/share/applications
METAINFO_DIR = $(DESTDIR)$(PREFIX)/share/metainfo
ICONS_DIR  = $(DESTDIR)$(PREFIX)/share/icons/hicolor
DOMAIN     = grustyfm
# The languages with a catalogue. English is absent on purpose: the msgids in the
# sources are English, so an untranslated lookup already returns the right text.
LINGUAS    = $(shell sed 's/#.*//' po/LINGUAS)

.PHONY: build test install uninstall clean pot

# Everything `install` copies is made here, as yourself: under sudo, cargo would be
# root's — a rustup with no toolchain chosen, or one that leaves root's files in target/.
# The desktop file has its Name and Comment merged in from po/ as it is made.
build:
	cargo build --release
	msgfmt --desktop --template=data/$(APP_ID).desktop.in -d po -o target/$(APP_ID).desktop
	msgfmt --xml --template=data/$(APP_ID).metainfo.xml.in -d po -o target/$(APP_ID).metainfo.xml
	@# What software centres read; checked where the checker is installed (appstream).
	@if command -v appstreamcli >/dev/null; then \
		appstreamcli validate --no-net target/$(APP_ID).metainfo.xml; \
	fi

test:
	cargo test

# Refreshes po/grustyfm.pot from the sources and merges it into every catalogue.
# Needs xtr in addition to gettext: cargo install xtr
pot:
	./po/update.sh

# The GSettings schema is required: without it the application will not start.
# glib-compile-schemas rebuilds the directory-wide gschemas.compiled cache.
# When building a package (DESTDIR is set) that is postinst's job, not make's.
#
# The message catalogues go to $(PREFIX)/share/locale, which is where src/i18n.rs
# looks for them — through the XDG data directories, so any prefix works without a
# path being compiled into the binary.
#
# It builds nothing: `make` first, then `sudo make install`.
install:
	@for built in target/release/grustyfm target/$(APP_ID).desktop target/$(APP_ID).metainfo.xml; do \
		if [ ! -f "$$built" ]; then \
			echo "$$built is not built: run \`make\` first, as yourself, then \`sudo make install\`." >&2; \
			exit 1; \
		fi; \
	done
	@# Built, but before the sources last changed: an older build would be installed.
	@if [ -n "$$(find src Cargo.toml Cargo.lock build.rs -newer target/release/grustyfm -print -quit)" ] || \
	   [ -n "$$(find data po -newer target/$(APP_ID).desktop -print -quit)" ]; then \
		echo "The build is older than the sources: run \`make\` first, as yourself, then \`sudo make install\`." >&2; \
		exit 1; \
	fi
	install -Dm755 target/release/grustyfm $(BIN_DIR)/grustyfm
	install -Dm644 $(SCHEMA) $(SCHEMA_DIR)/$(APP_ID).gschema.xml
	rm -f $(SCHEMA_DIR)/$(OLD_ID).gschema.xml
	@for lang in $(LINGUAS); do \
		echo "  installing po/$$lang.po"; \
		install -d $(LOCALE_DIR)/$$lang/LC_MESSAGES; \
		msgfmt --check po/$$lang.po -o $(LOCALE_DIR)/$$lang/LC_MESSAGES/$(DOMAIN).mo || exit 1; \
	done
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi
	@# The desktop file and the icon: what the dock and the notifications know the
	@# application by — GNOME Shell matches a window to the desktop file named after the
	@# application's id.
	install -Dm644 target/$(APP_ID).desktop $(APPS_DIR)/$(APP_ID).desktop
	install -Dm644 target/$(APP_ID).metainfo.xml $(METAINFO_DIR)/$(APP_ID).metainfo.xml
	install -Dm644 assets/icons/$(APP_ID).svg $(ICONS_DIR)/scalable/apps/$(APP_ID).svg
	install -Dm644 assets/icons/$(APP_ID)-symbolic.svg $(ICONS_DIR)/symbolic/apps/$(APP_ID)-symbolic.svg
	rm -f $(APPS_DIR)/$(OLD_ID).desktop
	rm -f $(ICONS_DIR)/scalable/apps/$(OLD_ID).svg $(ICONS_DIR)/symbolic/apps/$(OLD_ID)-symbolic.svg
	@if [ -z "$(DESTDIR)" ]; then \
		update-desktop-database -q $(APPS_DIR) || true; \
		gtk-update-icon-cache -q -t -f $(ICONS_DIR) || true; \
	fi

uninstall:
	rm -f $(BIN_DIR)/grustyfm
	rm -f $(SCHEMA_DIR)/$(APP_ID).gschema.xml $(SCHEMA_DIR)/$(OLD_ID).gschema.xml
	rm -f $(APPS_DIR)/$(APP_ID).desktop $(APPS_DIR)/$(OLD_ID).desktop
	rm -f $(METAINFO_DIR)/$(APP_ID).metainfo.xml
	rm -f $(ICONS_DIR)/scalable/apps/$(APP_ID).svg $(ICONS_DIR)/scalable/apps/$(OLD_ID).svg
	rm -f $(ICONS_DIR)/symbolic/apps/$(APP_ID)-symbolic.svg
	rm -f $(ICONS_DIR)/symbolic/apps/$(OLD_ID)-symbolic.svg
	@for lang in $(LINGUAS); do \
		rm -f $(LOCALE_DIR)/$$lang/LC_MESSAGES/$(DOMAIN).mo; \
	done
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi

clean:
	cargo clean
