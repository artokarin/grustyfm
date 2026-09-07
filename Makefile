PREFIX ?= /usr/local
DESTDIR ?=

BIN_DIR    = $(DESTDIR)$(PREFIX)/bin
SCHEMA_DIR = $(DESTDIR)$(PREFIX)/share/glib-2.0/schemas
SCHEMA     = data/com.github.grustyfm.gschema.xml

.PHONY: build test install uninstall clean

build:
	cargo build --release

test:
	cargo test

# Схема GSettings обязательна: без неё приложение не запустится.
# glib-compile-schemas пересобирает общий для каталога кэш gschemas.compiled.
# При сборке пакета (DESTDIR задан) это делает postinst, а не make.
install: build
	install -Dm755 target/release/grustyfm $(BIN_DIR)/grustyfm
	install -Dm644 $(SCHEMA) $(SCHEMA_DIR)/com.github.grustyfm.gschema.xml
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi

uninstall:
	rm -f $(BIN_DIR)/grustyfm
	rm -f $(SCHEMA_DIR)/com.github.grustyfm.gschema.xml
	@if [ -z "$(DESTDIR)" ]; then glib-compile-schemas $(SCHEMA_DIR); fi

clean:
	cargo clean
