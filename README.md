# GrustyFM - File Manager in Rust with GTK4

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
    libadwaita-1-dev
```

## Running from a checkout

```bash
cargo run
```

Debug builds pick up the GSettings schema from the build directory, so no
installation is needed while developing.

## Installing

Release builds require the schema to be installed system-wide — it is
application data, like the icon, and the app will refuse to start without it.

```bash
sudo make install            # /usr/local by default
sudo make install PREFIX=/usr
```

This installs the binary and `data/com.github.grustyfm.gschema.xml`, then
recompiles the schema cache. Use `make uninstall` to remove both.

When building a package, set `DESTDIR`; `glib-compile-schemas` is then left to
the package's post-install script:

```bash
make install DESTDIR=/tmp/pkgroot PREFIX=/usr
```
