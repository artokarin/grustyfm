# GrustyFM — a two-panel file manager for GNOME

A dual-pane, Norton Commander-style file manager written in Rust with GTK 4 and
libadwaita: Total Commander's keys and marks, in a window that looks at home on a
GNOME desktop.

![GrustyFM: /etc on the left, and root's home on the right, opened as the administrator](docs/screenshot.png)

## Features

* **Two panels** and the keys of Total Commander: F2–F9, Tab, Insert and Space to
  mark, Shift with the arrows, Num+ and Num− to mark by masks or a regular
  expression, a quick search by typing a name. Nautilus's way of selecting is a
  setting away.
* **Copying and moving in the background**, queued by disk so that two copies onto
  one stick do not fight: pause, cancel, a progress ring in the header bar and in the
  dock, a notification at the end. The copy dialog takes a path to edit, and can check
  the copies with MD5 or write past the page cache.
* **Undo** with Ctrl+Z: a copy, a move, a deletion into the wastebasket, a rename, a
  new folder, a link. The history window lists the folders visited and the operations
  done, and undoes older ones too.
* **The wastebasket, Recent files and the Desktop** next to the home folder: restore
  from the wastebasket, delete for good or empty it, browse a deleted folder.
* **Servers, phones and archives as folders**, through gvfs: SFTP, SMB, WebDAV, FTP,
  Google Drive and Nextcloud from GNOME Online Accounts, MTP phones; zip and tar
  archives open as read-only folders.
* **The administrator's view** of any folder, through gvfs's `admin://`, with a lock
  button on each panel.
* **Search** of the tree under a folder — names, text inside files, size, date — with
  the results in the panel, where every operation works on them.
* **A path entry that completes** as a browser's address bar does, from the folder and
  the history of visited folders; or the path as a row of buttons.
* **Properties** with the size of a folder, permissions, owner and group, changed at
  once or for everything inside; **checksums** (MD5, SHA-1, SHA-256, SHA-512) computed,
  compared and checked against a list; **symbolic and hard links** from the menu.
* **The desktop's file manager**, if made so in the preferences: folders opened from
  other programs, and a browser's "Show in folder", come to it. `grustyfm <path>` points
  the active panel there.
* Columns to choose and order, sorting per panel, drag and drop, a terminal in the
  panel's folder (F9), GNOME Sushi for previews. English and Russian.

## Keys

| Key | | Key | |
|---|---|---|---|
| F2 | Rename | Tab | Switch panel |
| F3 | View | Ctrl+L, Alt+D | Type a path |
| F4 | Edit | Alt+← / Alt+→ | Back / forward |
| F5 / Shift+F5 | Copy / at once | Ctrl+R | Refresh |
| F6 / Shift+F6 | Move / at once | Ctrl+H | Hidden files |
| F7 | New folder | Ctrl+F, Alt+F7 | Search |
| F8, Delete | Into the wastebasket | Insert, Space | Mark and go down |
| Shift+F8 | Delete permanently | Ctrl+A / Ctrl+Shift+A | Mark / unmark all |
| F9 | Terminal | Num+ / Num− / Num* | Mark by pattern / unmark / invert |
| Ctrl+Z | Undo | Ctrl+F3…F6 | Sort by name, type, date, size |
| Alt+Enter, Ctrl+I | Properties | Ctrl+Shift+C | Copy the path |
| Ctrl+Shift+H | History | Menu, Shift+F10 | Context menu |

F10 opens the menu, Ctrl+? shows all the keys.

## Requirements

GTK 4.14, libadwaita 1.5 and GLib 2.76 or newer — Ubuntu 24.04 or later. gvfs does the
servers, phones, archives and the administrator's view, and is part of every GNOME
desktop.

## Build Dependencies (Ubuntu 24.04 and 26.04)

* Rust, through rustup:
```bash
sudo apt install -y rustup
rustup default stable
```

* The libraries and tools:
```bash
sudo apt update
sudo apt install -y \
    build-essential \
    libgtk-4-dev \
    libcairo2-dev \
    libglib2.0-dev \
    libgdk-pixbuf-2.0-dev \
    libpango1.0-dev \
    libgraphene-1.0-dev \
    libadwaita-1-dev \
    blueprint-compiler \
    gettext
```

The last two are needed at build time, not just at runtime:

* `blueprint-compiler` — the widget trees are `.blp` markup, and
  `#[derive(CompositeTemplate)]` shells out to the compiler while the macro
  expands. Without it on `PATH` the build fails inside a proc macro.
* `gettext` — `build.rs` runs `msgfmt` over `po/*.po` to build the message
  catalogues.

## Running from a checkout

```bash
cargo run
```

Debug builds pick up both the GSettings schema and the message catalogues from
the build directory, so no installation is needed while developing.

## Testing

```bash
cargo test                                  # unit tests, headless

# GUI tests on Wayland — a headless GNOME Shell of their own (~25 min)
tests/gui/wayland-session.sh pytest tests/gui/ -v

# GUI tests on X11, under Xvfb (~25 min)
env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 XDG_RUNTIME_DIR="$(mktemp -d)" xvfb-run -a \
  dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v'
```

The GUI tests drive the real application over AT-SPI and look widgets up by
their visible label, so they run it in `ru_RU.UTF-8`. That locale has to exist
on the machine:

```bash
sudo locale-gen ru_RU.UTF-8 && sudo update-locale
```

## Installing

Release builds require the schema to be installed system-wide — it is
application data, like the icon, and the app will refuse to start without it.

```bash
make                         # build, as yourself
sudo make install            # /usr/local by default
sudo make install PREFIX=/usr
```

`make install` builds nothing: under `sudo`, cargo would be root's, which may
have no toolchain at all and would leave root's files in `target/`. It installs
the binary, `data/io.github.artokarin.GrustyFM.gschema.xml`, the compiled message
catalogues under `$PREFIX/share/locale`, the desktop file, the icon and the
AppStream metainfo, then recompiles the schema cache. The desktop file is what the dock's progress and
the notifications find the application by. `make uninstall` removes them all.

When building a package, set `DESTDIR`; `glib-compile-schemas` is then left to
the package's post-install script:

```bash
make install DESTDIR=/tmp/pkgroot PREFIX=/usr
```

## Translations

The strings in the source are English and act as the msgids; `po/ru.po` holds
the Russian. To refresh the template after adding or changing a user-visible
string:

```bash
cargo install xtr    # once — it extracts the strings from the Rust sources
make pot
```

That rewrites `po/grustyfm.pot` and merges it into every catalogue listed in
`po/LINGUAS`; then fill in the new `msgstr` entries. To start a new language,
add its code to `po/LINGUAS` and run `make pot` again — the file is created for
you.

## License

Copyright © 2025–2026 Oleg Lomakin

GrustyFM is free software: you can redistribute it and/or modify it under the
terms of the GNU General Public License as published by the Free Software
Foundation, either version 3 of the License, or (at your option) any later
version.

GrustyFM is distributed in the hope that it will be useful, but WITHOUT ANY
WARRANTY; without even the implied warranty of MERCHANTABILITY or FITNESS FOR A
PARTICULAR PURPOSE. See the GNU General Public License for more details.

You should have received a copy of the GNU General Public License along with
GrustyFM — it is in [LICENSE](LICENSE). If not, see
<https://www.gnu.org/licenses/>.
