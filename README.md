# GrustyFM - File Manager in Rust with GTK4

A dual-pane, Norton Commander-style file manager.

## Build Dependencies (for ubuntu 24.04)

* Install fresh rust via rustup
`rustup update`

* Install required dependencies:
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

# GUI tests, on the live session — the keyboard scenarios skip themselves (~10 s)
pytest tests/gui/ -v

# GUI tests, the full set on a display of its own (~2 min)
env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \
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
the binary, `data/com.github.grustyfm.gschema.xml`, the compiled message
catalogues under `$PREFIX/share/locale`, the desktop file and the icon, then
recompiles the schema cache. The desktop file is what the dock's progress and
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
