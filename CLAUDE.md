# CLAUDE.md — GrustyFM

## Project Overview

GrustyFM is a dual-pane Norton Commander-style file manager written in Rust with GTK4/Libadwaita.

## Tech Stack

- **Language**: Rust (edition 2021)
- **GUI**: GTK4 (v0.9) + Libadwaita (v0.7); widget trees in blueprint (`.blp`)
  markup loaded through `CompositeTemplate`
- **Async**: `std::thread` for I/O operations, `glib::idle_add_once()` for callbacks to the UI thread
- **Dependencies**: gio, glib, thiserror, chrono, dirs, md5, threadpool, tracing

## Project Structure

```
src/
  main.rs            — entry point, module declarations
  settings.rs        — GSettings schema lookup
  app/               — main window, menus, dialogs, file operations
    app_window.blp   — the window's widget tree (blueprint markup)
    mod.rs           — AppWindow GObject subclass, hotkeys, panel switching
    copy_ops.rs      — copy dialog + name-conflict resolution
    move_ops.rs      — move, sequential traversal of the file list
    delete_ops.rs    — delete to trash
    create_rename.rs, checksum.rs, dialogs.rs, helpers.rs, …
  file_panel/        — panel UI: navigation, volumes, file list, bookmarks
    file_panel.blp   — the panel's widget tree (blueprint markup)
    mod.rs           — FilePanel GObject subclass, public API, state
    directory.rs     — reads a directory into the list model
    volumes.rs       — VolumeItem model, row rendering, mount/eject
    handlers.rs, history.rs, bookmarks.rs, mount_state.rs
  file_entry.rs      — FileEntry: a GObject held directly in a gio::ListStore
  open_with.rs       — opening a file in the system app or an editor
  copy_manager.rs    — async file/directory copying with progress
  progress_dialog.rs — progress dialogs (single and multi-file)
  utils.rs           — helper functions (incl. format_file_size, path_exists)
data/                — GSettings schema
tests/gui/           — GUI tests via AT-SPI (Python)
assets/icons/        — application SVG icon
```

## Build & Run

System dependencies (Ubuntu 24.04):
```bash
sudo apt install -y build-essential libgtk-4-dev libcairo2-dev \
  libglib2.0-dev libgdk-pixbuf-2.0-dev libpango1.0-dev \
  libgraphene-1.0-dev libadwaita-1-dev blueprint-compiler
```

`blueprint-compiler` is a **build-time** dependency: the `blueprint` feature of
gtk4 makes `#[derive(CompositeTemplate)]` shell out to it while the macro expands.
Without it on `PATH` the build fails. Its diagnostics (line number, "did you mean")
are printed above the `proc macro panicked` line — read those, not the panic.

```bash
cargo build          # build
cargo run            # run (debug picks the schema up from the build dir)
cargo test           # unit tests
sudo make install    # required before running a release build
```

The GSettings schema is **installed application data**: a release build refuses to
start without it. `src/settings.rs` looks in the system schema directories first and
falls back to `OUT_DIR` only in debug builds, so no build path is ever baked into a
release binary.

## Testing

Two layers. Both are runnable without asking the user for anything.

```bash
cargo test                                  # unit tests, headless

# GUI tests — full set, ~50 s, keyboard scenarios enabled
env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \
  dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v'

# GUI tests — quick, ~10 s, on the live session; keyboard tests skip themselves
pytest tests/gui/ -v
```

GUI tests drive the real application through **AT-SPI** (`tests/gui/driver.py`).
Each test launches `target/debug/grustyfm` with an isolated temporary `HOME`, so both
panels open in a prepared directory and the starting state is deterministic. Build the
debug binary first. The `App` object is a context manager and kills the process even
when a test fails — never leave stray `grustyfm` processes behind.

```python
with App(files=["a.txt"], dirs=["sub"], links={"broken.link": "/nowhere"}) as app:
    app.click("F7 Папка")                 # or app.press("F7")
    dialog = app.wait_for_dialog("Создать новую папку")
    app.type_into(app.find("text", root=dialog), "новая")
    app.click("Создать", root=dialog)
    assert app.exists("новая")
```

Available: read panel contents (`panel_files`), find widgets by role/label, click
buttons, type into entries, send keys (`press`), wait for dialogs by title, assert
against the filesystem (`exists`, and `lexists` for symlinks). `links` targets need
not exist, which is how broken symlinks are set up.

Dialogs built as `AlertDialog` (delete confirmation) have no window title, so
`wait_for_dialog` cannot see them — search from `app.app_root()` instead, whose
children are all open windows.

**Why the invocation is that baroque** — every part was measured, do not simplify it:

- `GDK_BACKEND=x11` (set by the driver): with `WAYLAND_DISPLAY` merely unset, GTK still
  finds `wayland-0` in `XDG_RUNTIME_DIR` and connects to the real compositor, so the
  window bypasses Xvfb entirely and keyboard input never works.
- `dbus-run-session`: the AT-SPI registry injects keys via XTEST on *its own* display.
  The registry of the main session sits on `:0` and cannot reach Xvfb.
- `openbox`: without a window manager GTK never treats the window as active, so no
  widget holds focus and arrow keys go nowhere. Any WM fixes it. Do **not** also call
  `XSetInputFocus` when a WM is present — it focuses the WM's frame and thereby steals
  focus from the app, which breaks even the toolbar accelerators. The driver checks for
  a WM and only sets focus itself when there is none.
- A fresh D-Bus session starts gvfs and portals from scratch: startup takes ~30 s.
  That is why `STARTUP_TIMEOUT` is 90 s.

**Verified limitations — do not waste time rediscovering them:**

- **No headless.** Under `GDK_BACKEND=broadway` GTK4 creates no AT-SPI context (it does
  so only for X11/Wayland displays) and the app becomes invisible to the driver.
- **Keyboard is opt-in.** On the live session the WM gives focus to the user's window
  and XTEST events would land there, so tests must not grab it. `GRUSTYFM_GUI_KEYBOARD=1`
  enables them; without the variable the driver enables them only on a WM-less display.
- **Input goes through XTEST directly** (`Xlib.ext.xtest`), not through
  `Atspi.generate_keyboard_event`. That call takes a *keysym* for `SYM` but a *keycode*
  for `PRESS`/`RELEASE`, so modifier combinations built with it silently never arrive.
  `driver.press(key, mods=[...])` handles this; `Ctrl+H` (toggle hidden files) is
  covered by a test precisely because it proves modifiers are delivered.
- **Selecting a file needs `Shift+Down`, not `Ctrl+Space`.** `GtkMultiSelection` does
  not let selection follow the cursor, and `Ctrl+Space` does nothing in a `ColumnView`;
  `Shift+arrow` extends the selection and `Ctrl+A` selects everything. Use
  `driver.select_current_row()`. Note that `Tab` selects `..` via `select_first_item()`,
  which `get_selected_files()` filters out — so Tab alone never yields a selection.
- **`App.selection_active()` is not "is anything selected".** It reads the `F3 Просмотр`
  button, which `update_button_states` disables for directories. To check that the app
  really sees a selection, press `F5` and assert the copy dialog opens — but first move
  one panel elsewhere: both panels start in the same directory, and a transfer into the
  folder the files already live in is refused with a toast, so F5 opens nothing.
- **The file list exposes no `Selection` interface** (`ColumnView`, role `tree table`);
  `Table`/`TableCell` do not exist in GTK 4.14 at all and rows offer only a
  `listitem.scroll-to` action. This is a **GTK4 platform gap, not a bug in this app** —
  Nautilus behaves identically. It is why selection is driven by keys rather than by
  AT-SPI, and why `focused_row()` reads the `FOCUSED` state instead.
- **The bookmarks button is a `GtkMenuButton`**, so its AT-SPI role is
  `toggle button`, not `push button`. Only F2–F8 are plain buttons.
- **A `GtkSwitch` appears as role `check box`, named by its *tooltip*** — it has no
  label of its own. The MD5 toggle in the copy dialog is found as
  `find("check box", "Включить проверку целостности файлов с помощью MD5")`.
  Radio buttons in that dialog are `check box` too.
- **The volumes `DropDown` cannot be driven through AT-SPI.** It shows up as role
  `combo box` with no actions and no child buttons, and its popover contents never
  appear in the tree — not even after opening it with a real XTEST mouse click. So the
  volume list, mounting and eject are **not reachable by GUI tests at all** and have to
  be checked by hand with a physical drive.

## Architecture Notes

- **Widgets**: `AppWindow` and `FilePanel` are GObject subclasses of
  `Gtk.ApplicationWindow` and `Gtk.Box`; their trees live in
  [app_window.blp](src/app/app_window.blp) and
  [file_panel.blp](src/file_panel/file_panel.blp) and reach the code as
  `#[template_child]` fields on the `imp` struct. The window's template embeds the
  panels as `$GrustyFmFilePanel`, so `FilePanel::ensure_type()` must run in
  `class_init` before the template is parsed. Handlers capture the widget with
  `glib::clone!(#[weak] …)` — a strong capture would close a cycle through widgets
  the object itself owns. The one `Rc` left in `src/` is in
  [replace_dialog.rs](src/app/replace_dialog.rs), where a single `Fn` callback is
  shared between four button handlers. It lives on the short-lived conflict dialog,
  which nothing else owns, so it goes away with that window.
- **Signals in markup**: toolbar clicks are declared in `app_window.blp` as
  `clicked => $handle_copy() swapped` and resolved through
  `#[gtk::template_callbacks]` on the `AppWindow` wrapper, bound by
  `klass.bind_template_instance_callbacks()`. `swapped` is what makes `&self` the
  first argument; the macro takes only as many signal arguments as the method
  declares. A name that matches nothing is **fatal at startup** — GTK refuses to
  build the template (`No function named ...`), so every GUI test catches it. A name
  that matches the *wrong* handler is silent, which is why
  `test_toolbar_buttons_are_wired` clicks the buttons for real.
- **Construction order**: `constructed()` only wires signals; anything needing
  `Application` or GSettings happens in `AppWindow::new` afterwards. Focus is grabbed
  **after** the panels are pointed at a directory — `grab_focus` on an empty list
  model leaves no focused row, which the arrow-key GUI test catches.
- **UI state**: `RefCell`/`Cell` fields on the `imp` struct
- **Thread safety**: `Arc<AtomicU64>`, `Arc<AtomicBool>` for copy progress across threads
- **File operations**: run in the shared pool (`thread_pool::spawn`), results returned via `glib::idle_add_once()` — i.e. completion callbacks run on the main thread
- **Panel refresh**: happens in those completion callbacks, never on a timer. Callbacks must be `Send`, so non-`Send` state (`FilePanel`, `gtk::Window`) is passed through `glib::thread_guard::ThreadGuard` — which also **panics if dropped on another thread**, so every path that takes one must reach the main thread
- **Sequencing**: file operations are asynchronous, so the loop over a selection continues from the completion callback (`MoveContinuation` in `move_ops.rs`) — never right after launching one
- **Copy buffer**: 1 MB

## Conventions

**Language: English in the code, Russian in the interface.** The dividing line is who
reads the text, not where it sits:

- **English** — everything only a developer ever sees: comments, doc comments (`///`,
  `//!`), Python docstrings, `tracing` log messages, and the messages of `assert!`,
  `expect` and test exceptions.
- **Russian** — everything the user sees: widget labels, window titles, toasts,
  `#[error(...)]` text on `FmError`, and the `io_ctx` context strings, which reach the
  user through that error's `Display`.

Two consequences worth knowing before "finishing the translation":

- A comment may quote a Russian UI string — `// The "Заменить все" button appears only
  when …`. That is the label named verbatim, not a leftover.
- `eject_volume` in [volumes.rs](src/file_panel/volumes.rs) matches Russian substrings
  (`error_msg.contains("заняты")`) against a **localized** gio error message. Those are
  data being parsed, not text being displayed — translating them breaks the
  force-unmount dialog.

- Main branch is `master`
- CI: GitHub Actions (`.github/workflows/rust.yml`) — build and test on Ubuntu
- Hotkeys: F2=Rename, F3=View, F4=Edit, F5=Copy, F6=Move, F7=Create folder, F8=Delete
