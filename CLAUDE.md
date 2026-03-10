# CLAUDE.md — GrustyFM

## Project Overview

GrustyFM is a dual-pane Norton Commander-style file manager written in Rust with GTK4/Libadwaita.

## Tech Stack

- **Language**: Rust (edition 2021)
- **GUI**: GTK4 (v0.9) + Libadwaita (v0.7)
- **Async**: `std::thread` for I/O operations, `glib::idle_add_once()` for callbacks to the UI thread
- **Dependencies**: gio, glib, tokio, chrono, dirs, md5

## Project Structure

```
src/
  main.rs            — entry point, module declarations
  app.rs             — main window, menus, dialogs, file operations
  file_panel.rs      — panel UI: navigation, volumes, file list, bookmarks
  file_entry.rs      — FileEntry struct: file metadata
  copy_manager.rs    — async file/directory copying with progress
  progress_dialog.rs — progress dialogs (single and multi-file)
  utils.rs           — helper functions
assets/icons/        — application SVG icon
```

## Build & Run

System dependencies (Ubuntu 24.04):
```bash
sudo apt install -y build-essential libgtk-4-dev libcairo2-dev \
  libglib2.0-dev libgdk-pixbuf-2.0-dev libpango1.0-dev \
  libgraphene-1.0-dev libadwaita-1-dev
```

```bash
cargo build          # build
cargo run            # run
cargo test           # tests (none yet)
```

## Architecture Notes

- **UI state**: `Rc<RefCell<T>>` for interior mutability in GTK widgets
- **Thread safety**: `Arc<AtomicU64>`, `Arc<AtomicBool>` for copy progress across threads
- **File operations**: run in separate OS threads (`std::thread::spawn`), results returned via `glib::idle_add_once()`
- **Copy buffer**: 1 MB

## Conventions

- Comments and UI strings are in Russian
- Main branch is `master`
- CI: GitHub Actions (`.github/workflows/rust.yml`) — build and test on Ubuntu
- Hotkeys: F2=Rename, F3=View, F4=Edit, F5=Copy, F6=Move, F7=Create folder, F8=Delete
