# SPDX-License-Identifier: GPL-3.0-or-later

PREFIX ?= /usr/local
DESTDIR ?=

BIN_DIR    = $(DESTDIR)$(PREFIX)/bin
SCHEMA_DIR = $(DESTDIR)$(PREFIX)/share/glib-2.0/schemas
SCHEMA     = data/com.github.grustyfm.gschema.xml
LOCALE_DIR = $(DESTDIR)$(PREFIX)/share/locale
DOMAIN     = grustyfm
# The languages with a catalogue. English is absent on purpose: the msgids in the
# sources are English, so an untranslated lookup already returns the right text.
LINGUAS    = $(shell sed 's/#.*//' po/LINGUAS)

.PHONY: build test install uninstall clean pot

build:
	cargo build --release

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
install: build
	install -Dm755 target/release/grustyfm $(BIN_DIR)/grustyfm
	install -Dm644 $(SCHEMA) $(SCHEMA_DIR)/com.github.grustyfm.gschema.xml
	@for lang in $(LINGUAS); do \
		echo "  installing po/$$lang.po"; \
		install -d $(LOCALE_DIR)/$$lang/LC_MESSAGES; \
		msgfmt --check po/$$lang.po -o $(LOCALE_DIR)/$$lang/LC_MESSAGES/$(DOMAIN).mo || exit 1; \
	done
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi

uninstall:
	rm -f $(BIN_DIR)/grustyfm
	rm -f $(SCHEMA_DIR)/com.github.grustyfm.gschema.xml
	@for lang in $(LINGUAS); do \
		rm -f $(LOCALE_DIR)/$$lang/LC_MESSAGES/$(DOMAIN).mo; \
	done
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi

clean:
	cargo clean
