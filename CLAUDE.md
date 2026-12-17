# CLAUDE.md — GrustyFM

## Project Overview

GrustyFM is a dual-pane Norton Commander-style file manager written in Rust with GTK4/Libadwaita.

## Tech Stack

- **Language**: Rust (edition 2024)
- **GUI**: GTK4 (v0.11) + Libadwaita (v0.9), glib and gio 0.22 with gio-unix beside them
  (`DesktopAppInfo`, `FileDescriptorBased`); widget trees in blueprint (`.blp`)
  markup loaded through `CompositeTemplate`. The gtk4 crate is built with the `v4_14`
  feature, so **GTK 4.14 is the minimum**, checked at build time — see
  [shortcuts.rs](src/app/shortcuts.rs) for what needs it.
- **Async**: `std::thread` for I/O operations, `glib::idle_add_once()` for callbacks to the UI thread
- **Dependencies**: gio, glib, thiserror,
  tracing + tracing-subscriber, gettext-rs + tr (translation)

## Project Structure

```
src/
  main.rs            — entry point, module declarations
  settings.rs        — GSettings schema lookup
  app/               — main window, menus, dialogs, file operations
    app_window.blp   — the window's widget tree (blueprint markup)
    mod.rs           — AppWindow GObject subclass, hotkeys, panel switching
    copy_ops.rs      — copying: name-conflict resolution, the copy itself
    merge_question.rs — the question before a merge: the files already there, what to do
    move_ops.rs      — move, sequential traversal of the file list
    transfer_dialog.rs — the F5 and F6 dialogs: a path to edit, judged as it is typed; options folded;
                       the links' dialog too
    link_ops.rs      — making links from the menu of files: the dialog's answer, made on the pool
    opening.rs       — what other programs hand over (`grustyfm <path>`): to the panels there are
    window_state.rs  — the window's size and the divider between the panels, kept between runs
    mark_group.rs    — Num+, Num−, Num*: a group marked by its names, the dialog that counts it
    operations_view.rs — the header bar's button of the operations, their list, the close question
    delete_ops.rs    — deleting: into the wastebasket or past it, and the question before
    shortcuts.rs     — the keyboard-shortcuts window (GTK's, built when asked for)
    history_window.rs — the history window: visits and file operations, one timeline
    undo.rs          — undoing a file operation: Ctrl+Z, a toast's button, the history
    wastebasket.rs   — putting back from the wastebasket and emptying it: the menu, the bar
    column_chooser.rs — the preferences page of the file list: columns, dates, sorting
    context_menu.rs  — the file list's context menu: what it offers, the actions behind it
    dnd.rs           — carrying out a drop: the F5 and F6 paths, with or without the dialog
    search_dialog.rs — the search dialog: where to look and what for, handed to the panel
    administrator.rs — the main menu's "act as the administrator", the menu items, the offer
    properties.rs    — the properties window: what is known of the marked rows, a folder counted
    permissions.rs   — changing permissions, owner and group there; a folder's contents too
    checksum_window.rs — the checksum window: the files' digests, compared, saved; a list checked
    checksum.rs      — the MD5 pass after a copy, and its results
    create_rename.rs, dialogs.rs, helpers.rs, …
  file_panel/        — panel UI: navigation, volumes, file list, bookmarks
    file_panel.blp   — the panel's widget tree (blueprint markup)
    mod.rs           — FilePanel GObject subclass, public API, state
    directory.rs     — reads a directory into the list model (off the main thread)
    volumes.rs       — VolumeItem model, row rendering, mount/eject
    address.rs       — the path entry: reading what was typed, going there
    administrator.rs — the lock button: the folder as the administrator, and back
    breadcrumbs.rs   — the path as a row of buttons (optional, `path-breadcrumbs`)
    completion.rs    — completing what is typed into the path entry
    columns.rs       — the file list's columns after the name: what each shows, their order
    sorting.rs       — the order of a panel's list: by which column, how entries compare
    context_menu.rs  — which rows a right click is about, the cursor, showing the menu
    quick_search.rs  — finding a name by typing it in the list (Total Commander's quick search)
    marks.rs         — the cursor and the marks, as in Total Commander: what the operations take
    mark_color.rs    — the colour a mark is drawn in, readable on a light style and a dark one
    watch.rs         — following what other programs change in the panel's folder: merged, not replaced
    lists.rs         — the lists that are no plain folder's: their columns and their own order
    wastebasket.rs   — the bar under the path in the wastebasket: how much, restore, empty
    dnd.rs           — dragging files out of the list and dropping them onto it: where, and which action
    search.rs        — searching the tree under a folder, and the results shown in the list;
                       the recent files, shown the same way
    connect.rs       — the network menu and the connect-to-a-server dialog
    handlers.rs, history.rs, bookmarks.rs, mount_state.rs
  file_entry.rs      — FileEntry: a GObject held directly in a gio::ListStore
  file_manager.rs    — being the desktop's file manager: the default for folders, FileManager1
  errors.rs          — FmError, FmResult, the io_ctx context trait
  open_with.rs       — opening a file in the system app or an editor
  terminal.rs        — opening a terminal in a folder: which one, and started there
  folder_size.rs     — how much there is under a folder: the walk the properties window shows
  checksum.rs        — digests through GChecksum, one pasted read, the lists sha256sum writes
  decoding.rs        — what the start of a file reads as for the viewer: text in which encoding, or none
  search.rs          — what a search of the tree asks for, and whether a file answers it
  search_history.rs  — the searches asked for lately: what the search dialog offers again
  name_pattern.rs    — what a group is marked by: masks, or a regular expression (a pure function)
  modes.rs           — permissions, owners, groups: what a change needs, the walk over contents
  admin.rs           — acting as root through gvfs's admin://: a file's twin, a panel's place
  previewer.rs       — F3's external previewer (GNOME Sushi) over D-Bus
  archive.rs         — opening an archive as a folder, through gvfs `archive://`
  remote.rs          — network locations (sftp, smb, dav, …) through gvfs
  location.rs        — what a line typed into the path entry means (a pure function)
  destination.rs     — what a path typed into the F5 or F6 dialog means: a folder, or a new name
  places.rs          — the history of visited folders: frecency, search, its file
  journal.rs         — the journal of file operations: what each did, for undoing
  links.rs           — links from the menu: where one may be made, what a symbolic one holds
  state_file.rs      — the files in $XDG_STATE_HOME/grustyfm, written a moment late, 0600
  trash.rs           — the wastebasket (freedesktop spec): every trash, a path's place in it,
                       putting back, deleting for good — for its panel and for undoing
  mounts.rs          — what /proc/self/mounts says: the mount points, near and far
  gfile.rs           — every file operation on a path, through GIO (local and gvfs alike)
  copy_plan.rs       — one walk of the source tree: what a copy will do
  merge.rs           — what a merge finds already in the folder it pours into, and does with it
  copy_manager.rs    — carrying a copy plan out, with progress
  deletion.rs        — deleting past the wastebasket: one walk, then each entry, counted
  operations.rs      — the operations in the background: the queue by disks, sleep held off, the dock
  progress_dialog.rs — an operation's counters, and its detailed window (a view, not modal)
  thread_pool.rs     — the shared pool short tasks run in, and threads of their own for the rest
  ui.rs              — dialog helpers both `app/` and `file_panel/` can reach
  utils.rs           — helper functions (incl. format_file_size, path_exists)
  i18n.rs            — finding and binding the message catalogue, tr!'s translator
data/                — GSettings schema, the desktop file and the AppStream metainfo (their text
                       through po/)
po/                  — translations: grustyfm.pot, ru.po, LINGUAS, update.sh
tests/gui/           — GUI tests via AT-SPI (Python)
assets/icons/        — application SVG icon
```

## Build & Run

System dependencies (Ubuntu 24.04 and 26.04 alike — and the upgrade from one to the other
removes every `-dev` package, so run this again after it; the build then fails at linking,
`unable to find library -lgtk-4`, since the `*-sys` build scripts are not run again):
```bash
sudo apt install -y build-essential libgtk-4-dev libcairo2-dev \
  libglib2.0-dev libgdk-pixbuf-2.0-dev libpango1.0-dev \
  libgraphene-1.0-dev libadwaita-1-dev blueprint-compiler gettext
```

`gettext` is a build-time dependency too: `build.rs` runs `msgfmt` over `po/*.po`.
`xtr` (`cargo install xtr`) is needed only to refresh the template — `make pot`.
`appstreamcli` (the `appstream` package), where it is installed, checks the metainfo
`make` writes; CI installs it, and `desktop-file-validate`, and runs both.

`blueprint-compiler` is a **build-time** dependency: the `blueprint` feature of
gtk4 makes `#[derive(CompositeTemplate)]` shell out to it while the macro expands.
Without it on `PATH` the build fails. Its diagnostics (line number, "did you mean")
are printed above the `proc macro panicked` line — read those, not the panic.

```bash
cargo build          # build
cargo run            # run (debug picks the schema and catalogues up from the build dir)
cargo test           # unit tests
cargo fmt            # format (rustfmt.toml); CI runs `cargo fmt --check`
cargo clippy --all-targets -- -D warnings   # lints, as CI runs them: none may be left
make pot             # refresh po/grustyfm.pot, merge it into po/*.po (needs xtr)
make && sudo make install  # required before running a release build; also puts the
                     # desktop file and the icon in place, which the dock's progress and
                     # the notifications need — the debug binary's too. `install` builds
                     # nothing: under sudo, cargo is root's, with no toolchain chosen;
                     # and it refuses a build older than the sources
```

**The application's id is `io.github.artokarin.GrustyFM`**, after the repository, as
Flathub has it; it was `com.github.grustyfm`. The desktop file, the icons, the schema and
the D-Bus paths go by it. The schema keeps the old **path** in dconf, `/com/github/grustyfm/`,
so that the settings made before stay; and `make install` removes what an install under the
old id left — or the menu held two of it.

The GSettings schema is **installed application data**: a release build refuses to
start without it. `src/settings.rs` looks in the system schema directories for it — and
a debug build in `OUT_DIR` **first**, so no build path is ever baked into a release
binary, and a debug build never reads an older schema installed system-wide: with one
there, every key added since aborted it at its first read (`GLib-GIO-ERROR … does not
contain a key named`), the GUI tests included, which seed the build's schema but leave the
application to find its own. The message catalogues are found the same way by
`src/i18n.rs`, the build's first too, but a missing one is **not** fatal — every lookup
then returns its msgid and the interface comes up in English.

**`make install` refuses a stale build**: one with a source newer than
`target/release/grustyfm`, or `data/` or `po/` newer than the desktop file `make` merged.
It used to check only that both were there, and a release binary from months before —
left in `target/` with a desktop file a `DESTDIR` check had made — went to `/usr/local`
in silence.

## Testing

Two layers. The unit tests need nothing. The GUI tests need the `ru_RU.UTF-8` locale
to exist on the machine — see "the locale is pinned" below — and generating it takes
`sudo`, which is the one thing here that may have to be asked for.

```bash
cargo test                                  # unit tests, headless
env -u DBUS_SESSION_BUS_ADDRESS cargo test  # ...as CI runs them: no session bus

# GUI tests on Wayland — a headless GNOME Shell of their own, full set, ~25 min → 296 passed.
# What a GNOME 50 session is; see "the Wayland run" below.
tests/gui/wayland-session.sh pytest tests/gui/ -v

# GUI tests on X11 — the legacy run, full set, ~26 min → 291 passed, 5 skipped (clicks on
# toolbar buttons, whose place on the screen only the Wayland run knows:
# `widget_points_supported`).
# The runtime directory of its own is what the archive tests need; on 24.04 the single
# test it costs is the external previewer's, on 26.04 none. See "two runs, not one" below.
tests/gui/x11-session.sh pytest tests/gui/ -v

# ...and on 24.04 the previewer test, which needs the real runtime directory, ~40 s → 2 passed
env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \
  dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v -k previewer'

# GUI tests — quick, ~12 s, on the live session
pytest tests/gui/ -v
```

**A real device is checked with `gvfs_probe`**, an `#[ignore]`d test in
[copy_manager.rs](src/copy_manager.rs) that runs the engine — plan, copy, replace, rename,
move, recursive delete — against a folder on whatever is mounted, with timings. Nothing in
CI can do this, and a phone behaves like no local filesystem:

```bash
GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/mtp:host=…/Internal shared storage/Download" \
  cargo test gvfs_probe -- --ignored --nocapture
```

It writes a `grustyfm-probe` folder there and removes it at the end. It also copies a folder
tree there and back, replaces that folder, and addresses what it finds by the name the
listing gives — on Google Drive the id, as the panel does. Run against Drive with
`GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/google-drive:host=gmail.com,user=…/<My Drive's id>"`;
it takes about a minute there, every call being a round trip to Google. Note that gvfs mounts
a phone in PTP mode as `mtp:` anyway; to reach the gphoto2 backend, unmount that first and
mount `gphoto2://[usb:<bus>,<device>]/` in the same breath — the phone drops back to
charging mode if left alone in between.

**A GNOME Online Accounts drive can be checked without the account** — for Nextcloud, at
least. Put an `owncloud` account in a throwaway `accounts.conf`, serve a folder with
`rclone serve webdav <dir> --addr 127.0.0.1:18081 --baseurl /remote.php/webdav`, and mount
the `dav://…/remote.php/webdav` URI GOA reports: the GOA volume then gets its shadow mount
exactly as a real one does, and `gvfs_probe` runs against it. `HOME`, the `XDG_*` dirs and
`XDG_RUNTIME_DIR` have to be set **before** `dbus-run-session` — goa-daemon is D-Bus
activated and takes the bus daemon's environment, so set inside the session it reads the
real accounts — and `GSETTINGS_BACKEND=memory`. In that session the daemons' stderr is the
terminal: the `GFileInfo created without standard::size` CRITICALs seen there come from
`gvfsd-dav` itself, not from us. Google and Microsoft 365 need a real account.

GUI tests drive the real application through **AT-SPI** (`tests/gui/driver.py`).
Each test launches `target/debug/grustyfm` with an isolated temporary `HOME`, so both
panels open in a prepared directory and the starting state is deterministic. Build the
debug binary first. The `App` object is a context manager and kills the process even
when a test fails — never leave stray `grustyfm` processes behind.

**A run leaves nothing in /tmp.** `App.close()` removes the home and the state directory,
opening on the way down any folder a test locked (`modes={"locked": 0o000}`, which
`rmtree` alone could not list: one home was left after every full run); SIGTERM and SIGHUP
end a run as Ctrl+C does, so a stopped run closes its `App` too — only SIGKILL leaves one.
The wrappers remove the runtime directory they made
([runtime-dir.sh](tests/gui/runtime-dir.sh)), **once the session has ended and nothing is
mounted in it**. Ended: a run stopped as a whole stops `dbus-run-session` and `xvfb-run`
at once, while pytest is still closing its `App` and the shell is on its way out, and a
directory deleted then came back half-written. The session is what carries the directory
in `XDG_RUNTIME_DIR` — the wrappers give it to the session's command alone, and D-Bus starts
its services with it — so those processes are waited for, and stopped after twenty
seconds. Unmounted: gvfsd-fuse and the document portal mount there, and the network tests'
`localtest://` shares `/tmp`, the folder it is in — a recursive delete through that mount
would delete what it serves. A mount left is unmounted, one that will not go keeps the
directory, and the delete keeps to one filesystem besides. A stopped run's shell logs go
too; a failed one's stay, as before.
**The wrappers' shells trap TERM, INT and HUP into an ordinary `exit`**: a bash that dies of
the signal runs its EXIT trap from the signal's handler, and the Wayland session's inner
shell, whose trap `wait`s for the shell it started, spun there at full CPU for ever
(bash 5.3).

```python
with App(files=["a.txt"], dirs=["sub"], links={"broken.link": "/nowhere"}) as app:
    app.click("F7 Папка")                 # or app.press("F7")
    dialog = app.wait_for_dialog("Создать новую папку")
    app.type_into(app.find("text", root=dialog), "новая")
    app.click("Создать", root=dialog)
    assert app.exists("новая")
```

**A test waits for what it expects, never for a time** — `_wait_until`, `App.enter` (Enter
on a row, back once the panel has read where it leads), `wait_for_new_listing`,
`wait_for_dialog`. A pause is left only before an assertion that nothing happened; anything
else was too short on a slow run and time thrown away on every other.

Available: read panel contents (`panel_files`, or `panel_rows`/`row_cells` for every
column, and `panel_columns` for the headers), find widgets by role/label, click
buttons, type into entries, send keys (`press`), wait for dialogs by title, assert
against the filesystem (`exists`, and `lexists` for symlinks). `links` targets need
not exist, which is how broken symlinks are set up; `files` may be `{name: contents}`,
and `mtimes` and `modes` set what the date and permissions columns show. The context
menu is opened from the keyboard (`open_context_menu`, the Menu key or Shift+F10), read
(`menu_items`: text, sensitive, checked) and clicked by its items' text
(`click_menu_item`). `apps={id: {"name", "types", "default"}}` installs applications into
the temporary HOME — scripts that write the paths they are handed to `opened(id)`
(`wait_for_opened`) — and the driver pins `XDG_DATA_HOME` and `XDG_CONFIG_HOME` there, so
GIO finds them and a developer's own applications and defaults stay out.

Every question is libadwaita's `AlertDialog` — errors, confirmations, F2, F7, Num+ — and
over the main window it is a window named by its heading, which `wait_for_dialog` finds.
Over an `AdwWindow` (the history window, the properties) it is drawn *inside* that window
and has no window of its own: search from `app.app_root()`, whose children are all open
windows. What a question holds below its text is deeper than `SEARCH_DEPTH` in part — Num+'s
switches are — so `depth=DIALOG_DEPTH`; and a grey answer cannot be clicked over AT-SPI
(the driver raises), so a test asks `_sensitive` instead.

**Two displays, one set of tests: the Wayland run and the X11 run.** Everything the tests
do through AT-SPI is the same on both; what is not — where keys and clicks go, where a
window is, how one is closed as its X button closes it — is
[display.py](tests/gui/display.py), chosen by `GRUSTYFM_GUI_DISPLAY`. The Wayland run is
what a GNOME 50 session is, where there is no X11 session at all; the X11 run is kept to
check the application still works where there is X. **The Wayland run is a headless GNOME
Shell of its own**, started by [wayland-session.sh](tests/gui/wayland-session.sh), which
says what each of its parts is for. Measured, not assumed:

- **Input is Mutter's RemoteDesktop API**: `NotifyKeyboardKeysym` for keys, modifiers
  held or not, and for the pointer `NotifyPointerMotionAbsolute`, which takes positions
  relative to a screen cast — so the session records the monitor (no frame is read), and
  that needs PipeWire and WirePlumber running in the session. One RemoteDesktop session
  serves the whole run.
- **A session's devices come into being with their first event.** Until a key was sent
  the seat had no keyboard, and GTK never took its window for active: the shell had given
  it the focus, yet nothing reported `FOCUSED`, and the first key only activated it. The
  first click went nowhere too until the pointer had moved. So the session taps Shift and
  moves the pointer once when it starts — to the bottom-right corner: the top-left one is
  the hot corner, which opens the overview.
- **Where a window is comes from the shell, through `Eval`**, which answers only in
  unsafe mode. That is not a command-line flag: an extension in the shell's own temporary
  HOME sets `global.context.unsafe_mode` — and puts it back whenever it is taken away,
  since one full run found it off from its eighth test on (the cause unknown; the shell's
  own notice of unsafe mode carries an "Undo"), and every `Eval` answered nothing. A run
  that fails keeps the shell's log; the wrapper says where. `Introspect.GetWindows` gives no position at
  all, and is open only to two portals' names. **A widget's place comes from AT-SPI**:
  GTK 4.22 gives it relative to the window (`WINDOW`; `SCREEN` is still 0), counted from
  the window's frame — not its buffer, which is wider by the shadow, 25 pixels round a
  window that is not maximized: a drag measured from the buffer missed its row. So
  `row_geometry` needs no screen pictures there.
- **A window is closed by the shell**, `meta_window.delete()` — `xdg_toplevel.close` to the
  client, which is what the X button does — so `close_window_gracefully` exercises the
  same path as `WM_DELETE_WINDOW` does on X11.
- **Another application's window left on the shell keeps the focus.** Sushi's, from the
  previewer test, outlived the application; it took the focus back whenever a test's
  window closed, and once it held it, the shell gave no later window the keyboard — every
  test after it that typed failed. A test that opens such a window closes it. And the first
  key sent to an application waits until the shell has given one of its windows the
  keyboard (`WaylandDisplay._ensure_focus`): it turns up on AT-SPI before its window is
  mapped, and should the focus not come, the timeout names the window that has it.
- **The shell keeps keys of its own.** Alt+F7 is GNOME's to move a window from the
  keyboard: it never reached the application, and the move it began took the keys after
  it as well. The wrapper frees it (`begin-move`); nothing else the tests press is bound.
- **The shell locks with the developer's desktop.** It takes the logind session of whoever
  started it — the real desktop session — and listens to its `Lock` and `Unlock`, and to
  the system going to sleep. A press of the power key locked it 50 ms after logind saw the
  key, and every test in the five minutes until the desktop was unlocked failed with "the
  shell never gave our window the keyboard; it is with None". Locked, it also sets
  `LockedHint` on that session — one that quit locked left the desktop marked locked
  while it was not (`busctl call org.freedesktop.login1 /org/freedesktop/login1/session/_3<n>
  org.freedesktop.login1.Session SetLockedHint b false` puts it right). The wrapper sets
  `org.gnome.desktop.lockdown disable-lock-screen`, which the shield's `lock()` obeys
  whatever asked for it — checked by calling `lock()` through `Eval` with it and without.
- **The shell starts in its overview, and the overview has the keyboard.** The test
  extension closes it once the shell has started (`startup-complete`). Locally something
  closed it in time; on a CI machine nothing did, and no window ever got the keyboard —
  "it is with None" — `Main.overview.visible` true and `Main.modalCount` 1, read through
  `Eval`. There the shell also wants logind to know its user, which a job in no login
  session it is not, until `loginctl enable-linger`; and gnome-shell is installed without
  what it recommends, gdm3 among it. Found by running the CI jobs in containers first.
- **The first full run found a real bug.** Picking an operation in the history window left
  the keyboard on the volumes dropdown instead of the found row: the listing landed while
  the main window was not active yet — on Wayland the focus comes back a moment after the
  history window closes — and the scroll that should have moved the keyboard moves it only
  in an active window (`focus_row_of` in [mod.rs](src/file_panel/mod.rs)). On X11 the
  window was active first.

**GSettings are seeded, and the backend is `keyfile` — never dconf.** `App(settings={…})`
merges over `DEFAULT_SETTINGS` and runs `gsettings set` before launching, in the same
environment the application then gets, so GIO creates the keyfile itself and no path has
to be guessed at. The default backend would defeat the isolated `HOME` entirely:
dconf-service is already running for the real user and serves *that* user's database
whatever `HOME` its client was handed, so both the seeding and anything the application
saved would land in the developer's own configuration. `GSETTINGS_SCHEMA_DIR` points
`gsettings` at `OUT_DIR`, found by comparing each `target/debug/build/grustyfm-*/out/`
copy of the schema against `data/` — stale directories from earlier builds sit alongside
the current one, so mtime alone is not enough.

`DEFAULT_SETTINGS` turns the external previewer **off**, because the tests assert on the
built-in viewer's window. Its real default is on, and under `dbus-run-session` the fresh
bus can see the system-wide `org.gnome.NautilusPreviewer.service`, so on a machine with
gnome-sushi installed F3 would really start Sushi and that window would never appear.
It also pins the **breadcrumbs off** — not their default, which is on, but with them on
the path entry is a hidden page of a stack, and `panel_path()` reads the entry. A value of
`None` in `settings` leaves a key to the schema's default, pinned or not: that is how
`test_the_path_shows_as_buttons_by_default` sees what a user does. A page out of sight is not
in the tree at all, so `path_entry(side)` looks under the panel itself (`_panel_root`: up
from its file list to the node that holds its search button) rather than counting entries
across the window — counted, the other panel's took the place of one behind the results'
line. A test that wants them
passes `settings={"path-breadcrumbs": "true"}`; their buttons are deeper than
`SEARCH_DEPTH` (a stack, a scrolled window and its viewport), so `click(…,
depth=POPOVER_DEPTH)`. The setting can also be flipped live, as the preferences window
does: its rows are `list item`s named by their title, deeper than 20 levels — or, more
simply, `App.set_setting(key, value)`, which runs `gsettings set` in the application's
environment; the keyfile backend watches its file, so the application hears of it as of a
switch flipped in its own window.

`DEFAULT_SETTINGS` also pins **copies and moves to the background**
(`copy-in-background`, `move-in-background`), which is not their default: by default each
shows its progress window, modal. Most tests of copying and moving wait on the header
bar's button and expect no window; those of the window in front ask for it with `false`
(`IN_FRONT` in the tests).

**The history of visited folders goes to `$XDG_STATE_HOME`, which the driver points at a
directory of its own** — outside the temporary `HOME`, or the `grustyfm` folder it creates
would turn up in the panels, and set at all, or a developer's own `XDG_STATE_HOME` would
collect the visits the tests make. `App(history=[…])` writes the file before the start (a
path beginning `~/` is in the temporary `HOME`), and `App.history_file()` says where it is.
The file is written two seconds after a visit, or at exit — which only
`close_window_gracefully()` reaches: SIGTERM runs no `shutdown`. The journal of file
operations lives next to it (`App.operations_file()`), and `App(journal=…)` starts one
from its text — GVariant's, with `{home}` and `{now}` filled in; that is how an operation
from "a session before" is made, which Ctrl+Z must not reach and the history window's
button must.

**What went into the wastebasket under the tests is in the temporary `HOME`'s trash**, and
`trash:///` cannot see it: `gvfsd-trash` is D-Bus activated with the bus daemon's
environment and watches the *developer's* trash. That is one reason undoing a deletion
reads the trash directories itself ([trash.rs](src/trash.rs)) — `g_file_trash`, which F8
uses, runs in the application and puts things by the application's own `HOME`. And the
reason the wastebasket's panel reads them itself: a test emptying `trash:///` would have
emptied the developer's. **The driver pins the wastebasket to the home trash**
(`GRUSTYFM_TEST_TRASH_HOME_ONLY`, which nothing else sets, and which a release build does
not read — none of the `GRUSTYFM_TEST_*` are, `utils::test_hook`): a disk's own trash —
`/media/u/STICK/.Trash-1000`, or one at the top of `/tmp` — is the developer's too, and
[trash.rs](src/trash.rs) would otherwise list it and empty it. `App.trash_files()` and
`trash_infos()` say where the home trash is. The **recent files** are GTK's list in the
home's data folder (`recently-used.xbel`, read by `GtkRecentManager` in the application),
which `App(recent=[…])` writes before the start, the last opened first. Neither the
wastebasket nor the recent files can be picked from the volumes dropdown over AT-SPI, so
the tests type `trash:///` and `recent:///` into the path entry, as a user may too.

**The archive tests need `XDG_RUNTIME_DIR` set from outside, and the driver cannot do
it.** gvfsd-fuse mounts at `$XDG_RUNTIME_DIR/gvfs`, and only one daemon can own that
directory: under `dbus-run-session` the fresh session's copy cannot take the real one,
which the login session already holds, and is refused with `Permission denied`. The
archive then mounts but `g_file_get_path()` returns `NULL`, so there is no path to open it
by. Handing the *application* its own runtime directory does **not** help — gvfsd is
started by D-Bus activation and inherits the environment of the **bus daemon**, not of the
client that asked for it. Hence the wrappers' runtime directory of their own, set before
`dbus-run-session`. Without it `NEEDS_ARCHIVES` skips those tests, and its condition is
exactly that mismatch — our own bus plus a `$XDG_RUNTIME_DIR/gvfs` that is already a mount
— evaluated at import, while a fresh directory has no `gvfs` in it yet. `NEEDS_GVFS`, which
gates the network tests, is the same condition with the same reasoning.

**The network tests use `localtest://`, a gvfs backend that needs no server.** It ships
with gvfs, serves local files, asks for no credentials and adds no dependency, while being
a network location in every way this application decides on: a scheme that is not `file`, a
mount under `$XDG_RUNTIME_DIR/gvfs`, and something `can_unmount` is true of. The share used
is `/tmp`, which is where the driver puts each test's temporary home — so finding that home
in the listing proves the panel is really reading the share and not the local directory of
the same name. Its own root is `/`, which is what makes the ".." test possible. What it
cannot cover is the half that only a real server has: authentication, and the operations
WebDAV refuses. Those are checked by hand, against a wsgidav instance on localhost.

**Two runs, not one — the archive tests and the previewer test need opposite
environments.** A runtime directory of its own has no Wayland socket in it, and GNOME
Sushi (somebody else's GTK application, D-Bus activated) then dies at startup with
`Can't create a GtkStyleContext without a display connection`; X11 on `:99` does not save
it, though the display is reachable and grustyfm itself uses it. With the *real* runtime
directory Sushi starts — because it finds `/run/user/<uid>/wayland-0` and quietly connects
to the **developer's own desktop**, which is where its window went all along. So the
previewer test used to pass by leaving the sandbox, and it is `NEEDS_PREVIEWER` that keeps
this straight: it activates Sushi for real (`Peer.Ping`) rather than merely asking whether
the name is activatable, and skips when it cannot start. **On Ubuntu 26.04 one run is
enough:** Sushi 50 does start on Xvfb's display with a runtime directory of its own, and
the previewer test passes in the full run; the second run is for 24.04. On the Wayland
run Sushi comes up on the run's own shell: it finds it as `wayland-0`, the name GTK looks
for, since nothing D-Bus activates has a `WAYLAND_DISPLAY`.

**`App.close()` sends SIGTERM**, which kills the process before GTK runs dispose — so
nothing about teardown is exercised by an ordinary test. `App.close_window_gracefully()`
sends a real `WM_DELETE_WINDOW` instead and returns the exit code together with
everything the application printed; `test_closing_the_window_is_clean` uses it to assert
that GTK stayed quiet. Note that the window has to be found by walking the whole X tree:
a window manager reparents the client into a frame, and GTK's unmapped group-leader
window carries `_NET_WM_PID` and `WM_PROTOCOLS` exactly like the real toplevel while
ignoring the close message. So does a **popover**, which on X11 is a window of its own —
mapped, override-redirect, and found before the main window: with the completion's list
up, the close went to the list and nothing closed. Override-redirect windows are skipped,
as a window manager would never send them the message.

**The locale is pinned, not inherited.** Tests look widgets up by their visible label,
so `App` starts the application in `ru_RU.UTF-8` and the labels above are Russian. That
locale has to be generated on the machine (`sudo locale-gen ru_RU.UTF-8`); the driver
says so outright rather than letting the app fall back to English and the lookups fail
as "widget not found". `App(lang=C_LOCALE)` gives the untranslated interface, which is
what `test_interface_is_translated_not_hardcoded` uses to prove the Russian really comes
from the catalogue and is not baked into the binary. **Sizes come from GLib's catalogue**,
not ours ("5 байт", "1,5 КБ"), which on Ubuntu is in `language-pack-gnome-ru-base`: without
it the tests of sizes read English units.

**Why the X11 invocation is that baroque** ([x11-session.sh](tests/gui/x11-session.sh)) —
every part was measured, do not simplify it:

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

**An ad-hoc probe against the *real* session bus needs no other grustyfm running.** The
application has an `application_id`, so a second instance hands its request to the first
over D-Bus and exits at once — which the driver reports as "grustyfm exited during startup"
with no output at all. The committed tests never meet this, because `dbus-run-session`
gives each run a bus of its own; a probe pointed at the live session (the way to reach a
share that is already mounted there) does.

**Verified limitations — do not waste time rediscovering them:**

- **The notes below were measured on GTK 4.14 and libatspi 2.52 (Ubuntu 24.04), and the
  suite still speaks their role names.** Ubuntu 26.04 — GTK 4.22, libadwaita 1.9, libatspi
  2.60 — changed what follows, each item a set of tests that failed until it was handled:
  - **Roles were renamed.** libatspi calls `ATSPI_ROLE_PUSH_BUTTON` "button" (the same
    role, 43), and GTK gives a `GtkSwitch` the role "switch" instead of "check box" — and
    an `AdwSwitchRow` "switch" too, instead of "list item", without an action, the switch
    inside it having `toggle`. `driver.role_of` reads a role and gives the old name, and
    every comparison goes through it, so `find("check box", …)` finds a switch on both.
  - **A view switcher's tab has a `click` action**, and Tab reaches only the tab showing,
    so the preferences' second page is picked by its action (`_open_list_preferences`
    keeps the Tab and Space way for 4.14).
  - **The rows of an `AdwExpanderRow` are not in the tree at all** — open or closed, to a
    fresh client too — while they are on screen. The search dialog's number is typed in
    from its filter's switch by Tab (`set_search_number`).
  - **A `GtkMenuButton` below the fold opens nothing at its first `click`**: GTK scrolls
    the page to it, and the popover opened meanwhile closes. `tab_to` brings it into view
    first. The menu button itself is now a "button" with the "toggle button" inside it,
    one level deeper than before.
  - Not used yet, but true there: extents relative to the window are real (`WINDOW`
    coordinates; `SCREEN` ones are still 0), and the volumes dropdown has a "toggle
    button" child with a `click` action.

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
- **Most tests need no marks at all**: with nothing marked the operations take the row
  under the cursor, so `focus_row(name)` and then the key is the whole of it. Marks are
  made with `App.mark_current_row()` (Insert: mark, and down a row), the keys a test is
  about, or `App.mouse_click(point, button, mods=["ctrl"])`, and read with
  `App.marked_rows(side)` — the name cell's **description**, which the
  application sets on the name's label (`помечен`) and GTK hands on to the `table cell`. Not
  the cell's own `accessible-description` nor the box around the label: GTK 4.14 carries
  neither over to AT-SPI (measured). `focus_row` walks up or down, whichever way the row is
  in the list the keyboard is in — a row not on screen yet counts as below. It used to walk
  only down, and a test that had just changed something in the folder shown failed: the
  watch read that row again under the walking cursor, GTK gave the keyboard to the new row
  only at the next layout, and a press in between took the cursor past it for good.
  **`press(key, mods=…)` lets the modifiers go after every key**; `App.press_holding(
  ["shift"], "Down", "Down", "Up")` holds them throughout, as a hand does — the marks'
  Shift is tested both ways.
- **`App.selection_active()` is not "is anything marked".** It reads the `F3 Просмотр`
  button, which `update_button_states` disables when the row under the cursor is a
  directory or "..". To check that the app really takes what a test meant, press `F5` and
  assert the copy dialog opens — but first move one panel elsewhere: both panels start in
  the same directory, and a transfer into the folder the files already live in is refused
  with a toast, so F5 opens nothing. It reads `SENSITIVE`: until the quick search it read
  `ENABLED`, which GTK 4 never sets, so it answered False whatever was selected.
- **A file-list row's accessible name is every cell's text run together** —
  `'a.txt text 5 байт 12:02 -rw-r--r--'` — so names are read off a row's first `table cell`,
  which is the name's (`_cells` in the driver; `focused_row` too). The header is a
  `table row` as well, of `filler`s named by the titles rather than column headers, and
  with no action: a header cannot be clicked over AT-SPI. A hidden column is not in it.
- **The file list exposes no `Selection` interface** (`ColumnView`, role `tree table`);
  `Table`/`TableCell` do not exist in GTK 4.14 at all and rows offer only a
  `listitem.scroll-to` action. This is a **GTK4 platform gap, not a bug in this app** —
  Nautilus behaves identically. It is why marks are made with keys rather than over
  AT-SPI, and why `focused_row()` reads the `FOCUSED` state instead.
- **The bookmarks button is a `GtkMenuButton`**, so its AT-SPI role is
  `toggle button`, not `push button`. Only F2–F8 are plain buttons. The network button
  next to it is one too, and so are the volumes dropdown's own button and the lock — four
  per panel — so they are told apart by name (their tooltip, or a name pinned in the
  markup) and never by index. Being a *toggle*, an
  already-open menu closes if the button is activated again: `open_network_menu` checks
  `CHECKED` first. A plain `GtkToggleButton` that is down reports `PRESSED` instead, never
  `CHECKED` — the mark colour's buttons in the preferences (measured).
- **The path entry is driven through Ctrl+L, not through AT-SPI** (`App.go_to`). Over
  AT-SPI alone it cannot be — measured all three ways: its `activate` action reports
  success and emits nothing, `Atspi.Component.grab_focus` raises `atspi_error`, and its
  extents come back at (0, 0), so there is nowhere to click either. But Ctrl+L sent through
  XTEST gives it the keyboard, `set_text_contents` then works as it does in any dialog,
  and an XTEST Enter activates it. So it needs `NEEDS_KEYBOARD`. *Reading* it is
  `panel_path()`. Shift+Tab does **not** get there — tried first, and Enter went elsewhere.
- **A `GtkListBoxRow` carries no accessible action and no extents either** (0, 0, like
  everything else here). That is why the network menu and the bookmarks are boxes of flat
  **buttons** ([connect.rs](src/file_panel/connect.rs),
  [bookmarks.rs](src/file_panel/bookmarks.rs)) and not `GtkListBox`es — the bookmarks were
  one, and nothing outside could pick a bookmark: a button has a name and a `click` action,
  so the menu can be driven (`App.open_bookmarks_menu`, `click_bookmark`). It also removed
  the row-index bookkeeping — each button holds the place it opens. Their labels carry
  libadwaita's `body` class, the text's weight: a button's label is bold, and a menu's items
  are not.
- **A `GtkColumnView` realizes only the rows on screen**, so `panel_files()` sees only
  those. Waiting for a name that sorts far down a long listing waits forever; pick one
  from the top. Reading them is also not free: one `panel_files()` over a list of 10000
  rows costs a good fraction of a second, which is enough to make a polling loop the
  slowest thing in a measurement.
- **A window that closes mid-read raises `atspi_error: The application no longer exists`**
  — about that window, not the application. `App.window_titles` skips both that and the
  `None` a window can come back as between the child count and the lookup; without it the
  progress window closing itself made any test polling `wait_for_dialog_closed` flaky.
  Raised about the *application* — `main_window()` or the count itself — it is no race
  but a crash: look at the exit code (`App.proc.poll()`, -11). GTK 4.14 crashes so with
  a hidden window about; see the shortcuts window under Architecture Notes. A **node**
  that goes between being listed and being read — a row its list has just replaced —
  raises another code, 1 ("no interface Accessible on the object"), which failed a walk
  of the tree one full run in a few on either display; the walks skip such a node and
  what was under it (`_gone` in the driver), and still raise the application's.
- **A `GtkSpinner` does not appear in the AT-SPI tree at all**, visible or not — during a
  read the only node that shows up is the scroll bar. So the busy spinner has **no GUI
  test**; it was verified by recording the screen with `ffmpeg -f x11grab` while a slow
  read ran and looking at the frames. A single `import -window root` is too slow for this
  (~0.8 s per shot) and misses windows shorter than that.
- **The tree walks stop at a depth, and a popover's contents are past it.** `find`,
  `find_all` and `click` default to `SEARCH_DEPTH` (12), which covers the main window;
  anything inside a popover needs `depth=POPOVER_DEPTH`. This is not theoretical — wrapping
  each network-menu row in a box to hold its forget button pushed every server one level
  down, and the menu then read back as empty rather than as an error.
- **A `GtkMenuButton` with no label takes its accessible name from what its popover
  holds.** The network button came out called "Подключиться к серверу…", and with servers
  remembered, all of them run together — which a screen reader would read out as the
  button's name, and which made a test's own lookup match the button instead of the item
  inside it. Fixed by pinning the name in the markup (`accessibility { label: … }`);
  `test_the_network_menu_offers_connecting_when_nothing_is_remembered` is what caught it.
  The bookmarks button is pinned too, since its items became buttons.
  **A plain `GtkButton` does the same** once a popover is parented to it: the back button
  came out named after every place in its history menu. Pinned the same way.
- **The history menus are checked by hand**, because they open on a right click and the
  buttons have no extents over AT-SPI. The way that works: `import -window root` under
  Xvfb with a fixed screen (`xvfb-run -s "-screen 0 1280x800x24"`), read the back button's
  position off the picture, send a button-3 press and release there through XTEST, then
  find the places as `push button`s from `app_root()` at `POPOVER_DEPTH` and click one.
- **A `GtkSwitch` appears as role `check box`, named by its *tooltip*** — it has no
  label of its own. The MD5 toggle in the copy dialog is found as
  `find("check box", "Включить проверку целостности файлов с помощью MD5")`.
  Radio buttons in that dialog are `check box` too.
- **An `adw::SwitchRow` is a `list item`, and it carries the state itself** — measured on
  the preferences dialog. The row holds two `label` children (title and subtitle) and a
  `check box`, and *both* the row and the check box report `CHECKED`, while `SENSITIVE`
  is cleared on the **row**, not on the box. The same holds for any container: `set_sensitive(false)`
  on a box greys its children on screen, but each child still reports `SENSITIVE` over
  AT-SPI, since that reflects the widget's own property — set it on the widget itself. An `adw::PreferencesGroup` shows up as a
  `label` with the group's title next to a `list` of the same name. The preferences
  window itself is an ordinary titled `frame`, so `wait_for_dialog` does find it — but
  reaching it needs `org.gtk.Actions.Activate` for `preferences` on
  `/io/github/artokarin/GrustyFM` (an **application** action, hence that path rather than
  the window's), because the menu items that would open it have no accessible name. **A page
  other than the first is not in the tree at all until it is shown**, and its tab — a
  `page tab`, like every view switcher's and the About dialog's — has no action: it is
  reached by pressing Tab until it is `FOCUSED` and then Space
  (`_open_list_preferences`). Dragging a row there is checked by hand, with XTEST mouse
  events at coordinates off a screenshot.
- **The keyboard-shortcuts window is read through `App.secondary_window_labels()`**,
  and every part of that is forced by AT-SPI. A `GtkShortcutsWindow` appears as a
  **nameless `panel`**, not a titled `frame` — `wait_for_dialog` cannot find it, even
  though the window really does carry a title (`_NET_WM_NAME` has it). Its rows sit
  deeper than the default search depth of 12. And a group's heading is **not a
  `label`**: GtkShortcutsGroup builds it with `accessible-role: CAPTION`, and a caption
  has no accessible *name* at all — the text comes back only through the Text
  interface. The window is opened with `Ctrl+?`, i.e. `press("question",
  mods=["ctrl", "shift"])`; `?` is a shifted key.
- **Items in a `GtkPopoverMenu` have no accessible name** in GTK 4.14 — the main
  menu's entries are all `menu item ''` — **but they can be read and clicked all the
  same.** Each has a `click` action and a `labelled-by` relation, and the label at the
  other end gives the item's text through the Text interface (role `invalid`, no name);
  a greyed item reports no `SENSITIVE`, a check item is role `check menu item`. That is
  `App.menu_items`/`click_menu_item`, and why the context menu could be a real menu. Only
  items that are `SHOWING` count: a submenu's page sits in the tree while the main page is
  up. The menu's actions can also be read off the bus: `gdbus call --session --dest
  io.github.artokarin.GrustyFM --object-path /io/github/artokarin/GrustyFM/window/1
  --method org.gtk.Actions.DescribeAll`. And the application's own actions — `history`,
  `preferences` — are run with `org.gtk.Actions.Activate` on
  `/io/github/artokarin/GrustyFM`: `App.activate_action(name)`.
- **A `GtkCheckButton` offers no action over AT-SPI in GTK 4.14** ("No action with index
  0"), unlike a `GtkSwitch`; it reports `CHECKED`, and `INDETERMINATE` when half-set. An
  `AdwEntryRow` is a `list item` named by its title twice ("Числом Числом") holding a
  `text`, and its apply button shows only for text *typed* into it — text set over AT-SPI
  does not count. Both are reached the way the preferences' page tab is: `App.tab_to(node)`
  presses Tab until the node is `FOCUSED`, then Space ticks a box and keys type. An
  `AdwComboRow`'s list is a popover of its own and is not driven by any test; changing the
  group is covered by the unit tests of `modes::needs_admin` and by hand.
- **A `GtkSearchEntry` is role `entry`**, not `text` like a `GtkEntry` — that is how the
  history window's search is found.
- **Letters are typed through XTEST one key at a time when the cursor matters.**
  `type_into` sets the whole text over AT-SPI, which leaves the cursor at the *start*, and
  a folder is written out after what was typed only with the cursor at the end — so the
  tests of that press letters (`KEY` holds all of them). Latin ones only: Xvfb's keymap is
  US, and XTEST has no key to send for a Cyrillic keysym, so the quick search's case
  folding of Cyrillic is the unit tests'.
- **The quick search's field is a `text` as well**, named «Быстрый поиск» — the path
  entries have no name, and `App.path_entry` leaves it out by that. While hidden it is not
  in the tree at all; `App.quick_search()` reads it as `(text, found)`, nothing found being
  `INVALID_ENTRY`, which the field sets along with its red.
- **A modifier held while the test looks is `App.hold(["shift"])`**, a `with` block: down
  before it, let go after it whatever happened inside. That is how the context menu's
  "Удалить безвозвратно" and the F8 button's tooltip are read — a tooltip is the widget's
  AT-SPI *description*, and GTK keeps it in step while it changes.
- **A widget's place on the screen is `App.widget_point(node)`, on Wayland only**
  (`widget_points_supported()`): the shell gives the window's frame, AT-SPI the widget's
  place in it. On X11 under Xvfb and openbox GTK 4.22's `WINDOW` extents are 17–18 pixels
  off the X window's geometry (measured on the F8 button), so the tests that click a
  toolbar button with the mouse — Shift+click on F8, Shift+click and Ctrl+click on F5
  and F6 — are skipped there, and were checked by hand on X11 with that offset added.
- **libadwaita's `AlertDialog` is a window named by its heading** when its parent is no
  `AdwWindow`, as the main window is not: `wait_for_dialog('Удалить файл "a.txt"
  безвозвратно?')` finds it. Over an `AdwWindow` it is a sheet inside it, no window at all.
  GTK's `AlertDialog`, which had no title either way, is no longer used.
- **An AT-SPI `click` answers before the click is carried out.** The checksum window's copy
  button, clicked so and followed at once by Ctrl+V, pasted what the clipboard held before:
  the test waits for the toast that says it was copied.
- **GTK's file dialog is the portal's, and the portal's chooser looks for the network.** GTK
  4.22 opens `gtk::FileDialog` through xdg-desktop-portal, so the chooser is another
  process (Nautilus's, on GNOME 50) and in no tree of the application's; and as it opens it
  browses the network, for which gvfs starts `wsdd` — which outlived the test session and,
  confined by AppArmor, could not be killed from a terminal in VS Code (`Permission
  denied`, sandbox or none). GTK's own chooser does the same through the application's
  gvfs. So the saving test sets `GDK_DEBUG=no-portals` (GTK's chooser, in the application:
  a titled `frame`, Return takes the name offered) and `GIO_USE_VFS=local` with pytest's
  `monkeypatch` — `App` takes its environment from `os.environ`. No `wsdd` was left so
  (looked for after each run). The portal's chooser, which users see, is checked by hand.
- **Drag and drop is driven by real mouse events through XTEST** (`App.drag`), and GTK on
  X11 drags between two widgets of one application from them as from a hand — measured,
  every case passed first time. The coordinates come off the screen, since AT-SPI has none:
  `App.row_geometry(first, second)` selects two rows of the left panel with a row between
  them through the quick search, takes a picture of the window each time (Xlib's
  `get_image`, no imaging library), and the two lowest bands of lines that changed are those
  rows — the toolbar above changes too, its F3 button following the cursor. Their middles
  give the row height and the top; the right panel's rows are half a window across.
  `row_point` and `empty_point` turn a name or "below the last row" into a screen point,
  **counted from a listing two reads in a row agree on** (`_whole_files`): one read walks
  the rows over AT-SPI for a tenth of a second or two, and a row the folder's watch swaps
  meanwhile — 300 ms after a change it replaces every row that differs, a folder whose atime
  the other panel's reading has just moved, say — is missed, the names after it a row early.
  A drag then began on the row above: one X11 run in fifteen, and the "one Wayland run in a
  dozen" a test had carried a comment about. Pick the two rows by names the quick search can type: Latin ones, see above. On the
  Wayland run the events go through RemoteDesktop and the rows are placed by AT-SPI and the
  shell instead of pictures (see "Two displays" above); the two rows are still selected, so
  the cursor ends where the tests expect it.
- **The search dialog is driven over AT-SPI as it stands** (`App.search`), deeper than a
  popover (`DIALOG_DEPTH`). An `AdwEntryRow`'s `text` is named by its title; a switch is a
  `check box` with a `toggle` action — an `AdwExpanderRow`'s enable switch too, named by
  its title and, once open, its rows' titles after it; an `AdwSpinRow` is a `text` named
  by its title with a `spin button` inside that takes `Value.set_current_value`. The
  units' `DropDown`s and the calendar are not driven: the defaults (megabytes, days) do,
  and "between dates" is the unit tests'. The results' line is a `label` holding
  "Найдено:", in the tree only while a panel shows results (`search_statuses`). The
  calendar was checked by hand: a click on the day already selected — today — emits no
  `day-selected`, and is caught by its cell on the press.
- **A copy or a move is waited for through the header bar's button**, not a window: it
  opens none. The button ("Операции с файлами") is in the tree only while shown — half a
  second into an operation, and for three seconds after the last with "Все операции
  завершены" as its description — so `App.wait_for_operations_done()` takes either that
  description or the button staying away long enough that one still going would have
  brought it up. The list's buttons are named "<action>: <operation>" ("Пауза: Копирование
  "gamma.log""), pressed by `App.click_operation(action, operation)`; pressed again, the
  header's button would close an open list, so `open_operations` presses it only while it
  is not `PRESSED` — the state it reports with the list open, its parent `EXPANDED`
  (measured). Looking for rows instead closed the list now and then: read while they were
  being built again, it held none. A paused copy has no time to spare either: half a
  second spent looking let a 3 GB copy finish before the pause landed. A
  copy that must still be going when the test looks at it is a 3 GB sparse file paused at
  once (`_big_copy_paused`): sparse, it costs nothing to make; paused, it writes little —
  `/tmp` may well be tmpfs, that is memory. **Such a test holds its copy to a pace**
  (`@copies_slowly`, or `App(copy_limit=COPY_LIMIT)`: 500 MB/s, through
  `GRUSTYFM_TEST_COPY_MBPS`, which nothing else sets). Unheld, the copy into tmpfs was over
  in a second and a half while the pause arrived about a second in, and one day — no code
  changed, D-Bus updated — the tests of pausing failed five times in eight on X11, at the
  commit before as much as after. Only the pace differs (`Pace` in
  [copy_manager.rs](src/copy_manager.rs), a sleep between blocks in slices of 5 ms, each
  followed by the checkpoint that parks a pause and takes a cancellation); a file under a
  megabyte waits nanoseconds, and the tests of small copies are not held. A permanent
  deletion is held the same way, by the entry (`App(delete_pace=…)`, through
  `GRUSTYFM_TEST_DELETES_PER_SECOND`): three hundred files here go in a few hundredths of
  a second. `App.request_close()` asks the window to close
  without waiting for the process, for the question it puts up first.
- **The volumes `DropDown` cannot be driven through AT-SPI.** It shows up as role
  `combo box` with no actions and no child buttons, its popover contents never appear in
  the tree — not even after opening it with a real XTEST mouse click — and its extents
  come back as `(0, 0)`. So mounting and eject are **not reachable by GUI tests at all**
  and have to be checked by hand with a physical drive. Two things are reachable, though:
  - **What it says.** The `GtkDropDown` template declares itself `labelled-by` the item
    on its button, so the combo box's accessible *name* is the selected volume's text —
    `App.volume_label(side)`, which is what
    `test_the_volumes_dropdown_names_where_the_panel_is` asserts.
  - **A pick**, by a real mouse click at coordinates read off a screenshot
    (`import -window root`, then `Atspi.generate_mouse_event(x, y, "b1c")`); the panel's
    path entry then says where it went. That is how the popup-activation handler was
    verified. Move the pointer to the row before clicking — the dropdown's own tooltip
    covers the first row of the popup and swallows the click. Such a probe is not
    committed: it depends on pixel coordinates and on whatever volumes the machine has.

## Architecture Notes

- **Widgets**: `AppWindow` and `FilePanel` are GObject subclasses of
  `Gtk.ApplicationWindow` and `Gtk.Box`; their trees live in
  [app_window.blp](src/app/app_window.blp) and
  [file_panel.blp](src/file_panel/file_panel.blp) and reach the code as
  `#[template_child]` fields on the `imp` struct. The window's template embeds the
  panels as `$GrustyFmFilePanel`, so `FilePanel::ensure_type()` must run in
  `class_init` before the template is parsed. Handlers capture the widget with
  `glib::clone!(#[weak] …)` — a strong capture would close a cycle through widgets
  the object itself owns. `Rc` appears in one place only: the conflict dialog's `Fn`
  callback, shared across its five button handlers and its close request
  ([replace_dialog.rs](src/app/replace_dialog.rs)). It dies with the window it belongs
  to. The progress dialog used to need two more — one per completion callback, and one
  for its per-file widget map — and both went with the rework described below.
- **Two kinds of dialog: a question and a form.** A question is libadwaita's
  `AlertDialog` — an error (`ui::error_dialog`), a confirmation, and the short ones that ask
  for a line, F2, F7 and Num+, their fields its extra child; it closes as it is answered,
  and Escape is its close response. A form is a window of its own built with
  [ui.rs](src/ui.rs)'s helpers — F5 and F6, the conflict, the progress window, connecting
  to a server. GTK's `AlertDialog` was a third kind beside them, and went: errors and
  confirmations looked unlike F8's question.
- **A dialog whose callback carries an operation must answer when it is closed.** Every
  hand-built `gtk::Window` in here is dismissed by its buttons *and* by the window
  manager's X, and GTK reports the second through `connect_close_request`. Where the
  callback is the only thing that continues the work, losing it loses the work in
  silence: closing the conflict dialog used to abandon the whole copy — nothing copied,
  no toast, not a line in the log. The rule is `ui::answer_once` plus a close request
  that supplies the default answer; the wrapper is what stops the close firing a second
  answer behind a button that was already pressed.

  **A modal dialog closes before its answer runs.** The answer may open the progress
  window, and a completed copy closes that at once. Shown while the previous modal was
  still up and closed before the compositor had mapped it, it left Mutter (GNOME,
  Wayland) dimming the main window for good with nothing on top — reproduced on a live
  session, and cured by the order alone. So the conflict dialog's buttons close the window
  and *then* answer (the close request, told a button is on its way, stays silent), and
  the copy dialog closes before it starts the copy. Xvfb and openbox do not show this.

  An operation's window asks what its X means while the operation goes on: stop it, go on
  in the background, or neither (`ask_before_closing` in
  [progress_dialog.rs](src/progress_dialog.rs)); it used to *be* the operation, its X a
  Cancel. The main window asks before it closes while operations are unfinished (see
  "File operations run in the background"). And the
  connect dialog captures its panel **strongly**: with
  `#[weak]`, closing it mid-mount made every upgrade fail and `glib::clone!` skipped the
  body, navigation included, so the share mounted and the panel never went there.
- **Nothing blocking goes in the thread pool.** It is GLib's `GThreadPool`
  ([thread_pool.rs](src/thread_pool.rs); the `threadpool` crate before it had not changed
  since 2020), one of ours, sized to `available_parallelism()` and shared by directory
  reads and the other short tasks — so one task that waits
  without bound starves all of them, silently: no error, just listings that never
  start. Two used to. Launching a file parked a worker on `child.wait()` for the whole
  life of the editor ([open_with.rs](src/open_with.rs) now uses
  `gio::AppInfo::launch_default_for_uri_async` and `gio::Subprocess`, both reaped by
  GLib); and a listing over gvfs passed `Cancellable::NONE`, so a dead server held a
  thread for ever (the panel now keeps the read's `Cancellable` and cancels it when a
  newer read starts, which is also what makes the generation counter honest). Where a
  synchronous call genuinely has no async form — `find_enclosing_mount` — it goes to
  `gio::spawn_blocking`, which is Gio's own pool and not ours.

  **So no operation is in it at all**: a copy, a move, the MD5 pass and a deletion past the
  wastebasket each have a thread of their own (`thread_pool::spawn_own`), and so do the walks
  of unknown size outside the queue — a folder counted for its properties, what is put back
  from the wastebasket, an undo item by item: each is a call to its backend, and a server
  that stops answering held a thread of the pool for as long as it liked. A permanent
  deletion used to be a walk on the pool, with nothing on screen and no way to stop it. A
  paused operation parks its thread
  on a `Condvar` (`PauseGate` in [progress_dialog.rs](src/progress_dialog.rs)) for as long
  as the user likes, and several can be paused at once — on the pool that was safe only
  while the progress window was modal and one operation ran at a time. The worker parks
  only at `reporter.checkpoint()`, which every loop that used to ask `is_cancelled` now asks
  instead (between 1 MB blocks, between files, between checksums); it looks at the
  cancellation flag every 100 ms while parked, so Cancel still stops a paused copy at once.
- **A directory that cannot be read says so.** `DirectoryListing::error` travels back with
  the entries and the panel raises a toast. An unreadable directory used to come back
  empty, which is exactly what an empty directory looks like. An errored listing is also
  not applied, so the rows already on screen stay: `navigate_to` no longer gates on
  `exists()` and `is_dir()` — two `stat` calls that block the main loop on a hung mount,
  the very freeze the asynchronous read exists to avoid — and instead lets the read
  answer and puts the panel back where it was if the answer is no — **and the history of
  back and forward with it** (`Revert` in [mod.rs](src/file_panel/mod.rs)): a navigation
  keeps the history as it was, and a folder that would not open is left out of it, wherever
  it is. It used to stay, and the first Alt+← led to where the panel already stood; a
  folder gone that back or forward led to stayed a step there for ever.
- **Signals in markup**: toolbar clicks are declared in `app_window.blp` as
  `clicked => $handle_copy() swapped` and resolved through
  `#[gtk::template_callbacks]` on the `AppWindow` wrapper, bound by
  `klass.bind_template_instance_callbacks()`. `swapped` is what makes `&self` the
  first argument; the macro takes only as many signal arguments as the method
  declares. A name that matches nothing is **fatal at startup** — GTK refuses to
  build the template (`No function named ...`), so every GUI test catches it. A name
  that matches the *wrong* handler is silent, which is why
  `test_toolbar_buttons_are_wired` clicks the buttons for real.
- **F7 and F2 are asynchronous** (`make_directory_future`, `set_display_name_future` in
  [create_rename.rs](src/app/create_rename.rs)). They used to be `std::fs` calls on the UI
  thread, which on a server froze the window for a round trip. **The line under the name
  says why the answer is grey** as it is typed: no name, a slash, or a name the folder has
  (asked off the main thread 150 ms after the typing rests; on a disk blind to case, F2's
  "Report" for "report" finds the file itself and is no clash). That look is no promise:
  the backend's `Exists` decides, and since a question closes as it is answered, a refusal
  puts it up again with the text and the reason under it. F2 left as it came — compared
  before trimming — renames nothing; edited, the name is trimmed, as Nautilus trims it.
- **The window comes back as it was closed** ([window_state.rs](src/app/window_state.rs)),
  as the gtk-rs book does it: the close request writes `default_size()` — which GTK keeps
  as the size of the window *not* maximized, so a maximized one is restored to it — and
  `is_maximized()` into `window-width`, `window-height` and `window-maximized`, before the
  question about unfinished operations (a close that question holds off has saved for
  nothing, harmlessly); `AppWindow::new` sets them back before the window is shown, and
  the template sets no size. The shutdown calls `gio::Settings::sync`, or the write could
  still be on its way to dconf as the process ends. **The window cannot be narrower than
  its toolbar**, about 1142 pixels: a smaller width asked for comes out at that — measured,
  which is why the GUI tests use 1250, narrower than the X11 run's 1280-pixel screen, which
  openbox does not let a window pass. The **divider** is `panel-split`, the share of the
  width the left panel takes, so a window of another size divides in the same proportion;
  it can only be placed once the panes have a width, so a handler on `notify::max-position`
  — GtkPaned works that out at its first allocation — places it and disconnects, and from
  then on GTK keeps the proportion, both panels being resizable. With
  `remember-panel-split` off ("Display" in the preferences) the panels start even, and
  turning it off evens them at once; the share is written either way, so turning it on
  again brings back the last. Driven in the tests through the display
  (`App.resize_window`, `window_size`) and the title bar's "Развернуть" — **and waited for
  in the application too** (`app_window_size`, over AT-SPI): the display can know the new
  size first, and a close in between wrote the old one, one full X11 run in five or so.
- **Construction order**: `constructed()` only wires signals; anything needing
  `Application` or GSettings happens in `AppWindow::new` afterwards. Focus is grabbed
  **after** the panels are pointed at a directory — `grab_focus` on an empty list
  model leaves no focused row, which the arrow-key GUI test catches.
- **Disposal differs between the window and the panel.** `FilePanel` (a `GtkBox`) just
  calls `dispose_template()`. `AppWindow` must **unset `child` and `titlebar` first**:
  `gtk_widget_dispose_template()` unparents the template's widgets directly, but
  `GtkWindow` also keeps those two in private fields that `gtk_widget_unparent()` does
  not clear. Unparenting the child dropped its last reference, and the `GtkWindow`
  dispose that glib chains up to afterwards freed it a second time —
  `Gtk-CRITICAL: gtk_widget_unparent: assertion 'GTK_IS_WIDGET (widget)' failed` on
  every quit. Going through `set_child(None)`/`set_titlebar(None)` clears the private
  fields too. Reproduce with a real `WM_DELETE_WINDOW`: SIGTERM never runs dispose, so
  the GUI tests cannot see this class of bug at all.
- **The shortcuts window is GTK's, built when asked for and destroyed when closed**
  ([shortcuts.rs](src/app/shortcuts.rs)), behind an action of our own named as GTK's
  help overlay's is, `win.show-help-overlay`; while it is open, the action brings it
  forward. The accelerator (`<Control>question`) is set on the application, as GNOME
  applications do. It used to *be* the help overlay
  (`gtk_application_window_set_help_overlay()`), which keeps the window hidden between
  openings — and **no window may be kept hidden here**, because of a GTK 4.14 bug that
  crashes the application under any AT-SPI client, a screen reader as much as the GUI
  tests. The root's `GetChildAtIndex`, asked for an index past the windows shown, answers
  with the *last* window in GTK's list, shown or not, and a hidden one has no object path:
  SIGSEGV in `handle_accessible_method` (gtkatspiroot.c:316, `g_variant_new ("((so))",
  name, NULL)`). A client that counts two windows and asks for the second as the progress
  window closes itself does exactly that — after every copy. Found by three GUI tests
  failing on every run (a commit that had passed them failed them too), caught under gdb
  with Ubuntu's debuginfod, and confirmed by destroying the overlay: five crashes in five
  runs before, none after. GTK's `main` answers with an error instead; Ubuntu 24.04 has
  4.14.5. The "flaky" progress-window test was this all along.

  There used to be ~160 lines of hand-built boxes, frames and monospace labels here;
  `GtkShortcutsWindow` lays the groups out in columns, renders the accelerators through
  `GtkShortcutLabel` — `<Alt>Left` becomes "Alt + ←", with the key names in GTK's own
  translation — and brings its own search.
  Two things this depends on:
  - **GTK 4.14, hence the `v4_14` feature.** `gtk_shortcuts_window_add_section()` and
    its two companions did not exist before it; the only documented way to fill the
    window in was a `GtkBuilder` file, which no binding could do from code. Building
    the sections in Rust keeps the strings next to the `tr!` calls that already hold
    the same wording for the toolbar.
  - **`add_section`, never `set_child`.** The window keeps its pages in a stack of its
    own; `set_child` would replace the lot.
  - **One page, eighteen lines a column** (`max_height`; GTK's default is fifteen, and a
    group's title counts as a line). A group that does not fit starts the next column, and
    a third column is a second page. The groups are thirty-five lines: the file operations
    and the marks seventeen, the rest eighteen. At fifteen the general group already had a
    second page to itself, and with the marks' group GTK filled two pages in an order of
    its own, the navigation off the first; twenty made the window a thousand pixels high.
    So keys that belong together share a line: Ctrl+A and Ctrl+Shift+A, Num+, Num− and
    Num*, the sorting's two by two — with the marks' fourth line the sorting went to a
    second page — and Alt+← and Alt+→, which made room for Ctrl+R. Num* on Ctrl+A's line widened the column of keys for both groups in it.
- **F3's external previewer is GNOME Sushi, over D-Bus**
  ([previewer.rs](src/previewer.rs)), behind the `use-external-previewer` setting, which
  defaults to on. A plugin system was considered for this and is the wrong shape: Sushi
  is a D-Bus service, which is how GNOME extends a file manager, so the integration is
  one module with no state of its own. Five things it depends on:
  - **The interface is `org.gnome.NautilusPreviewer2`**, not the one the shipped `sushi`
    command-line tool calls. Sushi 46 exports both on `/org/gnome/NautilusPreviewer` and
    its README says applications are to use the second. The first takes an X11 window id
    as an `i` and formats `"x11:%d"` from it internally — meaningless under Wayland.
    Sushi 50 exports only the second.
  - **`ShowFile` is `(ssbs)` from Sushi 50 on, `(ssb)` before**, and GDBus refuses the
    other form with `InvalidArgs` — after the upgrade to Ubuntu 26.04 every F3 fell back
    to the built-in viewer that way. The call goes in the new form and, on that error
    alone, again in the old one. The fourth argument is an activation token, which Sushi
    puts on its window (`set_startup_id`) so that Wayland lets it come up in front; it is
    asked for as Nautilus 50 does, `startup_notify_id` of the display's launch context
    with no application and no files. Under X11 GTK gives none, and an empty string is
    what Sushi takes for "no token".
  - **Nothing is filtered by type on the way out.** Working out what it can render is
    Sushi's job; the built-in viewer's test of the bytes is the built-in path's only.
  - **The window handle is empty.** Sushi wants `"x11:<xid>"` or `"wayland:<token>"`, and
    GTK4 hands out neither from safe Rust — the first needs `gdk4-x11`, the second an
    asynchronous handle export. Sushi logs `Unhandled parent window type` and shows an
    unparented window. Its own launcher passes a window id of 0, i.e. the same nonsense.
  - **Availability is `ListActivatableNames`, not `ListNames`.** Sushi is started on
    demand and is normally not running; asking for activatable names sees the installed
    service (the Flatpak build included) without starting it, which matters because the
    preferences dialog asks on every opening. Failure at F3 time is different and needs
    no pre-check: the call is simply tried, and its error callback raises a toast and
    falls back to the built-in viewer.

  The built-in viewer ([file_view_edit.rs](src/app/file_view_edit.rs)) reads a megabyte
  at most (`read_beginning`), off the main thread: its window comes up at once saying it is
  reading, and closing it cancels the read — on a server the window used to stand still
  until the last block. **A larger file shows its beginning**, in whole lines, under a
  banner that says how much of how much; it used to be refused. What the bytes are is
  [decoding.rs](src/decoding.rs), pure but for iconv: the first 64 KB are read first, and
  a NUL in the first 8 KB (but for UTF-16 with its byte order mark) or control characters
  in more than one byte in a hundred make it **no text** — named with GIO's description of
  its type, and nothing more read, so a video of gigabytes costs 64 KB. The list of
  extensions it used to go by is gone: a PDF named otherwise was shown as text. **Text is
  UTF-8 if it is**, a character cut by the end of the reading aside, UTF-16 by its mark, and
  otherwise in the encoding this language's old files were written in by Windows
  (`legacy_encoding`: Windows-1251 for Russian, 1252 by default), said under the title. No
  detector, a dependency of its own: KOI8-R and CP866 come out wrong.
- **An archive is opened as a folder by mounting it with gvfs** ([archive.rs](src/archive.rs)).
  Enter on a `.zip` mounts it through the `archive://` backend and the panel walks into
  the FUSE path that comes back. That path is what the panel holds, which is the whole
  reason this was cheap: every operation takes a `PathBuf`, and `gfile` hands the FUSE path
  to `gio::File::for_path`, which turns it back into the `archive://` file — so reading a
  directory, F3, F5 and the MD5 pass work inside an archive with no change at all. A plugin system
  would not have helped; a gvfs backend *is* how GNOME extends a file manager. What it
  gives is **read-only**. Measured, not assumed:
  - **The host is escaped twice.** `archive://` + the archive's `file://` URI escaped, and
    escaped again. Escaped only once it still *mounts*, and the resulting mount is then
    unreachable — every call against it fails with "the specified location is not
    mounted". The FUSE directory carries the host in that same doubled form, so reading it
    back takes two unescapes. Both directions are unit-tested.
  - **The format list is what `gvfsd-archive` actually mounts**: zip, tar, tar.gz, tar.bz2,
    tar.xz, tar.zst, cpio. **7z and rar are refused** — libarchive reads the stream without
    seeking (`Current client reader does not support seeking a device`) — and plain `.gz`
    is not an archive. They fall through to the system application, as before.
  - **The list is of content types, not "is it a zip"**: `.docx`, `.odt`, `.jar`, `.epub`
    and `.apk` are zip containers too, and opening a document as a folder would be a poor
    answer to Enter. Each has its own type, so naming the archive formats excludes them.
  - **Being inside an archive is decided by parsing the mount directory's name**, not by
    `g_file_find_enclosing_mount()`. The tidier API is a synchronous D-Bus round trip, and
    this question is asked on every selection change. The cost is a dependency on how
    gvfsd-fuse names mounts; if that changes, ".." leads to the mount directory and the
    refusals stop firing — a poor message, not a risk to data.
  - **Nothing is unmounted.** Mounts outlive the process, unmounting is asynchronous and
    would have to race the shutdown, and Nautilus leaves them up too. Re-opening the same
    archive is then free, because gvfs answers `AlreadyMounted` — which is treated as
    success. They do not clutter the volumes dropdown either: `is_system_mount`
    ([volumes.rs](src/file_panel/volumes.rs)) already drops everything under `/run`.
  - **`..` at the top of an archive is overridden** (`archive::parent_of`, used by
    [directory.rs](src/file_panel/directory.rs)): the real parent is the gvfs mount
    directory, which lists every mount in the session and is not where the user came from.
  - **Paths are shown as folders**, through `utils::format_path_for_display` — the gvfs
    mount point is a line of percent escapes that says nothing. Such a path goes back in all
    the same: an edit of it is read against the places on the way (see "What is typed into
    the path entry" below), and one typed afresh mounts the archive it runs through
    (`archive_on_the_way` in [address.rs](src/file_panel/address.rs)) — which is how a path
    copied out of the entry leads back.
  - **Writes are refused up front** with a message per case (`archive::WriteBlock`), rather
    than left to fail as "unsupported operation" halfway through. F6 *out of* an archive is
    refused too and names copying instead: the copy would succeed and the removal of the
    source could not.
  - **Nested archives work for free.** `g_file_get_path()`'s inverse gives an `archive://`
    URI for a file already inside a mount, so an archive within an archive mounts as
    `archive://archive%253A%252F%252Ffile%…` with no special handling.
  - **Symbolic links inside an archive are flattened** into ordinary files by the backend
    (it logs `FIXME: follow symlinks`), so `SymlinkMode` does not apply in there.
- **A server is reached the same way an archive is** ([remote.rs](src/remote.rs)): gvfs
  mounts `sftp://`, `smb://`, `dav://`, `ftp://` and the rest, `gvfsd-fuse` shows the
  result as a POSIX directory, and the panel holds that path. Operations on it do **not**
  go through FUSE: [gfile.rs](src/gfile.rs) turns the path back into the backend's own file
  (see "Every file operation goes through GIO" below). Authentication is not ours: `gtk::MountOperation` is GTK's own
  `GMountOperation`, asking for the password, verifying an unknown host key and offering to
  remember the answer, and gvfsd puts what it is told into the keyring. There is no
  password anywhere in this code. Measured, not assumed:
  - **The reverse mapping is free, but only for what is really mounted.**
    `g_file_new_for_path(<FUSE path>).get_uri()` gives `sftp://example-server/mnt/storage` in
    4.4 µs (2000 calls in 8.8 ms), so *display* needs no parsing. It answers `file:///run/…`
    for a path that merely looks like a mount, so **decisions cannot use it**: is this a
    server, what does ".." do, may F8 use the wastebasket — all of those read the mount
    directory's name, the same bet [archive.rs](src/archive.rs) already makes, and all of
    them are plain functions with unit tests.
  - **The URI is shown unescaped**, so a folder with a Russian name reads as one, and that
    costs nothing: `g_file_new_for_uri` accepts the unescaped form and resolves it to the
    same path. What is shown can still be typed back in.
  - **The scheme tells a server from everything else.** `mount.root().uri_scheme()` gives
    `file`, `archive`, `sftp`, `dav`, `localtest`, and `is_system_mount`
    ([volumes.rs](src/file_panel/volumes.rs)) now decides on that instead of on the path.
    It used to drop everything under `/run` — which is where gvfs mounts — so a share the
    user was **already connected to was invisible to this application**. Archives are still
    dropped, now because they are archives. gvfs reports no pseudo-backends among its mounts
    (no trash, recent, burn or network), checked on a machine where all are installed.
    A **shadowed** mount is dropped too: a GNOME Online Accounts drive is a volume, and once
    mounted the monitor hands it a shadow mount and marks the real one shadowed. Their
    default locations differ (the share's root against "My Drive"), so the dedup on them
    listed the account twice. By `mount-added` for the shadow the real one already reports
    shadowed — measured — so the rebuild that signal triggers is right. Every GOA account
    with Files on becomes such a volume (gvfs `monitor/goa`), so this holds for all three
    providers GOA 3.50 has: Google and Microsoft 365 set a default location of their own
    ("My Drive", "My Files") and were duplicated; Nextcloud's equals its root, so the old
    dedup caught it — measured with a stand-in account, see Testing.
  - **A mount has two interesting places, and they are not the same on a server.** For sftp
    `root` is `sftp://example-server/` and `default_location` is the remote home,
    `/mnt/storage/home/user`; for every other backend here they are one path, which
    is why this keeps catching people out. The rule is which question is being asked:
    - **"Where does this start?"** → `default_location`, but only when the user picked a
      *server* rather than wrote an *address*. `remote::Landing` makes every call site say
      which it is: the volumes dropdown and the network menu hold servers and go where the
      server says to begin (the remote home, as `sftp://host/` does in Nautilus); the path
      entry and the connect dialog take an address and honour it to the letter,
      `sftp://host/` included. Getting this wrong in either direction was reported: first
      the menu and the dropdown landed in two different places, then the rule was applied
      to typed addresses too and the path entry stopped going where it was told.
    - **"Is this path on the mount?"** → `root`. Three places ask it, and all three were
      wrong: the prefix match that names the volume in the dropdown, and — as a real bug —
      both paths that move a panel off a mount that is going away. Asked about the remote
      home, a panel standing at `sftp://host/` or `sftp://host/home` was left sitting on a
      dead mount. `g_file_get_path` on the root still answers after the mount is gone,
      which is what makes the check possible at that moment at all.
  - **`..` at the top of a share leads nowhere**, like the root of the filesystem. The real
    parent is the gvfs directory, which lists every mount in the session under a raw name.
    `remote::parent_of` is the one place the panel asks "what is above this?" and it
    dispatches: an archive to `archive.rs`, a share to `None` at its root, anything else to
    `Path::parent`.
  - **What the backends cannot do, and what follows.** WebDAV answers `chmod`, `symlink`
    and `g_file_trash` with "operation not supported" while creating, writing, `rename`,
    `mkdir`, `unlink` and `statvfs` all work; sftp carries real modes. Two consequences,
    both real bugs before this: applying the source's mode in
    [copy_manager.rs](src/copy_manager.rs) was fatal, so **F5 onto WebDAV failed after the
    data was written** — it is a warning now, and locally a `chmod` of a file we have just
    created does not fail anyway. And F8 cannot use the wastebasket, so `delete_ops.rs`
    decides **by location** and says "deleted permanently" in the confirmation *before* the
    user agrees. That deletion is recursive ([deletion.rs](src/deletion.rs)), because
    `g_file_delete` refuses a directory that is not empty — the one case a file manager has
    to handle — and an operation in the list, as a copy is.
  - **The menu remembers servers, not devices, and not folders.** A phone (`mtp`,
    `gphoto2`, `afc`) is mounted by gvfs exactly as a share is and stays "remote" for
    everything decided by location — listed through GIO, deleted from without a wastebasket
    — but it is no server: there is no address to type and nothing to reconnect to. It
    belongs in the volumes dropdown, which is also where it is ejected. `server_of` returns
    `None` for one, and `recent_servers` filters them out, which is what clears a phone an
    earlier build remembered. One entry per share, keyed by the mount's
    own URI, written from the single navigation funnel so it fills in whichever way the
    panel got there. Ten are kept, newest first, in the `recent-servers` GSetting, and both
    panels follow the setting's `changed` signal rather than rebuilding when the menu opens
    — otherwise the other panel's menu shows yesterday's list until someone opened it.
    Each row carries a button that forgets that server; nothing else ever prunes the list.
    That button is why a row is a **box of two buttons** rather than one — a button cannot
    hold another — and it is named after the server it would drop, because one unnamed "×"
    per row tells neither a screen reader nor a test which row it belongs to.
  - **On Google Drive a file has three names, and a path's last component is none the user
    knows.** `standard::name` — what paths are made of — is the object's id
    (`1AbC-dEfGhIj…`); `standard::display-name` is the title; `standard::copy-name` is what
    a copy elsewhere should be called (`<title>.<ext>`, or `<title> - <id>.<ext>` where the
    title is not unique — always so under "Shared with me"). Measured on a GOA-mounted
    Drive. The path keeps the id: titles need not be unique in a folder. So:
    - **the panel shows the display name** (`read_remote_entries`), and the icon goes by it
      too — an id has no extension. Dialogs that name a selected file (F2, F5, F8) take the
      name from the row, `FilePanel::get_selected_entries`: there is no reading it back
      without a round trip on the main thread. F2 in particular: offered the id, the user
      would write it into the title;
    - **a copy is named by `copy_plan::arrival_name`** — the copy name where the backend
      gives one; else the display name, but only for a name that is valid UTF-8 (Drive's
      two top folders have no copy name; a non-UTF-8 name's display name is
      "bad\u{FFFD}.txt (invalid encoding)"); else the name. No branch on the backend:
      locally GIO's copy name is the name itself. The conflict check uses the same
      function, or it would look for the conflict under another name;
    - **a native move keeps the id** (`move_ops::moved_name`): gvfs sees the source's own
      id as the destination's last component and leaves the title alone — measured by
      `gvfs_probe`, which moves by the listed name and then looks the title up in the
      target. Anything that goes through the engine — a copy within Drive included — is
      named by the copy name, because gvfs makes the last component of a new file's path
      its title;
    - **a path with a title in it is a "volatile" symbolic link.** A write builds
      `<folder>/<name>`, so every path the engine writes to is one, and gvfs describes it
      as a link to the id path with `standard::is-volatile` set. GIO says to treat the
      target as the real location, and `gfile::query` follows such a link whatever it was
      asked. Before that, `delete_tree` deleted a folder without emptying it ("directory
      not empty"), `is_dir` denied a folder that was there, and "Replace" on a folder
      merged — the app escaped most of it only because the panel's own paths are all ids;
    - **a Google document is left out of a copy** ("Docs", "Sheets" and the rest are
      `G_FILE_TYPE_SHORTCUT` to docs.google.com with no size; reading one fails with "not a
      regular file"). `CopyPlan::skipped` holds everything of `Kind::Other` — a FIFO, which
      used to hang the copy on `open`, included — by title, and F5 ends with a toast naming
      it. A move that skipped anything keeps its source: removing it would delete the
      document, which exists nowhere else;
    - **the path entry shows titles** (`remote::learn_titles`): every listing records the
      entries whose title differs from their name, which on sftp is none, and a jump
      straight into a Drive folder asks for the missing ancestors on the worker thread
      (`complete_titles`). The text is refreshed when the read finishes, unless the user
      has typed into the entry since. Drive itself does not always take it back — it
      resolves a title in a path under "My Drive" but not under "Shared with me" — so the
      panel does it: the text is read against the places on the way, whose real paths it
      knows (`location::Context::known`). Bookmarks without a name of their own ask for the
      title asynchronously;
    - **Drive lists only eventually.** gvfs caches a folder, and when that expires (about a
      minute) it fetches it again from Google, which can leave out what was created seconds
      before: in `gvfs_probe` the replaced folder was missing from one listing and back in
      the next, contents intact. A panel refresh at that moment shows the same gap. The
      probe polls (`eventually`) rather than trusting one listing.
  - **Nothing is unmounted**, as with archives. Disconnecting is the volume dropdown's
    existing eject button, which a share reaches for free (`can_unmount` is true, there is
    no volume, and the icon is already `folder-remote-symbolic`); only the wording changes.
  - **A share is listed through gvfs, not through the FUSE mount** (`read_remote_entries`
    in [directory.rs](src/file_panel/directory.rs)), and this is the one place where
    "a mount is just a path" is the wrong answer. `readdir` over FUSE returns names and no
    types, so `std::fs` `lstat`s every entry in turn and each of those is a round trip;
    asking gvfs enumerates the directory in one exchange, because SFTP's own readdir
    already carries the attributes. Measured on the three directories this was reported
    for — 2060 entries: **7.4 s → 0.12 s**; 1153: **3.8 s → 0.08 s**; 2359:
    **10.8 s → 0.71 s**. End to end in the panel, `/bin` went from seven seconds to 0.35.
    Two things make it safe: **following symlinks costs nothing** (81 ms either way on a
    directory of 1150 links — the server resolves them in the same batch), so a link to a
    folder is still a folder as the FUSE path showed it; and a link that does *not* resolve
    still comes back typed `SYMBOLIC_LINK`, which is what marks it broken. That is read off
    the type and not off `standard::is-symlink`, because the sftp backend leaves that flag
    unset when it follows. Local directories keep using `std::fs` — there are no round
    trips there, and that path is the one the broken-link tests cover.
- **These D-Bus calls are the one kind of I/O that does not go to the thread pool.**
  `g_dbus_connection_call` is already asynchronous and driven by the main loop, so its
  callback is `FnOnce` without `Send` and arrives on the main thread — which is what lets
  it touch widgets directly, with no `ThreadGuard`.
- **Five key controllers, not one**: the window's ([mod.rs](src/app/mod.rs), phase
  `Capture`, so it runs first) takes F2–F9, `Shift+F5`, `Shift+F6`, `Shift+F8` and
  `Ctrl+F3`–`Ctrl+F6` (sorting — matched ahead of the F-keys, which ignore modifiers, or
  Ctrl+F5 would copy), Delete and Shift+Delete (let through while typing: a text field's
  own), `Ctrl+H`,
  `Ctrl+L`/`Alt+D`, `Ctrl+Z`, `Ctrl+Shift+C` (let through while typing, like Ctrl+Z),
  `Alt+Enter`/`Ctrl+I`, `Ctrl+F`/`Alt+F7` (ahead of F7), Num+, Num− and Num* (let through
  while typing: the keypad's plus is a plus in a text field; the same keys elsewhere on
  the keyboard are the quick search's) and `Tab`; the quick search's
  ([quick_search.rs](src/file_panel/quick_search.rs), `Capture` on the list — the list
  view takes the arrows and Enter in the bubble phase, before a controller on the column
  view would see them) takes a character typed in the list, and while a search is on
  Backspace, ↑, ↓ and Escape; the marks' ([marks.rs](src/file_panel/marks.rs), `Capture`
  on the list too) takes Insert and Space (Space only while no name is being typed),
  Shift with the keys that move, Ctrl+A and Ctrl+Shift+A, and Ctrl with the keys that move
  — GTK's would move its focus without the cursor — and in Nautilus's way Insert alone; the
  panel's ([handlers.rs](src/file_panel/handlers.rs)) takes `Alt+←`/`Alt+→` for history,
  `/` or `~` typed in the list, which start a path (the quick search lets `/` through, and
  `~` too unless a name is under way), Escape that stops a search of the tree (after the
  quick search's, which ends the typing first), and the Menu key and Shift+F10 —
  there and not in the window's, since in the path entry Shift+F10 is the entry's own
  menu; the path entry's
  ([address.rs](src/file_panel/address.rs), `Capture` on the entry) takes Escape, and
  Tab, the arrows and Enter for the completion's list. The window's `match` ends in
  `Propagation::Proceed`, which is what lets the others' keys through it — and **Tab is
  let through while either path entry has the keyboard**: it completes there, and never
  switches panels from the middle of a path. A new hotkey goes into whichever owns the
  state it acts on.

  **A chord is matched with `ui::is_chord`, not by its keyval.** The keyval a controller
  hands over belongs to the layout in use, so with a Russian one active Ctrl+L arrives as
  Ctrl+Д and `gdk::Key::l` matches nothing. `gdk_key_event_matches` checks the physical key
  against every layout, as GTK's own shortcuts do. F-keys and Tab are the same on every
  layout and need none of this. `Ctrl+Shift+H` is in none of the three: it is the
  application's accelerator for `app.history`, which is also what puts it next to the item
  in the menu, and `is_chord(h, CONTROL)` lets it through, the match being exact —
  `test_ctrl_shift_h_opens_the_history_and_leaves_the_hidden_files_alone` holds it to that.

  **`Ctrl+Z` is *not* an accelerator, for the opposite reason**: it has to lose to a text
  field. An application accelerator is matched before the focused widget sees the key —
  measured: with `app.undo` bound to `<Control>z`, Ctrl+Z typed in the path entry undid the
  last file operation instead of the typing. So the window's controller takes it and lets
  it through while an `Editable` has the keyboard (`AppWindow::typing`), and the menu item
  only *shows* it, through the `accel` attribute in the markup.
- **What is typed into the path entry is read by one pure function**
  ([location.rs](src/location.rs), `interpret`), against a `Context` the panel fills in:
  where it stands, home, the URI schemes gvfs serves, and the *known places* — the folder
  it is in and every one above it, each with the text the entry would show for it. That
  last is what makes the entry's own text a valid input: a share is shown as its address,
  a folder inside an archive as `/home/u/backup.zip/inner`, a Drive folder by its title,
  and none of those is a path. Relative paths are relative to the panel (they used to be
  relative to the process, and went into the history so); `..` asks `remote::parent_of`,
  so it stops at the top of a share and leaves an archive for its folder, as the ".." row
  does; `~`, quotes and shell escapes from a pasted path, `[user@]host:/path` as sftp and
  `\\server\share` as smb. A scheme counts only if gvfs serves it or `://` follows —
  otherwise `example-server:/mnt` was an address with the scheme "example-server".

  **Where it leads is asked off the main thread** (`settle` in
  [address.rs](src/file_panel/address.rs), in `gio::spawn_blocking`): a folder is walked
  into, a file is shown in its folder with the cursor on it (`pending_focus`, picked up
  when the listing lands), and a path that runs into an archive mounts it and goes on.
  **While the question waits, the list's spinner says so**, after the moment a folder's
  reading waits too; Escape, or going elsewhere, lets it go. It used to say nothing: a
  folder on an `rclone mount` took five and a half minutes to answer a `stat` (measured,
  the remote listing the folder), and Enter on it — typed or a completion's row — looked
  ignored. Each
  typed navigation and every navigation at all bumps `address_generation`, so an answer
  that took its time does not pull the panel away from where the user has gone since. **A
  path that leads nowhere stays in the entry**, marked with the `error` style class, and a
  toast says why; Escape puts back where the panel stands. It used to be reset at once and
  in silence, so a typo looked like Enter being ignored.

  **Completion** ([completion.rs](src/file_panel/completion.rs)) splits the text at its
  last slash and reads the folder part through the same `interpret`, so it completes
  whatever Enter would go to — relative, `~`, an address on a mounted share. The folder is
  listed once, with `enumerate_children_future` (Gio's own pool locally, D-Bus on gvfs, so
  nothing of ours is held), and each keystroke within it only filters; a newer folder
  aborts the read's `JoinHandle`, which drops the GIO futures and cancels them. **An
  address that is not mounted is never listed** — mounting is what Enter does, not what a
  letter does. The list is a `Popover` parented to the entry by hand (unparented in the
  panel's `dispose`) with **`autohide` off and `can-focus` off**: an autohiding popover
  grabs the keyboard, and the keyboard has to stay with the entry the whole time, as it did
  with `GtkEntryCompletion`, which 4.10 deprecated. The rows are the remembered servers,
  the bookmarks, up to five places from the history (see below) and the folder's names, in
  that order; a place already on the list in another form, or where the panel stands, is
  left out.

  **The keys are Firefox's.** The arrows — and Tab, once there is nothing left to extend —
  walk the rows, and the entry shows the row they are on; typing on goes on from there.
  Past either end is back to what was typed. Enter on a row, or a click, goes there at
  once: a name or a bookmark by its path (a file is shown in its folder), a place from the
  history by its location, a server as the network menu goes to one. With no row picked,
  Enter is the entry's. The first Escape gives back what was typed and closes the list,
  the second leaves the entry. Tab still extends the name as far as every candidate
  agrees, or takes the only one.

  **The likeliest folder is written out as it is typed**, selected after the cursor, the
  way Firefox writes out an address: the child of the typed folder whose name begins so
  and under which the history's places weigh most (`Places::autofill_child`), up to its
  slash. Enter goes there, typing on replaces it, Tab, → or End take it, and Backspace takes
  it back — after which nothing is written out again until a letter is typed. That is
  told apart by `insert-text` and `delete-text` on the entry's *delegate*, the `GtkText`
  inside it, which is what emits them. Only for a folder the listing has (the history may
  remember one that has gone, and a share that is not mounted has no listing), and never
  when what is typed is a whole name already: `/data/proj` does not become
  `/data/proj-old/`. The rows stay those of what was typed, held in `Completion::typed`.

  The listing also marks the text `error` while it is typed, when the folder is not
  there or nothing in it or in the history fits what follows — and *only* then: a share
  that is not mounted says nothing about the text. Text the panel puts in itself goes
  through `set_address_text` or `put_text_quietly`, which complete nothing. What completion
  inserts is remembered with its real path (`completion_picks`), which joins the known
  places: on Drive the inserted text is titles. A row is an icon, the name with what was
  typed in bold (Pango markup; a place found by words is bold where they matched, not
  wherever the letters occur) and, dimmed after a dash, where it is. The list is as wide
  as the field and lined up under it: `compute_bounds`, because `width()` is the text area
  alone, short of the field by its padding and border. The rows need `navigation-sidebar`,
  or a picked one looks like the rest.

  **The history of visited folders** ([places.rs](src/places.rs)) is what the rows and the
  written-out folder come from, and what the history window lists. A place is remembered
  by `location` — what `interpret` takes back: a local path, a share's real URI (on Drive
  made of ids), a folder inside an archive as the entry shows it — and by `title`, the
  entry's text for it, which is what is searched. A visit is a navigation whose read
  *succeeded*: recorded in the read's completion when it had somewhere to revert to, so a
  path that would not open, a refresh and the first read at startup are not visits. Ranked
  by Firefox's frecency — the last ten visits weighted by age (100 within four days, down
  to 10 past ninety), scaled to the number of visits ever — so old visits fade by
  themselves and nothing ages the list; at most a thousand places are kept, and the one
  that goes is the lowest. Words typed with no slash are matched as zoxide does, in order
  along the path and the last one in the folder's own name: Firefox's "anywhere" suits
  pages, but a path holds every folder above it, and `home` would match everything. The
  file is `$XDG_STATE_HOME/grustyfm/history`, GVariant's text form (`a(ssuax)` behind a
  version), written two seconds after a change and at exit (`app.connect_shutdown`); a full
  one reads in 6 ms. A broken one is a warning and an empty history. Held in a
  `thread_local!` — everything that touches it runs on the main thread — and **read once,
  at the application's startup** (`connect_startup` in [main.rs](src/main.rs)), with the
  journal and the searches: they are the process's, and every window shares them. Read
  for each window, a second one put the files over what the process held — this session's
  operations, which Ctrl+Z walks back, whatever had not been written yet — and numbered
  operations afresh, so an old toast's "Undo" could undo another
  (`test_another_window_keeps_what_ctrl_z_undoes`, `App.open_another_window`). **`save-history`
  off means no history anywhere**: turning it off erases the file and the memory, a file
  found at startup with it off is erased too, and nothing is recorded until it is on.

  **The journal of file operations** ([journal.rs](src/journal.rs)) records what F5, F6,
  F8, F2 and F7 did, and the links made from the menu, where each already knows how it
  ended: the copy's completion, the end of the move's walk (`report_move_result`, which
  sees the whole of it), the deletion's, F2's and F7's success — their failures keep the
  dialog up to try again, so they are not operations — and the links' pass on the pool,
  and putting back from the wastebasket (`restore`). An operation keeps what was picked, the top level only: per item where it
  was and where it is (paths as bytes — they need not be UTF-8 — written as GVariant
  bytestrings, `b'…'`, which carry a NUL that reading strips), the titles as the panel
  showed them, how many were asked for against how many were done ("3 of 5"), how it ended
  and whether it was undone. A copy marks each item **`fresh`** when nothing stood at its
  destination before — asked on the worker before anything is displaced, since a folder
  being replaced is moved aside first — and a move marks one it poured into a folder that
  was there **`merged`**. The two share the item's one flag in the file, a copy's and a
  move's, rather than making a new version of it: a build that cannot read the file starts
  the journal afresh and loses every operation at its next write, and an installed build
  older than the one being tried reads the same file. The last 500 are kept, in
  `$XDG_STATE_HOME/grustyfm/operations`, under the same `save-history`; the writing behind
  both files is [state_file.rs](src/state_file.rs). **This session's operations are kept
  for undoing whatever the setting says**: with it off, or after the history is cleared,
  they stay in memory, *hidden* — not shown, not written — and go at exit.

  **Undoing** ([undo.rs](src/app/undo.rs)) runs each mechanism backwards, after checking
  the disk, because an old operation may find it changed: a rename renames back unless the
  new name is gone or the old one taken — on Google Drive, where F2 changes the title and
  leaves the path of ids as it was, the title goes back, while the file still bears the one
  it was given; a new folder is deleted only while it is a folder
  and empty (`NotEmpty` is the refusal; `g_file_delete` takes a file as readily, and took
  one that had come to stand under the folder's name since, for good); a move goes back
  through the move itself (`move_each`), with its questions and its progress, each item
  into the folder it came from and under the name it had there (`arrival_back`) — a
  search's results and the recent files hold many folders, and everything used to go
  into the first one's, only what had come from there; an F6 to a new name came back under
  that name. Not on Google Drive, whose paths end in ids (`remote::names_by_id`), which are
  no name to give back. **What a move merged into a folder that was there stays**: taken
  back whole, that folder took what it held before with it — a folder merged from a stick
  into Documents went back to the stick with all of Documents. A toast says it stays, and a
  move that only merged cannot be undone, as a copy that merged cannot. A copy loses only
  its `fresh` items — into the wastebasket, or on a server for good after asking — since
  taking away a copy that
  replaced or merged into something takes that too; a deletion into the wastebasket is put
  back by [trash.rs](src/trash.rs), which reads `info/*.trashinfo` in the home trash and the
  filesystem's own (`.Trash/$uid`, `.Trash-$uid`) and takes the latest entry of that path
  deleted while the operation ran (`began`..`at`, a second either side); a permanent
  deletion cannot be undone, and says so; a symbolic link is deleted while it is still a
  link, and a hard link only while it is still a second name of its file
  (`gfile::same_file`) — with the file deleted or replaced since, the link may be all that
  is left of the data, and it stays; what was put back from the wastebasket goes into it
  again (`g_file_trash`). What a copy or a move *replaced* is gone for
  good, as after Nautilus's undo. The undoing is not journalled itself: the move and the
  deletion take a `Journalled::UndoOf(id)` and mark the operation undone (in part, where
  only part could be) instead of recording a new one. **Ctrl+Z walks this session's
  operations back**, one per press, and stops at one it cannot undo rather than reaching
  past it; an operation from before is undone by its button in the history window, and a
  deletion's or a move's toast has one too (`app.undo-operation`). One undo runs at a time
  (`journal::begin_undo`).

  **The history window is one timeline** ([history_window.rs](src/app/history_window.rs)):
  every visit the history keeps (ten per folder) and every operation shown, the latest
  first, under a heading per day. **The heading is a row of its own** — not activatable,
  not selectable — and not a section header: with `GtkSortListModel`'s section sorter and a
  header factory, GTK 4.14 keeps the first *item* at the top edge, the first heading above
  it out of sight (63 px, measured), and scrolling back to 0 is undone at the next layout.
  A visit opens its folder; an operation shows where it left things, with the cursor on the
  first (`FilePanel::show_item`). Undoing from the window closes it first: a move back may
  ask questions over the main window, and a modal window would stand in their way.

  **Breadcrumbs** ([breadcrumbs.rs](src/file_panel/breadcrumbs.rs)) are on by default, as
  in Nautilus, and a switch in the preferences turns them off (`path-breadcrumbs`): the
  text path, which a two-panel file manager has always shown. Nothing flashes at the start
  either way: the panels are set up in `AppWindow::new`, before the window is shown. Entry and buttons are two pages of one
  `GtkStack`, the entry first so it is what shows before the setting is read; the line of a
  search's results is the third, shown over both while the list holds them
  (`show_resting_page` picks among the three). Ctrl+L,
  Alt+D, `/` or `~` in the list and a click beside the buttons bring the entry forward
  (`focus_address`); Escape, a navigation, or the focus going *elsewhere in the window* put
  the buttons back — not the window losing focus, since what was typed is still wanted.
  The places are `remote::crumbs`, a pure function with the three readings `display` has:
  a share begins at its server — the icon the volumes dropdown gives it and the name the
  network menu gives it (`example-server`, `someone@example.com`), the address being the tooltip;
  the address itself took half the row to repeat what the dropdown above it said — an
  archive is its folder then its file (standing for its top) then what is inside, a Drive
  folder is its title. Going up to a place already on
  the row keeps the ones below it, as Nautilus does; the one the panel stands at is told
  apart by its weight. **It is drawn as a line of text, in a field like the entry's**
  (`install_path_bar_css`, the `path-bar` class): the theme's buttons are bold, padded for
  a toolbar and filled when not `flat`, and with them the row fell apart — a bold "/" root
  that read as a separator, wide gaps, a grey slab for the current folder, and a bare row
  that jumped to a field on Ctrl+L. Now the field is libadwaita's own entry background,
  the root is a drive icon (still named "/" over AT-SPI), the buttons are flat, narrow and
  in the text's weight, and the current one is bold. A middle click opens a place in
  the other panel (the window wires `set_on_open_in_other_panel_callback`), a right click
  offers that and copying the path. **The row scrolls itself to the current button from a
  tick callback**, not from the adjustment's `changed`: that is emitted while the viewport
  is being allocated, before the buttons inside it are, and measured, the last folder was
  left cut off.
- **The bookmarks are GTK's file** ([bookmarks.rs](src/file_panel/bookmarks.rs)),
  `gtk-3.0/bookmarks` as Nautilus writes it, after the XDG folders there are — and watched
  (`GFileMonitor`), so that one added elsewhere shows at once; it was read at startup only.
  A bookmark whose address has no path, a share not mounted, is shown and mounted when
  picked, as typing the address does; it used to be left out without a word. A pick goes as
  a typed path goes (`go_to`): asked off the main thread, and one that leads nowhere says so
  in a toast — a bookmark on a folder gone did nothing at all. The path entry offers them
  by name, an address as its location (`bookmark_matches`).
- **The volumes dropdown is driven by its popup list's activation, not by its
  selection** ([volumes.rs](src/file_panel/volumes.rs)). A pick that lands on the row
  already selected changes no selection and emits no `notify::selected-item`, so picking
  "Home folder" did nothing from anywhere inside home: that row is selected from startup
  and the selection never follows the panel. `GtkDropDown` does not expose its list, so
  it is found by walking the widget tree — the popup is a `GtkPopover` child of the
  dropdown and the list is the only `GtkListView` under it (`gtkdropdown.ui`) — and that
  list is `single-click-activate`, so it reports every pick, the repeated one included.
  Should a future GTK build the dropdown differently, the walk finds nothing and the
  selection is listened to instead: the failure mode is the old behaviour, not none.
  The `updating_dropdown` flag guards that fallback only — activation is never emitted
  by `set_selected`.
- **The standard places are Nautilus's, in its order**: Recent, Home, Desktop, Wastebasket,
  Filesystem root (`standard_places`, pure). The desktop only where it is a folder of its
  own — with none set up, GLib names the home itself — and it is an ordinary folder; the
  recent files lead to no folder (`Standard::Recent`, `FilePanel::show_recent`); the
  wastebasket to its top, [`trash::root`](src/trash.rs).
- **The selection is a function of where the panel stands** (`sync_volume_selection`,
  called from every navigation and from the rebuild of the list): the volume whose root
  is the **longest** prefix of the current path, because the roots nest and the shortest
  match would name `/` for everything — except that a path in the wastebasket is the
  wastebasket whatever disk its trash is on, and the recent files are the recent files. Nothing else sets it — it used to be set by a pick
  and by nothing else, so the button named a volume the panel had long since left. Two
  details: the match is on the path as *displayed*, so inside an archive it names the
  volume the archive file lives on rather than `/` (the gvfs mount point is under `/run`
  and `is_system_mount` keeps it out of the list); and a path that matches nothing leaves
  the dropdown alone rather than blanking it — an absolute path always matches at least
  the filesystem root, so that case is the panel before it has been pointed anywhere,
  and GTK renders an empty selection as a literal "(None)". The choice itself is a pure
  function over the roots, hence unit-tested without a display.
- **The line between the standard places and the drives is a section header**, not a
  separator packed into a row: a row's background covers everything the row holds, so a
  separator inside it was highlighted along with the row — and wrapping the row in a box
  to hold one also pushed its text a couple of pixels up, because a vertical box hands a
  child its natural height and packs it at the top. Sections need a section model, which
  a `GListStore` is not, so the dropdown is handed a `GtkSortListModel` whose section
  sorter is its main sorter too (sections have to be contiguous runs; the sort is stable,
  so the order within each stays the one `collect_volumes` built). The header factory
  draws the line for every section but the first. That this reaches the popup at all
  rests on `GtkFilterListModel` and `GtkSingleSelection` — what `GtkDropDown` wraps a
  model in — both implementing `GtkSectionModel`, checked in GTK's sources. Positions
  handed to `set_selected` index that sectioned model, which is why `dropdown_items()`
  reads it and not the store. One of the **four CSS providers in the application** belongs
  to this (`install_dropdown_css`, matched by the `volumes-dropdown` style class the markup puts on
  the widget), and both rules in it are the same lesson — the theme sizes a widget for
  what it usually holds, and these hold something smaller. The header is sized for text
  (a letter above a group of names), so its `min-height` and padding showed as a gap above
  the first row and a hole under the last standard place; the spacing around the line is
  the separator's own margins instead. The eject button is sized as a button, taller than
  a row of an icon and a label, so a row grew by ~8px the moment its volume was mounted
  and the button appeared; its height is now its icon's. Measured: `min-height: 20px`
  still stretched the row, 24px more so. Width costs no height, so the button is kept
  wide enough to hit.
- **UI state**: `RefCell`/`Cell` fields on the `imp` struct
- **Thread safety**: `Arc<AtomicU64>`, `Arc<AtomicBool>` for copy progress across threads
- **File operations**: a copy, a move, the MD5 pass and a deletion past the wastebasket on a thread of their own (`thread_pool::spawn_own`); the short ones — a listing, the links from the menu — in the shared pool (`thread_pool::spawn`). Results come back through `glib::idle_add_once()` — i.e. completion callbacks run on the main thread
- **Panel refresh**: happens in those completion callbacks, when the folder's watch
  reports a change (see below), and by hand — never on a timer. By hand is each panel's
  button between the history's and the path, and Ctrl+R (Total Commander's, Double
  Commander's and Nautilus's: F5 is copying), as well as Enter on the path the panel
  stands at and a click on its own crumb; all of them are `FilePanel::refresh`, which over
  a search's results reads again the folders of what was found. On a server it is the only
  way to see what others changed: nothing there is watched. The button takes no focus, so
  the keyboard stays in the list. A refresh while a navigation is still being read — a slow
  server — calls that read off and takes over where it would go back to should the folder
  not open (`reading_reverts_to`); it used to leave the panel standing on a path that was
  not there. Callbacks must be `Send`, so non-`Send` state (`FilePanel`, `gtk::Window`) is passed through `glib::thread_guard::ThreadGuard` — which also **panics if dropped on another thread**, so every path that takes one must reach the main thread
- **Sequencing**: a move asks all its questions first, on the main thread, and then carries out the whole list on its operation's thread (`ask_about_moves`, `carry_out_moves` in `move_ops.rs`); there is no chain of completion callbacks any more
- **Copy buffer**: 1 MB
- **One plan, one walk**: [copy_plan.rs](src/copy_plan.rs) walks the source tree once
  and produces a `CopyPlan` — directories (empty ones included), symbolic links and
  files, parents before their contents. That single list feeds the progress dialog, the
  executor and the MD5 pass. There used to be three walks with three different ideas of
  what counts, and the one that drove the copy held *files only*: empty directories and
  links were silently dropped while the operation reported success. Anything that needs
  to know what a copy will do asks the plan.
- **No walk over a tree is a call for each folder**: the plan's (`add_to_plan`), the one
  deletions share (`gfile::contents_first`, behind `delete_tree` and Shift+F8), the folder's
  size, the permissions given to contents and the count of what a move left are loops over
  a stack of their own, in the order the recursion had. A tree some thousands of folders
  deep overflowed the thread's stack, which aborts the application. The tests walk fifteen
  hundred levels on a thread of 256 KB (`utils::deep`); deleting them is not tested so,
  because gvfs's metadata module, which GIO calls on every deletion, recurses over the
  path's parts itself (some 200 bytes a part, more than 256 KB there) and answers over the
  bus — sixteen seconds for those fifteen hundred.
- **Every file operation goes through GIO** ([gfile.rs](src/gfile.rs)): the plan's walk,
  copying, moving, F2, F7, F8, F3 and the MD5 pass. Paths stay `PathBuf`s, and
  `gio::File::for_path` decides where each call goes — a `GLocalFile` for a local path, a
  `GDaemonFile` (`sftp://…`, `mtp://…`) for one under `$XDG_RUNTIME_DIR/gvfs`, which talks to
  the backend directly. So there is **one** code path and no "local or remote" branch above
  that module. (Listing a directory is the exception on purpose: gvfs is listed through
  GIO already, and local listing stays on `std::fs`, see below.)

  Going through the FUSE mount instead was wrong per backend, measured on a phone with gvfs
  1.54.4 — and read in its sources:
  - **mtp**: a FUSE `rename` is `g_file_move` in gvfsd-fuse, which libmtp refuses within one
    folder ("could not move object", EIO), so every copy that wrote aside and renamed into
    place failed. `g_file_set_display_name` renames the same file in 0.08 s.
  - **gphoto2**: a FUSE `write` only `memcpy`s into the daemon's memory (the whole file);
    the upload happened in the `rename`, which then downloaded the file and uploaded it
    again — 1.4 s for 20 MB against 0.66 s for `g_file_copy`.
  - gvfsd-fuse implements neither `fsync` nor `flush`, and a file reaches its backend's
    `close` only on FUSE `RELEASE`, which the kernel sends after `close(2)` has returned.
  - `st_dev` is one number for every gvfs mount (they share a FUSE filesystem), so a share
    and a phone looked like one volume. `gfile::same_filesystem` compares `id::filesystem`
    instead: `l<dev>` locally, the mount (`sftp:host=…`) on gvfs.

  What the engine does on that phone now, 8 MB through `execute_copy_plan` and the rest of
  `gfile` (`gvfs_probe`, see Testing): **mtp** — copy 2.9 s cold and 0.32 s warm, rename
  0.06 s, move into a subfolder 0.23 s natively, recursive delete 0.21 s. **gphoto2** —
  copy 0.48 s, rename 0.32 s (the backend downloads and re-uploads, its own doing), delete
  0.52 s, and a move into a subfolder answered `NotSupported`, which is exactly what
  `falls_back_to_copying` is for.

  Rules that follow. **A rename within a folder is `set_display_name`** (`gfile::rename_to`
  for our own aside names, F2, `DisplacedDirs`), never a move. **A cancellation reaches
  GIO**: the reporter carries a `gio::Cancellable`, cancelled by Cancel and by the window's
  X, so a call stuck in a backend is interrupted too; `io_ctx` turns GIO's `Cancelled` into
  `FmError::Cancelled`. `gfile::to_io` must **not** map it to `ErrorKind::Interrupted` —
  `read_full` retries that as EINTR, and a cancelled copy then never stopped (it hung a unit
  test before it could hang the app). Unit tests run with no session bus (`env -u
  DBUS_SESSION_BUS_ADDRESS cargo test`): GIO needs none for local files.
- **Every entry is classified without following links**, top-level selections included
  (`gfile::query(path, false, …)`). `is_dir()`/`is_file()` resolve the link, which is why a
  link the user picked directly ignored the chosen `SymlinkMode` and was copied as a plain
  file.
- **A file is written with `g_file_replace`** (`Destination` in
  [copy_manager.rs](src/copy_manager.rs), flags `PRIVATE | REPLACE_DESTINATION`). What that
  does with a file already there is the backend's business and exactly what is wanted:
  locally the content goes to `.goutputstream-XXXXXX` and replaces the old file only on
  `close`, so a cancelled or failed copy leaves the previous version as it was; and
  `REPLACE_DESTINATION` replaces a link rather than writing through it (without it GIO
  opens what the link points at — checked). A **new** file is written under its own name
  from the first byte, so `Destination`'s `Drop` deletes it on every way out but success —
  **and only a file made with `g_file_create` counts as new**, asked where the look
  (`gfile::absent`: the backend's `NotFound`, not any failed look) found nothing. It used
  to be `!exists()`, and a look that failed — a server timing out, a `stat` refused — made
  the file there "new": written over, then deleted when the copy failed. `created` in
  `copy_async` (what counts as merged into, and `fresh` in the journal) asks `absent` too.
  **The stream must be closed, never dropped, on a failure**: its finalizer would close it
  normally and complete the replacement with the partial content. `Drop` closes it with an
  already-cancelled `Cancellable`, and GIO then discards the temporary file (checked;
  `a_replacement_cancelled_halfway_keeps_the_old_content` is the test). The file is 0600
  until complete; its permissions are set after `close`, not fatally. Directory modes come
  last, deepest first: a `0555` directory applied on the way down would refuse its own
  contents. There used to be a temporary file of our own and a `rename` into place — the
  mtp failure above.

  **The permissions are `cp`'s for a copy and `mv`'s for a move** (`modes::carried`, told
  which by `Carry`). A copy — F5, Shift+F5, a drop — takes the source's reading, writing
  and running less the umask, and never set-user-id, set-group-id or sticky: they were
  carried over, so a program of the user's copied into an administrator's place ran as
  root, and a user whose umask keeps their files to themselves got copies anyone could
  read (`gio copy` keeps all of it — measured, 4755 stays 4755 — `cp` gives 755). A move
  that copies (`execute_copy_part`) keeps the permissions as they were, the special bits
  only while the copy has the source's owner and group — asked of the copy only where a
  source has them; `mv` and `cp -p` drop them where they cannot keep the owner, and a copy
  here is the owner's who makes it, root's in an administrator's place. A source whose
  place keeps no permissions (a phone, WebDAV) gives a new file's and a new folder's,
  `0666` and `0777` less the umask; such a copy used to stay at its 0600. **Only a folder
  the copy made is given permissions** (`make_directory` says whether it made it): one
  merged into keeps its own, as `cp` and Nautilus leave it — a folder of 0700 merged with
  one of 0755 used to be opened to everyone. And a folder a copy makes keeps the
  set-group-id bit the kernel gave it inside a folder that has one, so that a group's
  shared folder stays one; a `chmod` to the source's permissions took it away. The umask is
  read once from `/proc/self/status` (`modes::umask`): `umask(2)` tells it only by setting
  it, under every other thread's feet.
- **The window names the call the copy is stuck in** (`Wait` in
  [progress_dialog.rs](src/progress_dialog.rs)). `copy_file_buffered` announces each
  `read`, `write` and `close` — and, written past the cache, the `fsync` before the
  `close` — and the speed line shows "Writing cached data to the disk... 0:12" once one has
  blocked for over a second. A `write` that blocks mid-copy is the kernel throttling once
  its dirty-page limit is reached; `close` is announced because on gphoto2 it is the whole
  upload.

  **Through the cache a copy waits for no disk**, as `cp` and Nautilus wait for none: it is
  done once the kernel holds its data, and ejecting a stick waits for the rest. There used
  to be an `fsync` at the end of every file, and a thousand small files onto a stick took
  many times as long as `cp`'s (on this machine's NVMe, a thousand files of 4 KB: 0.01 s
  without, 1.19 s with — on a stick each one writes the FAT besides). A file replaced is
  safe all the same: `g_file_replace` syncs the new content itself before its rename over
  the old (strace, GLib 2.88; a file it creates, it does not), and a move across disks
  removes its source as `mv` does. **Done meaning on the disk is the copy dialog's "Write
  directly to the disk"**, below, which keeps the `fsync` at the end of every file
  (`Destination::waits_for_the_disk`).
- **"Write directly to the disk" in the copy dialog is `O_DIRECT`** (`WriteMode` in
  [copy_manager.rs](src/copy_manager.rs)), not a periodic `fsync`: the cache is left alone
  rather than flushed on a timer. It is set with `fcntl` on the descriptor under the GIO
  stream (`FileDescriptorBased`), so it applies to **local** destinations only — a gvfs
  stream has no descriptor. The buffer is aligned to 4096 (`AlignedBuffer`) and every block
  is read in full (`read_full`), because an unaligned write under `O_DIRECT` is refused with
  `EINVAL` and a network source returns short reads mid-file; the last, short block of a
  file is written after `fcntl` clears the flag. Where the filesystem refuses it (tmpfs
  before Linux 6.6) each block is followed by an `fdatasync` — `O_DSYNC` cannot be turned
  on through `fcntl`. Slower, still honest (exFAT stick, measured: 44.8 MB/s direct,
  30.6 MB/s dsync). That fallback is **not** exercised by anything here: ext4, exFAT and a
  7.0 kernel's tmpfs all accept `O_DIRECT`. A move that copies writes as the F6 dialog
  says (`start_moving`'s `write_mode`); one that asks nothing, through the cache.

  **On FUSE tools other than gvfs the switch reaches only as far as the daemon**, measured
  on a local-backend `rclone mount` with the user's own flags
  (`--vfs-cache-mode=full --write-back-cache`): cached writes pile up in the kernel, and the
  copy is done before they have reached rclone; direct writes skip that and run at the speed
  of rclone's cache directory (2.6 GB/s on the test machine). Either way the copy ends with the
  data in rclone's local VFS cache, and the upload starts only after close,
  `--vfs-write-back` (5 s) later. Nothing in a `write`/`fsync` can see it. For GIO an rclone
  mount is an ordinary local path.

  **On gvfs the switch is greyed out** (`remote::writes_bypass_the_cache_anyway`) — servers,
  and mtp, afc and gphoto2 devices: there is no page cache between us and the backend, and
  no descriptor to set a flag on. What the backend does with the data is its own affair:
  sftp, mtp and afc write through per call, gphoto2 buffers the whole file and uploads it on
  `close`.
- **Replacing a folder moves it aside, it does not delete it** (`DisplacedDirs`). The
  copy that follows can still be cancelled, and deleting first would leave neither the
  old folder nor a complete new one. `Drop` puts it back; only success removes it. Both
  renames stay in the folder (`gfile::rename_to`), which is what makes this work on a phone.
  A rename aside that says it failed is believed only once the disk agrees: a folder gone
  from its place and found under the aside name is put back with the rest, and with the
  folder still in its place nothing is touched (`DisplacedDirs::displace_with`). **Putting
  back is two renames before any deletion**: what the stopped copy made goes out of the way
  under a name of ours, the old folder back, and only then is the unfinished copy deleted —
  deleted first, as it used to be, it held the old folder hidden for as long as that took.
  What could not be put back or deleted goes into `left_aside` (`CopyOutcome`, `MoveRun`)
  and is said, with the name it is under: a toast after an operation that went through, and
  otherwise the operation fails with it for its reason. It used to go to the log alone.
  "Merge" and "Replace" are separate answers in the conflict dialog, and **both are
  offered for a move as well as for a copy**. How one move is carried out is a pure
  function over a snapshot of the disk (`choose_move_mechanism` in
  [move_ops.rs](src/app/move_ops.rs)), so the whole table is a unit test:
  - nothing at the destination, or a file over a file, on one filesystem → a native move
    (`gfile::move_to`, `g_file_move` with `NO_FALLBACK_FOR_MOVE`);
  - **replacing** a folder on one filesystem → `copy_manager::rename_over`, which
    displaces the old one first, because a move refuses a destination directory that
    is not empty. That refusal used to surface as "Nothing was moved" and no reason;
  - **merging**, anywhere, and anything across filesystems → the copy engine, then
    `remove_moved_items`.

  A native move the backend refuses falls back to the copy engine
  (`falls_back_to_copying`): on `NotSupported` anywhere, and on a plain `Failed` off the
  local disk — that is how libmtp says it cannot move an object. `rename_over` has put back
  whatever it displaced by then, so the copy starts from the state the move found.

  So merging a folder on one filesystem is **not instant**: a move can replace a
  directory but it cannot pour into one. It costs a full read and write, shows a progress
  dialog, and loses what a move keeps for free — mtimes and ownership are not carried
  over, hard links become separate files, sparse files are filled in, and the operation can
  fail or be cancelled halfway. Replacing stays instant and keeps all of it. Avoiding this
  would take a recursive per-entry move walk, which is a second engine with its own
  conflict policy, progress and undo.

  Mismatched kinds — a folder onto a file or a link, a file onto a folder — are refused
  before the question is asked, **for a copy as for a move** (`KindClash` in
  [copy_ops.rs](src/app/copy_ops.rs)), with a sentence that names a way out, all of them
  in one window when the walk is over. A move answers ENOTDIR and EISDIR there, and
  neither answer in the dialog describes anything that could happen; a copy did worse: its
  dialog called the folder a file, and "Replace" moved the whole folder aside and deleted
  it once the one file had arrived. The engine holds to it too: only a folder that the plan
  puts a folder in place of is ever displaced (`displaceable`). **"Replace all" answers for
  one kind**, the one it was pressed on — "Replace all files", "Replace all folders"
  (`ReplaceAll`): pressed on a file, it used to take later folders away with no question.
- **A move never rolls back the copy.** If the source cannot be removed after a
  successful copy, the copy stays and the user is told. Deleting a tree is not atomic —
  it can empty a directory and still fail to unlink it — so deleting the destination on
  that path destroyed the last surviving copy of the data. The decision is a free
  function (`remove_moved_items`) precisely so the awkward cases are unit tests. **It
  takes away only what the copy took**: each file and link of the plan while it is still
  what the plan found (size and time; a link still a link), then each folder of the plan,
  deepest first, once empty. It used to delete the whole source tree — with it what a
  merge kept, what changed or turned up while the copy ran, and the special files and
  online documents the plan leaves out, none of which existed anywhere else. What stays is
  counted and said in a toast; the move counts as done.
- **A merge asks once about what is there already**
  ([merge_question.rs](src/app/merge_question.rs), [merge.rs](src/merge.rs)). "Merge" used
  to overwrite every file of the same name inside the folder, in silence — an older copy of
  a project merged in from a stick took the newer edits away. Once the conflict dialog has
  its answers, the folders merged into are looked at off the main thread (`merge::look`:
  one query per item of the plan inside them, no link followed), a toast with "Cancel"
  saying so after half a second; with nothing there already nothing is asked. Otherwise
  one `AdwAlertDialog` lists the files (the shared `ui::short_list`, each row saying which
  of the two is newer) and takes "Keep" (the default), "Replace older", "Replace all" or
  "Cancel" — the last, and closing it, calls the whole operation off. The answer
  (`ExistingFiles`, in `CopyOptions`) is applied on the operation's thread as it starts
  (`merge::settle`), so a file that turned up in between is kept too: what it keeps leaves
  the plan, and so the bar, the journal and the MD5 pass; a folder of the merge where a
  file or a link is, and a file where a folder is, leave it with everything under them, and
  are named at the end in one window. **A link in the way is never walked into** — a
  folder merged onto a link to a folder used to pour into wherever it led — and the engine
  holds to that whatever settled the plan (`make_directory`: a directory of the plan takes
  only a real one in its place).
- **An operation is told how it ended** (`OperationOutcome`, `operations::end`), rather
  than inferring it from `copied >= total`. That guess left a cancelled or failed
  operation with a window that never closed and a timer that ran for the life of the
  process. A completed one leaves the list, and its detailed window closes itself; a
  failed one stays in the list with its reason, and its window turns its button into
  "Close". The window has no fixed height: it takes the height of its contents.
- **The detailed window holds no file list at all.** It shows overall progress, the file
  in flight with its own bar, and "File N of M". There used to be a row per file — three
  widgets — built into a plain `GtkBox`, which virtualizes nothing, and walked in full by
  the 100 ms refresh: ten thousand files meant thirty thousand widgets built on the main
  thread and then touched ten times a second, freezing the window at exactly the moment
  the tree walk had been moved off the main thread to keep it responsive.

  What the worker publishes through the reporter is the byte total, the file count, the
  current file and its size — all plain `Arc<Atomic*>`. Two consequences worth knowing:
  `get_reporter()` has **no ordering constraint** any more (it used to snapshot the rows'
  counters, so it had to be called after they existed), and `copy_async` is therefore two
  hops rather than three — the middle one existed only to build those rows on the main
  thread. The tree walk is still off the main thread, because `copy_async` builds the plan
  on the operation's thread.
- **File operations run in the background** ([operations.rs](src/operations.rs),
  [operations_view.rs](src/app/operations_view.rs)): a copy, a move, the MD5 pass after
  a copy and a deletion past the wastebasket — F5, F6, a drop, an undo's move back,
  Shift+F8, the wastebasket emptied — go into a queue, one for the application
  (a `thread_local!`: `activate` may build a second window), and a button in the header
  bar shows them: a ring of how far they are together, opening a list with a row per
  operation — its bar, what it is doing, Pause, Cancel, "Details" (which brings it back in
  front, in its window) and, while it waits, "Start now". Nautilus's operations button,
  with a queue and a pause. What it rests on:
  - **The background is a choice, and not the default.** `copy-in-background` and
    `move-in-background` (off; "Copying and moving" in the preferences) are what F5's and
    F6's dialogs start their switch from — folded with the other options, and for that
    one transfer only — and what a transfer without the dialog takes (Shift+F5, a drop,
    an undo; `AppWindow::transfer_options`). Not in the background, an operation still
    runs on its thread and in the queue; its window comes up in front, modal, as the
    progress window always did (`present_in_front`) — half a second in, so that a rename
    flashes nothing — with "Copy in the Background" to send it there and "Start now"
    while it waits for its disk. **An operation is in the background with no window, or
    in front with this one, and nothing in between**: "Details" brings it back to the very
    same window, modal, with the button and the question on its X. It used to open a view
    instead — not modal, with neither — and the one operation's window behaved two ways
    (reported, with the two side by side).
  - **A deletion past the wastebasket is a row and nothing more**
    ([deletion.rs](src/deletion.rs)): always in the background, with no window and so no
    "Details" — no file is in flight worth one. It walks first ("Preparing..."), then
    counts by the entry, not the byte — "Deleted 1200 of 3401 · About 0:12 left" — since a
    file of gigabytes goes as fast as one of a few bytes (`Operation::units`); the ring and
    the dock go by bytes while anything is copied or moved, and by entries while only
    deletions run (`combined`). It writes no data and takes no turn (`Footprint::Delete`).
    An item whose walk fails is left whole and named, rather than deleted as far as it
    could be read; stopped, it says in a toast how far it got — what went is gone.
  - **The queue goes by disks.** Two copies onto one stick or one spinning disk take
    longer side by side than one after the other. An operation names the disks it reads
    and writes (`Footprint`), worked out off the main thread, and starts once none is
    busy — or wanted by one queued before it, or a later one would overtake it
    (`startable`, pure). A disk is the whole device behind a filesystem (`disk_of`: sysfs
    leads a partition to its disk, a dm-crypt or LVM volume on one device to what is under
    it), or the filesystem itself where there is no device — a gvfs mount, tmpfs. A move
    that only renames writes no data and takes no turn.
  - **The questions come first.** A copy always asked about names taken before it began; a
    move used to ask item by item as it went, which in the background would have put a
    question up in the middle of whatever the user had gone on to do. Now it asks them all,
    then plans what it copies — one bar for the whole move — then moves on its thread.
  - **The button never opens by itself**, and comes up only once something has been going
    for half a second — an instant rename does not flash it; it shows a tick for three
    seconds after the last, and a warning while a failure is in the list. Closed, the list
    gives the keyboard back to the panel, not to its button: found by a GUI test, which
    pressed Escape and then had nowhere to type. A failure also says so in a toast whose
    button opens the list. The rows are built again only when the operations or the
    buttons a row needs change (`row_kind`); an operation merely starting changes neither,
    and rows rebuilt under an open list took the keyboard out of it.
  - **The last window asks before it closes** while anything is unfinished: "Stop and
    Close" cancels everything and closes once each has cleaned up what it was writing —
    a tick at a time, decided by `stopping` in
    [operations_view.rs](src/app/operations_view.rs). Still stopping after five seconds, it
    asks: "Wait" (the default) or "Close Anyway". A copy waiting on a flush to a stick, or
    on a server, cannot be interrupted, and the window used to close after five seconds
    whatever was left — a folder being replaced hidden under a name of ours. One that
    failed on the way (a folder it could not put back) keeps the window open on the list,
    which says why. The window is never hidden instead (see the shortcuts window: a
    hidden window crashes GTK 4.14 under AT-SPI). Another window of the application keeps
    the operations going, and an operation that began in a window since closed reports to
    another (`reporting_window`).
  - **Sleep and logging out are held off** while anything is unfinished
    (`Application::inhibit`), as Nautilus does. Under the tests' own bus there is no
    session manager, and the portal's fallback says "Inhibiting other than idle not
    supported" in the log: harmless.
  - **A notification** when an operation ends and no window of the application is active;
    its click is `app.show-operations`, which brings the window back with the list open —
    plain activation would build a second window. **The dock** shows the progress through
    Unity's `com.canonical.Unity.LauncherEntry.Update` signal, which Ubuntu Dock and Dash to
    Dock listen for from anyone on the session bus, no more than twice a second. Both find
    the application by the desktop file named after its id, which `make install` puts in
    place with the icon — GNOME Shell matches a window to it by the id, so after an install
    the debug binary has them too. The signal is `(sa{sv})`, its tuple built element by
    element (`launcher_entry_update`): a Rust tuple of a `String` and a `Variant` boxes the
    dictionary into a `v`, which the dock reads with GJS's `deep_unpack` — that leaves a
    `v` closed, and the dock threw `TypeError` in the shell's journal and showed nothing.
    PyGObject's `unpack` opens it, so the GUI test passed all the same; it checks the
    signature now. The notification and the inhibition are checked by hand.
  - The MD5 pass is the copy's last part, on the same counters: all matching is a toast
    whose button shows the results, anything else the results window at once — no longer
    modal. **The copy is read back from the disk, not the page cache**
    (`checksum::of_file_from_disk`): `O_DIRECT` on the descriptor under the GIO stream, so
    the kernel writes out what is not on the disk yet and reads the rest from it; where the
    filesystem refuses the flag, `fdatasync` and `POSIX_FADV_DONTNEED` first. Through the
    cache the pass read back the pages the copy had just written — it checked the copying,
    not the disk. A gvfs backend reads as it reads; the disk's own cache may still answer.
    On a stick the pass now goes at the stick's pace, the writing out included.
- **The panel says when it is working, after a delay** (`set_loading` and
  `show_loading_after_a_moment` in [mod.rs](src/file_panel/mod.rs)). A `GtkSpinner` sits in
  a `GtkOverlay` over the file list, so the old contents stay put underneath rather than
  being blanked — what was there is still true until the new listing arrives, and a panel
  that empties itself on every step flickers through a directory tree. The delay is the
  point: nearly every read is over in a millisecond, and a spinner that flashes for one
  frame is worse than none, so it only comes up if the read is still going after 200 ms.
  Two details that follow from where the time goes: mounting a server shows it **at once**,
  with no delay, because that is the case known to take seconds and nothing else is on
  screen to explain the wait; and the spinner covers the **worker** half only — the model
  is built on the main thread, which is blocked and cannot repaint, so there is nothing to
  animate there. A read that is overtaken hides nothing, since the spinner belongs to the
  newer one; `finished_generation` next to `listing_generation` is what tells "still
  running" from "done".
- **The columns after the name are a table** ([columns.rs](src/file_panel/columns.rs)):
  Nautilus's set less "Recency" (it comes from the recently-used list and is empty outside
  its "Recent" view), with type, size, modified and permissions shown by default.
  `column-order` and `visible-columns`, shared by both panels, decide the rest; the view is
  `reorderable: false`, so dragging a header cannot make it disagree with them. **A new
  order takes them out of the view and puts them back in it** (`apply_column_layout`):
  moved with `insert_column`, GTK 4.22 put the headers in order and the rows' cells not —
  the name came last of three over AT-SPI — once three hidden columns stood before them
  (the search's folder, the wastebasket's and the recent files' dates). What each
  cell shows is read with the entry, on the worker ([`Details`](src/file_entry.rs)), and
  costs no extra round trip: locally from the one `lstat` the type already needed — a
  listing of 10 000 files went from ~2.4 ms of `readdir` to ~15 ms, owners' names looked
  up once per id — and on gvfs from the same enumeration, each attribute asked after with
  `has_attribute` first, since GLib ≥ 2.76 complains about a getter for one the info does
  not hold and backends differ (WebDAV keeps no modes). The type is **guessed from the
  name first**, and from the contents only where the name says nothing — a regular,
  non-empty file, on a disk of this machine (`reading_is_local`: not FUSE, so not an
  archive, gvfs, rclone or sshfs, and not NFS or SMB, where an open is a round trip). That
  is a **second pass**, after the listing has landed (`sniff_types_async`): the time goes
  not into reading 4 KB (~3.5 µs a file, `O_NOATIME` so the "Accessed" column stays put)
  but into GIO matching the bytes against every type's magic, ~40–170 µs a file, and
  `/usr/bin` — 3500 files with no extension — took 0.6 s in one pass and now shows in
  0.23 s with the types filling in. A `FileEntry` keeps the learnt type beside its
  immutable data (`learn_type`); the columns and the sort read either through
  `file_entry::Row`, and a list sorted by type is sorted again when they arrive. The next
  read cancels the pass, through the read's own `Cancellable`. For the name alone,
  `g_content_type_guess` is given **no data** (`None`), not an empty buffer: `&[]` is a
  file of no bytes, and GIO answers `application/x-zerosize` for every name — which is
  why it used to be called through the FFI, before gio 0.22 took an `Option`. GIO's
  "uncertain" flag is **not** "unknown":
  it is set whenever two types claim the name — `*.json`, `*.png`, `*.crt` — and the type
  given is still the likeliest; only `application/octet-stream`, the fallback, means the
  name says nothing. Each column has a **fixed width**, measured from a wide
  sample of its kind and its title with the sort arrow — left to GTK, a column takes the
  width of the cells realized so far and changes as rows scroll in. The secondary columns
  are `dim-label`, so the name is what the eye finds first; permissions are in the text
  font, since `monospace` spread `rwx` out until it read as letters with gaps. Dates are
  relative by default, as in Nautilus, or in full with `full-dates`; every format is
  translatable, as the order of day and month is the language's. Permissions are `ls`'s
  `-rw-r--r--`, or `chmod`'s `644` with `numeric-permissions` (four digits where a set-id
  or the sticky bit is set). **Sizes are GLib's** (`glib::format_size`, Nautilus's): by 1000
  as GNOME counts, "1,5 КБ" — or by 1024 with `binary-sizes`, "1,5 КиБ" — the units from
  GLib's catalogue and the decimal comma from the locale; they used to be divided by 1024
  and called "kB", with a point in every language. The list, the properties ("1,5 КБ
  (1 536 байт)", GLib's long format), the progress, the operations and the checksums all
  write sizes so, through `utils::format_file_size`, which reads the setting from an
  atomic the application keeps (`follow_size_units`, connected at startup before any
  panel's handler) rather than having it handed down to each.

  **The preferences page writes the settings and nothing else**
  ([column_chooser.rs](src/app/column_chooser.rs)); the panels follow them through
  `changed::`, whoever wrote them. It is Nautilus's "Visible Columns": a switch per column,
  the order changed by dragging a row (`DragSource`/`DropTarget` carrying the column's id)
  or from the row's "⋮", and the rows built afresh whenever the order changes. The "⋮" is
  a box of flat buttons rather than a `GtkPopoverMenu`, whose items have no accessible
  name, and its button is named after its column — the network menu's two lessons. The
  page's handlers on the shared `gio::Settings` are disconnected when the window is
  destroyed, or each opening would leave a set behind.
- **Each panel has an order of its own** ([sorting.rs](src/file_panel/sorting.rs)), kept in
  `sort-left`/`sort-right` as `(column id, descending)`, and **positions in the list are
  positions in the sorted model, never in the store**: the view shows a
  `GtkSortListModel` over the `gio::ListStore`, so activation, the cursor, the marks and
  `focus_row_of` all go through `selection_model()`. The model's
  sorter reads the panel's `SortOrder` (an `Rc<Cell<…>>`, not a weak reference to the
  panel upgraded in every comparison); ".." first, then folders, then the rest, in either
  direction; values compare with names as the tie-break, always A to Z, and an entry with
  no value goes last either way round; names compare in the order of the user's language
  — "ё" between "е" and "ж", not after "я", where code points put it — case-blind, with
  numbers by value (`file2` before `file10`). That is GLib's key for file names
  (`glib::FilenameCollationKey`, Nautilus's), made on the worker once per entry
  (`SortKey`, ~0.8 µs) **from the name lowered**: from the name as it is, a capital
  outweighed a number in GLib's key, and `File3` came after `file10` (measured in ru_RU).
  A search's results compare their folders the same way, the folders' keys kept, since a
  path's takes ~3 µs to make. The order of a language is the locale's, so the unit tests,
  in C, hold what every locale shares, and a GUI test the "ё". The worker sorts the
  listing by the same function first, so the model's TimSort finds it in order —
  measured on 10 000 files, the listing lands in
  ~90 ms instead of ~180 ms; re-sorting them takes ~11 ms. GTK keeps the cursor on its
  item through a re-sort (measured), and a mark is the item's own, so nothing restores
  them.
  **The column view's sorter is only a mirror and an input.** Every column has a sorter
  that compares nothing, because without one a header is neither clickable nor shows an
  arrow; a click changes the view's sorter, and the panel takes the change — or, with
  `sort-needs-ctrl` and no Ctrl held, puts the arrow back, nothing re-sorted. Whether Ctrl
  was down is caught by a capture-phase `GestureClick` on the view that claims nothing,
  so resizing a column and picking a row are untouched. Ctrl+F3–F6 start a column the way
  Total Commander does (names and types A to Z, dates and sizes newest and largest first)
  and turn the one already in use round; a header click is GTK's, ascending first. All of
  this was checked with real XTEST clicks on the headers, which AT-SPI cannot reach.
- **The cursor and the marks are two things, as in Total Commander and Midnight Commander**
  ([marks.rs](src/file_panel/marks.rs)): the operations take what is marked, or, with
  nothing marked, the row under the cursor (`FilePanel::targets`, a pure `subject` behind
  it); F3, F4 and F2 take the row under the cursor whatever is marked. The **cursor is
  GTK's selection** — the view's model is a `GtkSingleSelection` (autoselect, never empty)
  — so the bar a click or an arrow moves is GTK's to draw and move, and a double click and
  a drag start from it as before. The **marks are the rows'** (`FileEntry::marked`, a
  property with an explicit notify), shown by every cell through a `PropertyExpression`
  `ListItem.item → FileEntry.marked` bound to `css-classes` when the cell is set up — GTK
  follows both the row bound and its mark, so `bind`/`unbind` hold nothing. A mark is bold
  in the accent colour (`install_marks_css` in [mark_color.rs](src/file_panel/mark_color.rs),
  the fourth provider), the secondary columns
  undimmed; on the cursor's row, which is accent-tinted, it still reads (checked in both
  themes). The keys: Insert and Space mark and go down a row (Space only while no name is
  being typed); Shift with the arrows, Page Up/Down, Home and End **turns over** the rows
  it passes, as Midnight Commander's Shift does — marks the unmarked, unmarks the marked —
  with no memory of what came before (`turned_over`, pure). The cursor counts as standing
  at the top edge of its row: going down it passes over its own row and those below up to
  the one it lands on, going up over the rows above up to and with the one it lands on, so
  a step up takes back exactly what the step down before it did, Shift let go in between or
  not. Two earlier ways were reported, with a screen recording: one marked the row left
  whichever way, so Up after three Downs marked a fourth row; one remembered a run while
  Shift was held and shrank it on the way back, so letting go of Shift between the presses
  made Up mark again. Ctrl+A and Ctrl+Shift+A mark and unmark everything. ".." is never marked (`set_marked` refuses).
  The mouse: Ctrl+click marks a row or unmarks it, Shift+click marks from where the
  cursor was at the press to the row — or unmarks, begun on a marked row, as Shift with the
  keys does — the middle button marks (claimed on the press — the
  row's own gesture takes any button); a plain click moves the cursor and leaves the marks,
  as in Midnight Commander, or with `click-clears-marks` takes them off, as in Total
  Commander's Windows mode. The left button's gesture acts on the release and claims
  nothing, so a press that becomes a drag never reaches it. The colour is `mark-color` —
  `accent`, or `#rrggbb`: the preferences offer the accent — a button filled with it — and
  GNOME's nine accent colours as swatches, in libadwaita 1.6's values, and "+" opens GTK's
  colour chooser for any other. A colour is a
  swatch's, a background; text in it as it is would not read on both a white list and a
  dark one, so a mark takes its *standalone* version by libadwaita 1.6's own rule for the
  accent — in OKLab, lightness at most 0.5 on a light style and at least 0.85 on a dark
  one, hue and chroma kept (`standalone`, pure, the nine checked against libadwaita's own
  values). libadwaita 1.5 has neither the accent colours nor the CSS to do this, so the
  provider is kept and loaded again on `changed::mark-color` and on the style manager's
  `notify::dark`. The accent stays `@accent_color`, which each style defines for itself.
  **Nautilus's way stays a setting** (`selection-style` = `selection`): the view is handed
  a `GtkMultiSelection` over the same sorted store instead, both built in `sorting.rs`,
  and `selection_model()` answers whichever is in use; everything behaves as it did before
  the marks — the arrows select, the operations take the selection, a right click or a
  drag on a row not selected selects it alone, the other panel's selection goes when a
  panel becomes active and Tab selects the first row — with two additions: Insert adds the
  row the keyboard is on to the selection and goes down (adds, not toggles: an arrow has
  just selected the row it arrived on), and the middle button toggles a row. Switching
  drops whatever either way had picked.
  What lives how long: going to another folder drops the marks with the rows; a refresh of
  the same folder (a read with nowhere to revert to), the hidden files switch and a change
  made elsewhere keep them and the cursor by path; Tab keeps both panels' as they are; a
  completed copy takes the marks off what it copied (`AppWindow::unmark`), a cancelled or
  failed one leaves them for another go; what a move or a deletion took away has gone with
  its row. **The active panel is the one the keyboard arrives in** (an
  `EventControllerFocus` on the list), not the one whose selection changed: a cursor moves
  in the other panel too, when its folder is read again. The other panel's cursor is drawn
  as a frame (`inactive`, set by the window), as in Total Commander.
- **A group is marked by its names** ([mark_group.rs](src/app/mark_group.rs)), as Total
  Commander's Num+ and Num− do it: a small dialog takes masks, the search's own
  (`search::parse_masks`, `*.txt; *.md`, without a wildcard a part of the name), or with
  its switch a regular expression — the `regex` crate, found anywhere in the name — and
  marks what fits, or takes the marks off it; the other rows keep theirs, and the cursor
  stays. Num* turns every mark over at once. What a pattern means is
  [name_pattern.rs](src/name_pattern.rs), a pure function; the panel's `count_group`,
  `mark_group` and `invert_marks` walk the rows ([marks.rs](src/file_panel/marks.rs)).
  - **The line under the field counts as it is typed**, from the rows in memory — no disk,
    and a list of ten thousand is a millisecond — or says in red what is wrong with the
    expression, in the crate's English: it has no translation. The button is greyed while
    it would do nothing.
  - **The switches are remembered**, bound to `mark-pattern-regex`,
    `mark-pattern-case-sensitive` and `mark-pattern-files-only`; the last pattern only for
    the session, selected, so typing replaces it. "Files only" holds for Num* too: the
    folders' marks are left as they are. ".." is never marked, and a hidden file not shown
    is not in the list to be marked.
  - **In Nautilus's way it is the selection** that the group joins or leaves, changed in
    one `set_selection` with a `GtkBitset` rather than a row at a time.
  - **It is offered in the main menu and in the folder's menu.** The keys are shown there,
    not bound (GTK writes them "KP +"): they are the window's key controller's. From the
    keyboard the folder's menu is ".."'s while nothing is marked — with marks the Menu key
    opens theirs — so the main menu is where they always are.
- **The context menu is split where the knowledge is.** The panel
  ([file_panel/context_menu.rs](src/file_panel/context_menu.rs)) works out what a right
  click, the Menu key or Shift+F10 is about and shows the menu; the window
  ([app/context_menu.rs](src/app/context_menu.rs)) decides what it offers, through a
  callback like "open in the other panel". Its items are `win.*` actions that act on the
  active panel's targets as the F-keys do — the panel the menu came from has just been
  made active — so the toolbar, the keys and the menu share one path. What it holds is
  `sections`, a pure function of what it is about (files, folders, inside an archive), so
  every case is a unit test; inside an archive the writing items are greyed, not hidden.
  A right click puts the cursor on its row: a marked row's menu is about all the marks, a
  row not marked is about itself alone and the marks stay for the next F5, empty space and
  ".." get the folder's menu. The Menu key and Shift+F10 open the menu of what F5 would
  take. What the menu is about is **pinned** in the panel while it is up (`menu_subject`,
  which `targets` answers first) and let go in an idle after the popover's `closed` — an
  item's action has run by then, the menu closing on its way. Four things here were
  measured, not assumed:
  - **The row under the pointer is found by its widgets**, since `GtkColumnView` has no
    "row at this point": up from the picked widget to the child of the `GtkListView` inside
    the view, which is the row, then across its cells to the name cell's widget, which the
    factory's `setup` tagged with its `ListItem` (`set_data`, under a private key). A click
    on a cell's padding finds the row too, and no private GTK type is named; a tree
    arranged otherwise reads as empty space — the folder's menu, not a wrong row.
  - **The menu opens on the release, not the press.** It takes the pointer as soon as it
    is up, so the release went to it and the row stayed `:active` — grey until clicked
    again (read back from its state flags). The click is claimed in the capture phase —
    on the release, so that the row's own gesture, which takes any button, is called off.
    It used to be claimed on the press, which left no press for a drag with the right
    button; moved past the threshold, the click now gives up by itself and the drag has
    it. A right click then a left click elsewhere leaves no row grey (checked on screen),
    and `test_a_right_click_with_the_mouse_opens_the_menu` clicks for real.
  - **One popover per panel, for the panel's life, with a new model each time.** One made
    per menu and unparented on close crashed GTK 4.14 with SIGSEGV in
    `gdk_surface_request_motion`: it opens under the pointer, the pointer was on its
    surface when that was destroyed, and the next frame asked the dead surface for motion
    (right click, Escape, Shift+Down). The breadcrumb and history menus open beside the
    pointer, and the same sequence leaves them alone.
  - **It hangs from the panel, not from the column view.** Parented to the column view it
    came out a section short, the last one cut off whatever it held; parented to the panel
    — a plain box — it is whole.

  "Open with" lists the desktop's default for the type first, then the rest that handle
  every selected type; its last item is the desktop's own chooser (`gtk::FileLauncher`
  with `always_ask`, i.e. the portal). The type is the one the column shows, a type learnt
  from the contents included, and a folder's is `inode/directory`.
- **A name is found by typing it in the list** ([quick_search.rs](src/file_panel/quick_search.rs)),
  as Total Commander's quick search does it: `GtkColumnView` has no type-ahead of its own,
  `GtkTreeView`'s interactive search having stayed behind with it. The first row whose name
  begins with what was typed, case aside — compared by `sort_key.folded`, the lower case
  of the *shown* name, so a title on Drive — then ↓ and ↑ to the next and the previous
  match, not wrapping round; Escape ends the search, Enter ends it and opens the row, any
  other key ends it and does what it does, and so do a click, the focus leaving the list
  and a navigation. Which row comes is `find`, a pure function. Four things decided:
  - **The row found gets the cursor**, so "type the name, press F5" copies it when nothing
    is marked. It used to be selected as well, when the operations took only the
    selection.
  - **What was typed shows in a field *under* the list** — a `GtkEntry` that takes neither
    the focus nor a click, red (`error`, and `INVALID` for AT-SPI) while nothing matches,
    the cursor staying put. Over the list it would cover the bottom row, which is exactly
    where a row scrolled to from below lands.
  - **The keyboard never leaves the list**, or the row found would lose its focus ring. The
    cost is that no input method takes part: a character is its key's own, as for `/` and
    `~`, so dead keys and IMEs compose nothing here. A key that only modifies — Shift on
    the way to a capital, a switch of layout halfway through a name — passes without ending
    the search: `gdk::KeyEvent::is_modifier`, and the ISO group keys by name, since how a
    backend flags those varies.
  - **The row the search is on is held as its `FileEntry`, not its position**: a list
    sorted by type is sorted again when the types learnt from the contents arrive, and
    that can happen mid-search.
- **Drag and drop is split as the context menu is**: the panel
  ([file_panel/dnd.rs](src/file_panel/dnd.rs)) decides where a drop goes and which action
  it takes, the window ([app/dnd.rs](src/app/dnd.rs)) carries it out — through
  `check_file_conflicts_and_copy` and `move_files_multiple` (or first the F5 dialog, with
  `drop-asks`, and the F6 one, with `drop-move-asks`), so a drop asks about conflicts,
  shows progress, is journalled and is undone by Ctrl+Z like F5 and F6. What it rests on:
  - **A `GdkFileList` of files that exist**, out and in. GTK offers it as `text/uri-list`
    and through the document portal; the receiver reads the files itself. File Roller gave
    drag-out up because a file to be extracted does not exist until the drop lands, and
    only X11's XDS told a source where that was — every row here is a file already, an
    archive's by its FUSE path. Out of an archive only a copy is offered. A file on a server
    goes as its `sftp://` file, as Nautilus hands it over: GIO applications read it, a
    browser does not.
  - **The action is the source's and the compositor's to narrow down**: Ctrl leaves only
    copying, Shift only moving — GTK does it on X11, Mutter on Wayland. With both left,
    `drop-action` decides: `copy` (Total Commander's) or `by-location` (Nautilus's: move
    within a disk). "Within a disk" asks no server: a gvfs mount by its directory (every
    gvfs mount shares one `st_dev`), a local path by `lstat`. `drop_action` is pure.
  - **Where**: a folder's row is that folder, ".." the parent, anything else the panel's
    folder — and a breadcrumb is its own folder (`crumb_drop_target`, the same decision and
    the same mark; checked on screen, as a breadcrumb's place cannot be measured as a
    row's). The target preloads the list, so a place it may not go — into itself, where the
    files already are, into an archive (`transfer_block_reason`s) — is refused while the
    drag hovers, with the no-drop cursor and no mark. **What the disk has to say of a place
    is asked once a drag, not at every move of the pointer** (`hover_facts`, kept for the
    drag by its `gdk::Drop`): whether it is where the files are or inside one of them asks
    three calls and more a file — on a server each a round trip, and the drag stood still —
    so it is asked off the main thread, the place taken for open until it answers; whether
    the place is on the files' disk is two `lstat`s whatever their number, and asked at
    once. Not later: the action a hover shows is the drop's — on Wayland the compositor
    settles it while the pointer moves — and a hover that showed a copy while the disk
    answered made a quick `by-location` drop copy what it should have moved. A drop let go
    before the answer asks the disk then, once, as F5 does.
  - **The marks are classes of our own** (`install_drop_css`): libadwaita draws nothing for
    `:drop(active)` on a list or a row, and GTK sets that flag on the column view itself.
    The list is outlined in its scrolled window, so the mark stays on screen; a folder's row
    and a breadcrumb are tinted and outlined. Outlines, because they are drawn over the contents.
  - **A drag starting on a marked row takes all the marks; on a row not marked, that row
    alone**, the marks left as they are — as its menu would be about. The cursor goes to
    the row, as the press would have put it. GTK scrolls the list itself while a drag is
    held at its edge (measured).
  - The dragged rows' names travel in a `thread_local!` from the drag's start to its end, so
    a copy dialog names them as the rows did (titles on Drive).
  - **The right button drags too, and the drop asks**: "Copy here", "Move here", "Cancel",
    the panel's context popover with a model of its own and a `dnd` action group, the move
    greyed out of an archive. Whether to ask is decided by the drag being *ours* and the
    right button's (`ASKING`), not by the actions the drop reports: over X11's XDND a source
    sends one suggested action at a time — a copy, with no key held — and asking never
    comes through (measured: the right-button drag simply copied). Another application's
    drag asks only when asking is all it offers.
- **A terminal is handed the folder as its working directory, and nothing else**
  ([terminal.rs](src/terminal.rs)). Every terminal starts its shell where it was started,
  while each spells "start in this folder" its own way (`--working-directory`, `--workdir`,
  `-d`, `start --cwd`) — and a launcher may pass no arguments on at all: Debian's
  `x-terminal-emulator` can be a wrapper script, and on the machine this was written on it
  runs a Flatpak with a fixed command line. So the `terminal` setting is a command line run
  as it is, in the folder (`glib::shell_parse_argv`, then `GSubprocessLauncher::set_cwd`),
  and an empty one means the first found of `xdg-terminal-exec` (the freedesktop proposal),
  `x-terminal-emulator` (Debian's alternative — a choice someone made) and the terminals
  themselves, GNOME's first; the preferences say which. A folder on a server opens through
  its gvfs mount, the path the panel holds: a shell on this machine, not an ssh session.
  F9 is the folder the panel stands in; a folder's menu has its own item for that folder.
- **What other programs hand over goes to the panels there are**
  ([opening.rs](src/app/opening.rs)): `grustyfm <path>` — which is what "Open with" on a
  folder and the default application for folders run, `%U` in the desktop file, which
  declares `inode/directory` — reaches the running application (`HANDLES_OPEN`: a second
  process hands its files to the first over D-Bus and exits), and the main window used last
  takes them; with none, a new one. The first place goes to the active panel, a second to
  the other, the rest nowhere: a two-panel file manager is one window whose panels are
  pointed where the work is, not a window a folder. Each goes as a path typed into the
  entry goes (`FilePanel::open_handed_over`, `go_to`): a folder walked into, a file shown in
  its folder with the cursor on it, an address not mounted yet mounted. **The second keeps
  the keyboard where it is** (`keyboard_stays`, `pending_keyboard_stays`): an arrival takes
  it, and so does the cursor put on a file once its listing lands — the second panel's
  arrived last and took the keyboard from the first, as the test of two caught.
- **It is the desktop's file manager when the user makes it so**
  ([file_manager.rs](src/file_manager.rs)): a switch on the preferences' first page, which is
  no setting of ours — it reads the default application for folders (`mimeapps.list`), and
  every start brings the rest in step with that, whoever changed it since. On, it is three
  things: the default for `inode/directory` (`set_as_default_for_type`); the name
  `org.freedesktop.FileManager1` held while it runs, asked for with `RequestName` (allow
  replacement, replace) — what a browser's "Show in folder" calls (`ShowItems`: the folder in
  the active panel, the cursor on the first, the others there marked through
  `pending_marks`; `ShowFolders` as `grustyfm <path>`; `ShowItemProperties` the properties
  window); and a service file in the user's `$XDG_DATA_HOME/dbus-1/services`, so that the bus
  starts it, `--gapplication-service`, when it does not run — the bus looks there before the
  system's directories, where Nautilus's file for the same name is (measured on a bus of its
  own, as was the whole start: the activated process waits ten seconds for the call, holding
  no window). The file names the binary running, rewritten at every start, and carries a
  first line that marks it ours: off, the default goes back to the system's choice
  (`reset_type_associations`, which drops every choice made for folders), our file is
  removed and the name released. The switch is greyed where the desktop file is not
  installed — nothing can be anybody's default without one. **The name is asked of the bus
  directly**, not through `g_bus_own_name`: gio-rs's handler for a name lost takes the
  connection as never missing, GLib hands it over missing as the bus goes away, and the
  application aborted at the end of every session. The tests run it in the temporary home
  (`App(file_manager="installed" | "default")`), whose service file the tests' bus never
  reads; the start by the bus is checked by hand, on a bus of its own under Xvfb.
- **What is started from here is handed an activation token**, or on Wayland its window may
  open behind ours: Enter, F4, "Open with", F9 — every launch goes with the display's
  launch context (`ui::launch_context`). Where GIO launches from a desktop file it asks for
  the token itself, as for Nautilus's launches, and only for one that says
  `StartupNotify=true`; a program started by its name through `GSubprocess` — an editor off
  the list, the terminal — is given one by `open_with::InFront`, in `XDG_ACTIVATION_TOKEN`
  and `DESKTOP_STARTUP_ID`, and never this process's own. That one is asked for with no
  application named, as the previewer's is: Wayland gives a token, X11's GDK none (measured
  — the test asks for it on Wayland only, `tokens_without_a_desktop_file`), which is as
  well, since a startup sequence a program does not answer keeps a busy cursor for half a
  minute. The launches used to go with no context at all; the test applications write down
  the token they got (`App.activation_tokens`), the fake terminal too.
- **The properties window asks the disk for almost nothing**
  ([properties.rs](src/app/properties.rs)). What it shows of a row is what the listing
  already read (`EntryData`, with the type learnt from the contents), so it comes up at
  once; only the folder the panel stands in has no row, and its entry is read with
  `file_panel::entry_of` in `gio::spawn_blocking` first. Three things are asked after it
  is up: where a link points, the disk's free space, and how much is under a folder. That
  last is [folder_size.rs](src/folder_size.rs): one GIO enumeration per folder (so on a
  server one exchange, not an `lstat` per file over FUSE), links not followed — a link to
  `/` would count the disk — a file with several hard links counted once (`id::file`, kept
  only for those with `unix::nlink` > 1, so memory does not grow with the tree), folders
  that cannot be read reported. It runs on a thread of its own with a `Cancellable` the
  window's close request cancels, and the window reads its atomics every 100 ms, as the
  progress window does. Hidden files count: they take space. Not modal, as in Nautilus;
  Escape closes it. The rows carry libadwaita's `property` class (the value in front, its
  name small above it), and the name in the header is not selectable: a selectable label
  took the window's first focus and came up with all its text selected.
- **Permissions, owner and group change in the properties window, and at once**
  ([permissions.rs](src/app/permissions.rs)), as in Nautilus: a check box is a `chmod`, a
  pick in a list a `chown`. Everything is a GIO attribute — `unix::mode`, `unix::uid`,
  `unix::gid` — set with `set_attributes_future`, so no thread of ours waits and no
  `chmod` binary runs. While a change is under way the controls are greyed, so quick
  clicks queue up in the user's hand rather than race on the disk; afterwards the files
  are read again and the controls show what the disk says — a refused change springs back,
  with a toast in the window. Several files change together: a box sets or clears its bit
  in each and leaves the rest of each file's permissions alone, and a bit they differ in
  is shown half-set. Links are left out (`chmod` on a link changes its target), and a link
  alone keeps the read-only rows. The lists of owners and groups are every user and group
  NSS knows (`modes::all_users`, `all_groups`), read off the main thread — **under one
  lock** (`NSS_WALK`): `getpwent` and `getgrent` keep their place in the database for the
  whole process and hand back entries in a buffer their next call may move, and two
  properties windows opened together read them on two of Gio's threads at once.

  "To the contents…" walks a folder on a thread of its own (`modes::apply_to_contents`),
  the folders inside and the files each asked their own (`ForContents`, a `Bits` of what
  to set and what to clear apiece): **every box starts with a dash, which leaves each
  one's bit as it was**, and a click sets it, the next clears it, the one after brings the
  dash back (`three_way` — GTK turns `active` over at a click whatever is shown, and
  leaves the dash to us); "Apply" is greyed while every box has its dash. It used to give
  every folder one mode and every file another, starting from the folder's without `x`,
  which took running away from every program inside. A folder is changed before it is
  entered when its new permissions let its owner in, after when they do not; only what
  changes is counted. **The walk is never the administrator's**: it goes by paths, and
  through `admin://` it could go by nothing else, so whoever may write into a folder
  inside could put a link in a subfolder's place between two calls and have root change
  whatever it leads to — `/etc/shadow` as soon as anything. `chmod -R` walks by
  descriptors, and gvfs has none to give. So there is no "Retry as the administrator" any
  more, and an administrator's place does not offer "To the contents…"; a file's own
  permissions still change there, in the properties.

  **What this process may not do goes through `admin://`** ([admin.rs](src/admin.rs)),
  decided per file by `modes::needs_admin`: only the owner may change permissions or give a
  file to one of their own groups, only root may give it away. `gvfsd-admin` (gvfs-backends)
  serves the local filesystem as root; mounting `admin:///` starts it through pkexec, so
  polkit asks for the password then; each process gets an instance of its own
  (`MountPerClient=true`); and every operation is checked with polkit again for the
  process asking, under `auth_admin_keep`. It implements `g_file_set_attribute` (checked
  against the installed daemon's symbols), so the change is the same GIO call on the
  file's `admin://` twin, escaped as its `file://` URI is. Only this machine's files can go
  that way — a server's or a phone's are their backends' — and what a backend refuses
  outright (`query_settable_attributes`: WebDAV keeps no modes, an archive is read-only)
  is greyed with a word on why. Over `admin://` a call may wait on the polkit dialog for as
  long as the user likes, and nothing of ours waits with it: the changes are asynchronous
  (`set_attributes_future`). Nothing of this is in the journal: Ctrl+Z does not undo it. The
  admin path cannot be tested here — under `dbus-run-session` pkexec would still ask the
  developer's own desktop — and has to be checked by hand, on a live session.
- **A panel can stand in `admin:///`, as Nautilus can** ([admin.rs](src/admin.rs)), and the
  mount has no path: the backend calls `g_vfs_backend_set_user_visible (backend, FALSE)`,
  and gvfsd gives a FUSE mount point to visible mounts only (gvfs 1.54.4,
  `daemon/mount.c`) — so `admin:///` used to mount and then fail for want of a FUSE path.
  Everything here holds a path, so an administrator's place is a path that stands in for
  one: `$XDG_RUNTIME_DIR/gvfs/admin:` and the local path after it (`admin::path_of`,
  `local_of`), named as gvfs names a mount directory so that `remote::scheme_under` reads
  it as the `admin` backend's. `gfile::file` turns it into the `admin://` file — every
  `gio::File::for_path` that a panel's path can reach goes through `gfile::file` for
  that — and what is built from it stays the administrator's untold: a copy's
  destinations, the journal, a search's rows. Nothing is there on disk; gvfsd-fuse
  answers a name it has no mount for with ENOENT and mounts nothing
  (`file_from_full_path`), so a `std::fs` call that slips through finds no file rather
  than acting on one as the user. That is also why a panel's paths are not `stat`ed with
  `Path::is_dir` and the like any more: F3, F4 and their buttons ask the row, F2's and
  F8's wording, the replace dialog and the into-itself check ask `gfile`. **A file GIO
  hands back is named with `gfile::path_of`, never `path()`**, which an `admin://` file
  does not have. Asked for it, every rename there reported a failure after it had
  happened — "Replace" on a folder then left the folder hidden under its aside name, and
  F2 journalled nowhere to undo from — and a completion row with no path was taken for a
  server's address, its name for the address.
  - **It is an address, not a mode**: a plain path, `~`, a bookmark or a volume leads out;
    a relative path, `..` (which stops at `admin:///`) and the history stay. Typed,
    `admin:///…` goes through `remote::open`, as every address does, which mounts and
    hands back the place. The entry shows the address, the breadcrumbs start at the
    unlocked lock (`changes-allow-symbolic`, GTK's lock button's), and both are tinted red
    (`show_whose_place`, the `admin` class on the stack), as Ptyxis tints a terminal
    under sudo. A server's place is tinted blue (`server`), as Ptyxis tints one under ssh:
    whatever gvfs mounts from a server — sftp, smb, nfs, WebDAV, an online account's drive
    (`remote::is_server`, which `server_of` asks too) — but not a phone, an archive, or a
    mount of the kernel's or of another FUSE tool. Adwaita's blue, `#3584e4`, not the
    accent, which the user may have made any colour.
  - **The password is asked twice**: pkexec for the daemon, then the backend's polkit
    check at the first operation, for this process. polkit keeps an `auth_admin_keep`
    answer for the process it was given to and for five minutes from then, use or not
    (polkit 124, `temporary_authorization_store_has_authorization`), so the next call
    after that asks again. Another application handed an `admin://` file has none of
    this: the backend is `AutoMount=false`, so F4's editor, which mounts it itself, asks
    for the password itself, while Sushi mounts nothing, gets "not mounted" and never
    shows its window (in the user journal, `Failed to query default handler for
    admin:///…`) — F3 there takes the built-in viewer, which reads through ours. So
    `admin::open` mounts *and* asks the backend something, asynchronously, wherever a
    place is entered (`remote::open`, a typed or picked path in `settle`, undoing an
    operation of the administrator's): the question then waits on the main loop rather
    than on a thread of the pool. Calls that are synchronous on the main thread — the
    existence checks before F2, F5 and F6 — still wait there when the answer has run out.
  - **What differs there**: it is `is_remote`, so listed through GIO, never watched,
    without a wastebasket (the backend has no `trash`; F8 says "for good" first) and with
    the direct-write switch greyed; it is no server (`server_of`), so the network menu
    does not keep it. A move between it and the user's places is a copy
    (`same_filesystem` says no before asking: the backend hands on the local
    `id::filesystem`), so what lands in the user's folder is the user's, and what lands in
    the administrator's is root's. The permissions editor is root there (`Me::at`). F9's
    terminal is the user's, in the folder the place stands for. An archive is not opened
    as a folder — gvfsd-archive would mount `admin:///` in a process of its own — but in
    its application. Dropped `admin://` files and `admin:` bookmarks become places
    (`gfile::path_of`), the bookmark opening through its address so that nothing is
    walked into unmounted.
  - **The ways there** ([file_panel/administrator.rs](src/file_panel/administrator.rs),
    [app/administrator.rs](src/app/administrator.rs)). Each panel has a lock button among
    its tools, GTK's lock button's icons: locked, the user's; unlocked and pressed, the
    administrator's. It holds no state of its own — `sync_admin_button` sets it from the
    path on every step, and a click asks for the other place: the same folder through
    its `admin:` address (`open_as_admin`, so through `remote::open`), or back to the
    user's own, or the nearest folder above it they may enter (`access`), the cursor on
    the way down. Hidden without the backend, greyed on a server or in an archive. The
    main menu's check item is the active panel's lock; its state is set when the menu
    opens (the window's `menu_button`), since it changes with every step and every
    switch of panel. The context menu offers one folder "Open as the administrator" and
    one file "Edit as the administrator" (F4's editor with the `admin://` address), only
    on this computer and not where it is so already. A folder that would not open for
    want of permission says so with a button that opens it so: the listing carries
    `denied` back, the panel's `report_denied` reaches the window, and the toast's
    button is `win.open-as-admin-at` with the side and the path's bytes. No GUI test
    presses any of these — pkexec would ask the developer's own desktop — so they check
    only what shows (`NEEDS_ADMIN`, `App.admin_buttons`). The entry's lock is shown and
    hidden rather than cleared: GTK keeps an icon's image once made, and an empty one
    still takes its width.
- **Checksums have a window of their own** ([checksum_window.rs](src/app/checksum_window.rs)),
  opened by "Checksum…" in the menu of files — any number, no folders — with the digests
  computed by [checksum.rs](src/checksum.rs) through `GChecksum`: MD5, SHA-1, SHA-256 and
  SHA-512 with no crate of hashes (the copy's MD5 pass uses it as well, and the `md5` crate
  went). The algorithm is a row of linked toggles in the header — libadwaita 1.5 has no
  toggle group — the last one picked kept in `checksum-algorithm`. The reading is **a
  thread of its own**, not the shared pool: the window is not modal, several can be open,
  and an image on a server takes minutes; its `Cancellable` is cancelled by the window
  going and by another algorithm, and what it finds is drained from a `Mutex` ten times a
  second, kept by file and algorithm so that going back to one is instant. Every file is
  asked about first (`gfile::query`, links followed): a folder, a link that leads nowhere
  and whatever is not a regular file get a word instead of a read — a FIFO would hold the
  reading for ever. Measured, not assumed:
  - **The rows are a `GtkListView`** of snapshots (`RowView`) replaced where they change,
    for Ctrl+A over thousands of files. **Its height is a row measured beforehand**
    (`fit_list`, up to six rows, then it scrolls): a list view's natural height is a guess
    made before any row exists, and the window took its size from it — a row's worth of
    blank under one file, the fourth of four cut off. libadwaita styles `boxed-list` on a
    `GtkListBox` only, so the list is a `card` with the view's own separators.
  - **A digest is 64 characters wide, at least and at most**, so a SHA-256 takes a line and
    a SHA-512 two whatever else is in the row: a mark appearing beside one wrapped it past
    the bottom of its row. Pango's hyphen at a break between characters is turned off
    (`insert_hyphens`) — it read as a character of the digest.
  - **"Compare with"** has the keyboard from the start, for Ctrl+V. What is pasted is read
    by `expected_from` — bare, a line of a list in either form, `sha256:…` — and a digest of
    another length switches the toggle. Of several files only the one it matches is marked.
  - **"Save…"** asks where with `gtk::FileDialog` (beside the files; out of an archive, by
    the archive), offers `<file>.sha256` or `<folder>.sha256`, and writes coreutils' own
    form, its escapes included — a unit test runs `sha256sum` on such names and compares.
    Greyed while a file has no digest: a list without it would pass a check.
  - **"Verify the checksums"** is offered for one file named as a list is
    (`is_list_name`: `SHA256SUMS`, `*.sha256`, Fedora's `*-CHECKSUM`, …). GNU's form and
    BSD's, each line in its own algorithm, names relative to the list's folder as
    `sha256sum -c` takes them, a clearsigned list's armour skipped; non-UTF-8 names survive,
    the list being read as bytes. The same window, with the list's algorithm under its
    title, and below the rows a line per kind of outcome, each in its colour — all of it red
    made "1 file matches" read as trouble.
- **Deleting past the wastebasket** ([delete_ops.rs](src/app/delete_ops.rs)) is Shift+F8,
  Shift+Delete, a Shift+click on the F8 button and the menu's "Delete permanently"; and
  F8 itself wherever there is no wastebasket — a server, an administrator's place — or the
  wastebasket refuses one. Delete is F8. It always asks, with libadwaita's `AlertDialog`
  (1.5): a widget fits under its text and its answer is drawn destructive. **Enter cancels**,
  as in Nautilus — Shift+F8 and an Enter in passing took files for good — but with the
  typing below, where what is typed is the confirmation and Enter in the field deletes once
  it is right; undoing a copy on a server asks the same way. Several files
  are listed there, a `GtkListView` measured on a row beforehand as the checksum window's,
  so that Ctrl+A over thousands builds a screenful. With `confirm-permanent-deletion` (off
  by default, "Deletion" in the preferences) the answer is greyed until what is typed
  matches: one file's or folder's name to the letter, or the number of several — it
  changes from one deletion to the next, so no habit types it unseen, and it is what tells
  marks scrolled out of sight from the row the user had in mind. The name is shown
  selectable, since a name not in UTF-8 shows a character no keyboard has. The deletion
  itself is an operation in the list, with its count, Pause and Cancel (see "File
  operations run in the background"). Measured, not assumed:
  - **Shift swaps the menu's item, and the menu has to be told.** "Delete" and "Delete
    permanently" are both in the menu, each `hidden-when` its action is disabled, and
    Shift decides which action is enabled (`sync_delete_items`): `GtkPopoverMenu` takes the
    change while it is open, on both displays. While it is up the menu has the keyboard,
    so a key controller on the panel's popover passes Shift on. A right click starts from
    the click's own state; the Menu key and Shift+F10 start unshifted — Shift+F10's Shift
    is the key's, and taken for the deletion's it would offer "permanently" until let go.
    In an archive both items are greyed, and so both shown: hidden while disabled, neither
    would be.
  - **Shift is told by its key, not by the state the event carries**: a modifier's own
    event carries the state from before it.
  - **On Wayland the main window stops being active while its own context menu is up.**
    Forgetting Shift when the window went inactive forgot the Shift held for that menu; so
    nothing is forgotten on the way out, and on the way back the keyboard is asked what is
    held (`gdk::Device::modifier_state`) — a Shift let go in another window never reaches
    this one.
  - **The F8 button cannot tell a Shift+click from `clicked`**, so a capture-phase gesture
    on it, claiming nothing, notes the press's modifiers. Its tooltip follows Shift and the
    place: "permanently" with Shift, and where there is no wastebasket without.
  - **A wastebasket that refuses says "not supported"** — GLib's word (`g_file_trash`) for a
    system mount such as `/dev/shm`, a mount marked `x-gvfs-notrash`, a disk where no
    trash folder can be made. For a deletion of the user's that is answered by offering to
    delete those files past it, as Nautilus does, with what did go into the wastebasket
    said after the answer; any other refusal is an error, as before. The GUI test deletes
    in `/dev/shm`.
- **F5 and F6 can do without their dialogs** (`copy_targets` and `move_targets` in
  [mod.rs](src/app/mod.rs)): Shift+F5 and Shift+F6, and a Shift+click or Ctrl+click on
  their buttons — noted by a capture-phase gesture, as on F8 — act at once with what the
  dialog opens with, `CopyOptions::default()`, which a drop that does not ask takes too and
  the dialog sets its switches from. Ctrl+F5 and Ctrl+F6 stay Total Commander's sorting.
  `copy-at-once` and `move-at-once` (off by default, "Copying and moving" in the
  preferences) turn it round: the key acts at once and Shift with it opens the dialog. The
  question about a name already taken is asked either way — it is not the dialog's, and
  without it a copy would replace. What says so follows the settings: a menu item loses
  its ellipsis, which promises a dialog; the buttons' tooltips follow Shift as F8's does
  (Shift only — it names the key); the shortcuts window's lines are built with them.

  **The F6 dialog is F5's, with only what applies to a move**
  ([transfer_dialog.rs](src/app/transfer_dialog.rs)): where to, what, and writing past the
  cache. No MD5 pass — the source is gone before it could be compared — and no choice about
  links: one skipped by a move would be deleted with its source. The switch is greyed on
  gvfs, as F5's is, and where every source is on the destination's filesystem
  (`id::filesystem`, `gfile::same_filesystem`; a folder still to be made by the nearest one
  above it): a move there renames and writes nothing. Merging a folder into one already
  there copies even so, and then through the cache. The GUI test turns it on for a move
  out of `/dev/shm`, a tmpfs. The options are a `GtkExpander`, folded every time — most
  transfers take the defaults; over AT-SPI it is a push button with an `activate` action.

  **Where to is a path to edit, taken as Total Commander takes it**
  ([destination.rs](src/destination.rs), `resolve`, a pure function of what the disk
  says): a folder that is there takes the items, one as well; a path ending in `/` is a
  folder, made with any missing above it; for several, any path is a folder, made if it is
  not there; for one item a path where nothing is — or, for a file, where a file is, and
  then the question about replacing it follows — ends in the name it takes, in the folder
  above, made if need be. The text is read by the panel the files go to
  (`FilePanel::interpret_typed`), so `~`, a path relative to its folder, a share's address
  as its entry shows it and a server not mounted yet all mean what they mean in its path
  entry; an address is mounted when the button is pressed (`remote::open`), never while
  typing. The engine takes the new name as `Arrival::rename` (`build_copy_plan_named`,
  `copy_async`, the move's continuation); a move that falls back to copying passes on only
  a name the user gave — the walk's own may be a Drive id, which a copy would turn into the
  title. Folders made on the way are not taken back by undoing, as in Nautilus.

  **The line under the path says what will happen**, 150 ms after the typing rests, judged
  off the main thread with a generation number (`Facts::look`, `resolve`, `check`): a
  folder to be made, a new name, a server to connect to first — or in red why not, and
  the button greyed. `check` holds the result to the refusals every transfer has — into
  the items' own folder, into a folder being transferred, into an archive — except that
  one item may go into its own folder under another name: a copy beside it, as Total
  Commander's Shift+F5 makes one. So F5 and F6 open the dialog even when the other panel
  shows the same folder, and it waits for another name; only what no destination can put
  right is refused before it, with a toast — a move out of an archive, search results as
  the target — and Shift+F5, Shift+F6 and a drop keep refusing with a toast, there being
  no path to edit. The button judges again rather than trusting the line: the disk may
  have changed. The panel read again afterwards is the one showing the destination.

  **Links are made through the same dialog** ([links.rs](src/links.rs),
  [link_ops.rs](src/app/link_ops.rs)): "Make a symbolic link…" and "Make a hard link…" in
  the menu of files, after the move — the hard one with no folder among the rows, the
  kernel making none. The path is where a copy would go (`resolve`, then `check`, so one
  item beside itself under another name is a link beside it), and `links::block`, a pure
  function of where things are, adds the rules of links. **Nothing is replaced**: a name
  taken refuses the link, in the line under the path, since a link in a file's place would
  lose the file. **No archive**, either way: nothing is written inside one, and a link into
  one leads through a FUSE path that goes with the mount. **A hard link is `link(2)`** —
  GIO has no call for one — so it is made on this computer's own disks only, not on gvfs
  nor in an administrator's place (its menu item is greyed there), and within one
  filesystem (`same_filesystem`; the GUI test refuses `/dev/shm`). **A symbolic link on a
  mount leads within that mount**, and one on this computer leads onto none: it would lead
  through the runtime directory, there only while the mount is. Several links are refused
  together, the line naming the first name taken or counting them.

  What a symbolic link holds (`links::link_text`) is the target's path as the panel shows
  it, or with the dialog's "Relative path" — a switch bound to `link-relative`, kept as
  soon as it is flipped — the way from the link's folder: counted between the **real**
  folders (`canonicalize`, the nearest one there for a folder still to be made), since
  through a folder that is a link `..` leads up from where it points. The target itself is
  not resolved: a link to a link leads to that link, as `ln -s` makes it. On a mount the
  path is always the way, counted between the mount's paths — a path of ours means nothing
  to the server — and the switch is greyed with a word on why; an administrator's place is
  written as the path it stands for. For one symbolic link the line under the path says
  what it will hold ("Path in the link: ../docs/a.txt") and follows the switch. The links
  are made on the pool, journalled as `symlink` or `hard-link`, take the marks off what
  they lead to as a copy does, and a failure is a toast, or for several an error window.
- **Directory reads are asynchronous** ([directory.rs](src/file_panel/directory.rs)),
  except the very first one: `AppWindow::new` grabs focus straight after it, and
  `grab_focus` on an empty list model leaves no focused row. `FileEntry` is a GObject
  and not `Send`, so the worker returns plain `EntryData` and the objects are built on
  the main thread. Reads finish in whatever order the disk gives them back, so each
  carries a generation number and a stale one is discarded — otherwise walking quickly
  through directories could leave the panel showing one the user had already left.
- **The wastebasket is a place, as an archive is** ([trash.rs](src/trash.rs),
  [file_panel/wastebasket.rs](src/file_panel/wastebasket.rs),
  [app/wastebasket.rs](src/app/wastebasket.rs)) — read through the freedesktop.org
  specification directly, never through gvfs's `trash:///` (see Testing: under the tests
  `gvfsd-trash` watches the developer's trash). Its top is `$XDG_DATA_HOME/Trash/files`, the
  home trash's own folder, so that going there, back and forth, refreshing and watching
  are a folder's; what the listing puts there is every trash's items (`trash::all`: the
  home one and each near filesystem's `.Trash/$uid` and `.Trash-$uid`, far mounts not
  asked, a filesystem bound twice counted once — **and a filesystem's own trash only once it
  passes the specification's checks**, `trash::usable`, as GLib's `g_file_trash` makes them:
  it, its `files` and its `info` no links (`symlink_metadata`), the user's own, the
  administrator's `.Trash` sticky. A disk is anyone's to write: a stick made elsewhere with
  `.Trash-1000/files` a link to `/home`, or another user's `/dev/shm/.Trash-1000`, had the
  home folders listed as deleted items and emptied through the link; a refused trash is
  said in the log once a run. A `.trashinfo` whose `Path=` holds a `..` is no place of
  origin), each by the name it had (`.trashinfo`),
  with "Original location" (the folder column, retitled) and "Deleted", a column only it
  has. Where a path is in it is told by the path's shape (`trash::locate`), as an archive's
  is by the mount's name, and the three funnels ask it first: it is shown `trash:///docs/a`,
  its crumbs start at the wastebasket's icon, ".." from an item leads to the top and from
  the top nowhere. `trash:///` typed in the path entry goes there, even before anything has
  gone in (the folder is not there yet, and the listing does not need it). It is no visit.
  A folder in it can be walked into and looked at, read-only: F2, F4, F5 and F6 out of it,
  a drag out of it, links, Ctrl+F, the permissions, and F5, F6, F7 and a drop into it are
  refused, each with a sentence that says what to do instead (`trash::Block`); F3, Enter
  and the properties work. **There is no wastebasket in the wastebasket**: F8 and Shift+F8
  on its items delete them for good, with the `.trashinfo` (`trash::forget`), after
  `confirm_permanent` — the name or the number typed, as the preferences say — and inside
  an item nothing is deleted. The bar under the path (a box drawn as the path's field;
  `AdwBanner` takes one button, and this has two) says how much it holds, counted afresh,
  and offers "Restore" at the top and "Empty the Wastebasket…". **Putting back** goes where
  the item was, making the folders that have gone since, as Nautilus does, and refuses a
  place taken — refused by the rename itself (`renameat2` with `RENAME_NOREPLACE`; a look
  and then `rename(2)` replaced what was saved there in between, an empty folder too) — on a thread of its own, journalled as `restore`, undone by trashing again.
  **Emptying** deletes every trash's items — an operation in the list, "Emptying the
  wastebasket" — after the same question with the count, and the infos no
  item answers any more — what is there and the names they had gathered off the main
  thread first, a `.trashinfo` read and a look apiece, which in a wastebasket long
  unemptied stood the window still before the question came up. A panel standing in the wastebasket is read again when anything
  goes in, comes out or is deleted there (`refresh_wastebasket`), and one in a folder of it
  that went goes up to the top: only the home trash is watched.
- **The recent files are a list, as a search's results are** (`Run::recent` in
  [search.rs](src/file_panel/search.rs)): GTK's list of recently used files, read by
  `GtkRecentManager` in this process — gvfs's `recent:///` would read another's — the
  files of this machine that are still there, with a column of when each was last opened.
  **As gvfs's `recent:///` takes them**, which is what Nautilus shows (its
  `gvfsbackendrecent.c`, read): no folders — written down as one, or found to be one — and
  none an application marked private. **When is the entry's last change** (`modified`),
  not its `visited`: an application opening a file again changes the first and leaves the
  second — on the developer's list, a file opened that day was visited in March, and stayed
  down the list.
  **A recent file in a far place is never asked after** — every FUSE filesystem, the
  network's, and the runtime directory, where gvfs and the document portal are: its row is
  what GTK's list says (name, type, when), with no size, and it may have gone. Asked, an
  FUSE mount held four threads of the shared pool in `request_wait_answer` for good and the
  list never came; the reading now has a thread of its own besides, as a search does. The
  line of the results stands in the place of the path ("Recent files: 12"), ".." and
  "×" lead back, the operations are the ordinary ones, and nothing can be put into it. It
  shows that it is working as a folder does — the list's spinner, after a moment — and not
  with the line's, which is a search's: a search goes on while what it found is already in
  the list. The wastebasket's bar goes with the folder the panel left for it. It
  is read again when GTK's list changes. "Remove from Recent" takes a file off the list,
  by its path (an application writes its URI as it pleases), and leaves the file.
  **What is opened here joins it**, as in Nautilus (`open_with::remember`): Enter, F4,
  "Open with" and F3, either viewer — this machine's files, not the wastebasket's. `recent:///` typed in the path
  entry shows it (`location::is_recent`).
- **The recent files and the wastebasket's top have an order of their own**, newest first
  ([lists.rs](src/file_panel/lists.rs)): `use_list_order` keeps the panel's to come back
  to, a header clicked there changes it there and is not saved, and leaving the list puts
  the panel's back. `SortBy::Deleted` and `SortBy::Used` mean the name's order in a folder,
  as `SortBy::Folder` does. Beside a column of dates, the folder column has a fixed width
  there and the name takes the rest; and **a name keeps sixteen letters whatever the other
  columns take** — the list scrolls sideways instead. Before that, the name came down to
  three letters in a panel half a window wide.
- **The tree is searched from a dialog, and what is found stands in the panel**
  ([search.rs](src/search.rs) the query, [file_panel/search.rs](src/file_panel/search.rs)
  the walk and the results, [search_dialog.rs](src/app/search_dialog.rs) the dialog) — Total
  Commander's Alt+F7 with its "feed to listbox" as the only way out. Ctrl+F is the key that
  works on GNOME: Mutter keeps Alt+F7 for moving a window (`begin-move`, measured), so
  there it never arrives. A name is a mask with `*`, `?` or `[` — the whole name, as in a
  shell — or else a part of the name; `;` separates several; case is aside, by `name_key`,
  so in every alphabet. Text inside, the size and "modified" (not older than N, by the
  calendar; or between two days, both whole) narrow it further, and a size or a text
  leaves folders out. What it rests on:
  - **The walk builds a row only for what answers by name.** On this machine `readdir`
    gives names and kinds, and only a match costs the `lstat` a row needs
    (`directory::read_entry`, the listing's own); on a server a folder is one enumeration,
    without following links, and a matching link is asked again, following. Links are not
    walked into; `/proc`, `/sys`, `/dev` and the runtime directory — every gvfs server is
    mounted there — are not, unless the search begins inside. A thread of its own, not the
    pool: over a server it can take minutes. Text is read in 64 KB blocks with an overlap
    the needle's length, case folded by `regex`; a NUL in the first 8 KB makes a file
    binary, skipped as `grep -I` does; UTF-8 only. **A text or a size takes regular files
    only** (`EntryData::is_file`): a FIFO was opened, and `open` waited for a writer for
    ever — Stop could not end it, and the thread stayed. What the walk found may have
    changed by the time it is read, so a file of this machine's is opened without waiting
    (`O_NONBLOCK`, `O_NOCTTY`), looked at, and read only if it is still a regular file
    (`open_regular`).
  - **The results stand where the listing stood, and `current_path` stays the folder the
    search began in** — the path entry, the breadcrumbs and F9 are about it — so what tells
    them apart is `showing_results()`. **The path is not shown over them**: a line of the
    results takes its place in the row — what was asked, in which folder, what is found,
    "Change…", "Stop", "×" — as Nautilus puts its search where the location was, the back
    and forward buttons left beside it. Over a list that is no folder's the path said where
    the panel was not. Ctrl+L, Alt+D and `/` bring the entry forward over the line, holding
    that folder; Escape puts the line back, and Enter goes to the folder (an Enter on where
    the panel stands is a refresh anywhere else). ".." and the line's "×" lead back to it,
    a "Folder" column (a template column, not one the preferences choose) says where each
    row is below it and sorts by that (`SortBy::Folder`, which in a folder's own listing is
    the name's order — every row there has one folder). Nothing can be put *into* results:
    F7, F5 and F6 from the other panel and a drop on empty space are refused with a toast,
    since what landed in the folder would not be among them; a found folder takes a drop.
    The operations on what was found are the ordinary ones, the rows holding whole paths.
  - **What is found is taken in ten times a second, 2000 rows at most**: a warm disk gives
    tens of thousands a second, and each costs the main thread ~20–50 µs (the object, the
    sort model's merge) — 20 000 at once stopped the window for half a second. Measured on
    20 000 files: ten ticks of 40–100 ms. The timer is kept by what the last take said was
    left, not by asking whether the walk is still on: a walk that ended within the first
    take left the rest untaken and the line saying it was searching.
  - **A refresh reads again the folders the rows are in**, each on its own, and merges the
    answer as the folder's watch does (`merge_entries`, the rows of other folders left out
    of it), so the marks and the cursor stay: what F8 and F6 took goes, what F2 renamed stays if it
    still answers; a file known to hold the text is not read again while it is as it was.
  - **The results are a step of the panel's history** (`history::Place::Results`, beside
    `Folder`): Alt+← from a folder opened out of them shows them again as they were —
    nothing searched again — with the cursor on that folder, once the rows hold it
    (`pending_focus`, taken up as the rows stream in). The entry holds the search, so one
    still going goes on while the panel is elsewhere, and stops when its entry goes: cut off
    by a navigation from further back, pushed out past a hundred, or a new search in the
    panel, which stops every search its history holds. A navigation from the results that
    fails — the folder gone — puts them back (`read_directory_into_model`'s `results`).
  - **The dialog remembers** ([search_history.rs](src/search_history.rs)): the ten searches
    asked for lately, every field of them but where they ran, the latest first and a repeat
    moved up, in `$XDG_STATE_HOME/grustyfm/searches` under `save-history` like the other
    histories — erased with it, and by the history window's "clear". The button beside the
    name lists them, a box of flat buttons for AT-SPI's sake, and a pick fills the fields
    (`SearchDialog::fill`, which the dialog opens through too). It opens with the search the
    panel's results answer, or else the last one asked — this session's, kept in the window
    whatever the setting, or the history's first.
- **The panel's folder is watched** ([watch.rs](src/file_panel/watch.rs)), so that what
  other programs do there shows: a download arriving, files another manager moved away
  (dragged out of this one, say). A `GFileMonitor` is set once a folder has been read, and
  a change reads it again 300 ms later, at most once a second while events keep coming.
  That reading is **merged, not applied**: applying replaces every row, and the selection,
  the cursor and the scroll went with them — a download would have taken them once a
  second. `changes` (a pure function) keeps every row whose entry is equal in every detail
  as the very object it was, so GTK has nothing to move; only rows gone or changed are
  taken out, in runs, and the new ones appended (the sort model puts them in place).
  Measured: a file arriving above the cursor, far down a long list, moved neither it nor
  the scroll. A *changed* row is a new object, and GTK moves the cursor to a neighbour
  when its row goes — so a replaced row gets its mark back and the cursor too, by path
  (`keep_place`, `restore_place` in [marks.rs](src/file_panel/marks.rs)); the keyboard
  with it only if the list had it before the rows went, the row that had it being gone by
  then. A cursor whose row stayed is left alone: putting it back would scroll the list.
  The reading neither bumps
  the generation — it would call off a navigation under way — nor runs while one is in
  flight, and shows no spinner. A folder gone from under the panel leads it up to the
  nearest one still there, with a toast. Refreshes after the application's own operations
  still replace the list, keeping the marks and the cursor by path — the cursor's row
  compared as the *object* (`restore_place`): with every row replaced, GTK keeps the
  selection's position and sends the focus to the first row, "..", so a row of the same
  path at the same place looked put back while the arrows went on from "..". Found by the
  refresh button's test; every refresh of a focused list did it. **Only this machine's folders are watched**: on a gvfs
  mount, making a monitor is a synchronous D-Bus call to the backend — a hung server would
  hold the main thread — and `gio::FileMonitor` is not `Send`, so it cannot be made on a
  worker and handed over without `unsafe`.

## Internationalisation

gettext, through [gettext-rs](https://crates.io/crates/gettext-rs) and the `tr!` macro.
The msgids are English; `po/ru.po` holds the Russian. Adding a user-visible string means
wrapping it in `tr!` (or `_()` in `.blp`), running `make pot`, and filling in the new
`msgstr`.

**Why the C library and not a Rust catalogue.** The `.blp` templates mark their labels
`translatable`, and the substitution is done by GtkBuilder — C code calling C
`gettext()`. A catalogue living in Rust memory (the `gettext` crate, Fluent) would be
invisible to every string in the markup.

**One domain, reached two ways.** Markup goes through the process-wide *default* domain
— GTK offers no way to give a class template one of its own, `gtk_widget_class_set_template()`
takes no domain and there is no setter — which is why `i18n::init` calls `textdomain`.
Rust strings go through `tr!`, which hands them to the translator `i18n::init` registers
(`tr::set_translator!`), `i18n::Catalogue`, and that names `DOMAIN` in every lookup.

**`tr` is the macro alone** (`default-features = false`), **and the translator is ours.**
`tr`'s own backend is gettext-rs 0.7, whose `setlocale` is unsound — callable from safe
code on any thread while it changes the locale under all of them (RUSTSEC-2026-0244,
found by `cargo deny`) — and no release of `tr` is on a later gettext-rs. **The locale
is GTK's to set**: `gtk_init` calls `setlocale(LC_ALL, "")` unless `gtk_disable_setlocale`
came first, so `i18n::init` makes no such call — from gettext-rs 0.8 an `unsafe` one —
and binds the domain only, which needs no locale: gettext reads it at each lookup.
`adw::init` follows it in `main`, and GTK sets the locale before it opens the display:
run with no display, the message that libadwaita would not start comes out in Russian
(checked). `Catalogue` does what `tr`'s backend did,
`dgettext` and `dngettext` with a context joined to its msgid by EOT as GNU's `pgettext`
joins them; a key that finds nothing comes back whole, and only its msgid is shown
(`without_context` — a unit test, since the tests' C locale finds nothing). The crate's
name no longer has to be the domain's: `tr`'s backend derived the domain from it.

**Extraction** (`po/update.sh`, invoked by `make pot`) needs `xtr` on top of gettext:

- Rust: `xtr` walks the module graph from `src/main.rs` and understands `tr!`.
- Blueprint: `xgettext --language=C` reads the `.blp` **directly**. `_("…")` and
  `C_("ctx", "…")` are C call syntax and `//` is a C comment, so the C scanner copes,
  and the source references then point at a file a translator can open. This imposes one
  rule on the markup: **string literals must use double quotes** — blueprint also accepts
  `'single quotes'`, which the C scanner reads as a character literal.
- The desktop file and the metainfo (`data/*.metainfo.xml.in`: what software centres
  and Flathub show) are read by xgettext as what they are — the metainfo by gettext's own
  ITS rules, which say its name, summary and description are translated — and merged back
  by `make` with `msgfmt --desktop` and `msgfmt --xml`. XML takes no `--` in a comment, and
  `msgfmt` refuses the whole file for one.
- There is no `POTFILES.in`. The Rust side comes from the module graph (a file no `mod`
  reaches is not compiled either) and the blueprint side from a glob, so neither list can
  go stale.
- Both halves are given the same hand-written header before `msgcat` merges them.
  Otherwise the two tools' headers differ and msgcat keeps both, wrapped in `#-#-#-#-#`
  conflict markers. xgettext still writes a header of its own, which is cut off after:
  told `--omit-header`, it takes the output for ASCII and drops every character that is
  not — "Find Files…" in the markup came out "Find Files".

**Measured, not assumed:**

- `LC_ALL=C.UTF-8 LANGUAGE=ru` shows **English**. glibc treats `C.UTF-8` as the C locale
  and then ignores `LANGUAGE` entirely. A real generated locale is required, which is why
  the GUI driver pins `LC_ALL=ru_RU.UTF-8` and fails early with `locale-gen` in the
  message when it is missing.
- Unit tests see the msgids. A process starts in the `C` locale and only GTK's
  initialisation leaves it — and that runs from `main()`, never under `cargo test`. So
  `format_file_size` asserts `"1.0 kB"`, deterministically, even on a machine with the
  Russian catalogue installed system-wide.

**Write whole sentences.** Russian has three plural forms and inflects nouns after a
verb, so a message assembled from parts cannot be translated. Use
`tr!("{n} item moved" | "{n} items moved" % n)` for counts, and a separate complete
string per branch instead of slotting a noun into a frame — `tr!("Delete the file
\"{}\"?")` and `tr!("Delete the folder \"{}\"?")`, not `"Delete {} ?"` plus
`"file"`/`"folder"`. Both patterns were in this code and both are gone.

**Two bugs that i18n exposed**, worth remembering as a class:

- `get_volume_icon` picked the icon by matching the *display name* (`name.contains("Домашняя")`).
  It now matches the URI. Deciding anything from translated text is a bug waiting for the
  first translation.
- `eject_volume` decided "the volume is busy" by matching a substring of a **localized**
  gio message. It now checks `IOErrorEnum::Busy` and keeps the substring only as a
  fallback.

**Where a user-facing message goes.** Three mechanisms, and the choice is not free:

- a **toast** for what needs no acknowledgement — `AppWindow::show_toast` from `app/`,
  `FilePanel::report_error` from `file_panel/`, which funnels into the same overlay;
- **`ui::error_dialog`** for what needs acknowledging or carries detail;
- **the log alone** only where the user can do nothing and the operation did not stop.

No branch that interrupts what the user asked for may end in `warn!` and nothing else.
F2 used to do exactly that on every failure — empty name, bad characters, name taken,
`rename` refused — so the button simply did not respond.

[ui.rs](src/ui.rs) exists because neither of the first two was reachable from a panel:
`show_toast` is a private method on `AppWindow` and `app` already depends on
`file_panel`, so reaching back inverts the dependency. That is why `volumes.rs` and
`connect.rs` grew `AlertDialog`s of their own. It is the first module in the interface
layer that is not an `impl AppWindow` block, and `mod ui;` in `main.rs` is load-bearing
twice over: without it the crate does not build, and `po/update.sh` walks the module
graph from `main.rs`, so a module nothing declares loses its translations in silence.

## Conventions

**Everything in the sources is English.** Comments, doc comments, Python docstrings,
`tracing` messages, `assert!`/`expect`/test exceptions — and the user-visible strings
too, which are the msgids. Russian lives in [po/ru.po](po/ru.po) and nowhere else.

Two exceptions a grep for Cyrillic will turn up, both deliberate:

- `sanitize_string_for_gtk`'s test uses `"Привет"` — non-ASCII input is the point of
  that case.
- One doc comment in [replace_dialog.rs](src/app/replace_dialog.rs) quotes a string that
  used to be assembled from fragments, to explain why it no longer is.

**The licence is GPL-3.0-or-later** — the text in [LICENSE](LICENSE), the notice in the
README, `license` in `Cargo.toml`, `gtk::License::Gpl30` in the About dialog. Every source
file opens with `SPDX-License-Identifier: GPL-3.0-or-later` in its own comment syntax
(after the shebang or the XML declaration where there is one), and a new file does too.
The dependencies' licences — MIT, Apache-2.0 and their combinations, Unicode-3.0 — all go
into a GPLv3 program; [deny.toml](deny.toml) lists the ones allowed, and `cargo deny check`
refuses any other.

**The code is rustfmt's** ([rustfmt.toml](rustfmt.toml): a width of 100, the `Max`
heuristics, which keep a short call on one line; the style is the edition's, 2024's, which
lays out a `tr!` with a long string too, where 2021's left it as written), and CI refuses
code it would change: run `cargo fmt` before a commit. The commits that formatted
everything are in [.git-blame-ignore-revs](.git-blame-ignore-revs), which GitHub's blame
reads by itself; locally, `git config blame.ignoreRevsFile .git-blame-ignore-revs`.
**A comment just above a `tr!` goes to the translators**: xtr takes the comment on the line
right before the line the macro is on. rustfmt moves lines, so after a large reformat
compare the `#.` notes in `po/grustyfm.pot` before and after — it once took a translator's
note away and put a code comment in.

- Main branch is `master`
- CI: GitHub Actions (`.github/workflows/rust.yml`) — `cargo fmt --check` as a job of
  its own; the build, `cargo clippy --all-targets -- -D warnings`, unit tests and a
  `msgfmt --check` of every catalogue, on Ubuntu, cached by `Swatinem/rust-cache`; and
  `cargo deny check` ([deny.toml](deny.toml): licences, RustSec advisories, duplicates,
  sources — an advisory that is not ours to fix goes into its `ignore` with the reason).
  **The toolchain is pinned to 1.94** in the workflow, so that a new release's lints turn
  nothing red; raise it by hand, with the local one. The workflow reads the repository
  and nothing more (`permissions: contents: read`). **The build runs on both Ubuntus**,
  24.04 and 26.04, named: `ubuntu-latest` became 26.04 in the autumn of 2026, and 24.04 was
  then built nowhere. **The GUI tests run there too**, as the commands above run them: the
  X11 run on both (`gui-x11`; 24.04's GTK 4.14 is what the suite was written against) and
  the Wayland run on 26.04 (`gui-wayland`, GNOME 50), its session's logs kept as an
  artifact when it fails. They are `continue-on-error` until they have been green a while.
- Hotkeys: F2=Rename, F3=View, F4=Edit, F5=Copy, Shift+F5=copy without the dialog (or,
  with `copy-at-once`, through it), F6=Move, Shift+F6=move without the dialog (or, with
  `move-at-once`, through it), F7=Create folder,
  F8 or Delete=Delete (into the wastebasket), Shift+F8 or Shift+Delete=delete permanently,
  past it (Total Commander's and Nautilus's), F9=a terminal in the panel's folder (Double
  Commander's); Tab=switch panel,
  Ctrl+H=hidden files, Ctrl+R=read the panel's folder again (Total Commander's), Alt+←/→=history, Ctrl+L or Alt+D=the path entry, Escape=back out of it, / or ~ in the list=start a path,
  Ctrl+Shift+H=the history window (Firefox's; Ctrl+H is taken), Ctrl+Z=undo the last
  file operation of this session, Ctrl+F3/F4/F5/F6=sort by name/type/date/size
  (Total Commander's; again to turn the order round), Menu or Shift+F10=the context
  menu, Ctrl+Shift+C=copy the paths of the marked rows or the cursor's (on "..", the folder's), Alt+Enter or
  Ctrl+I=properties (Total Commander's and Nautilus's), letters in the list=quick search
  (↑/↓ the other matches, Escape ends it, Enter opens what it found), Ctrl+F or
  Alt+F7=search the tree (GNOME's window manager keeps Alt+F7; Escape stops a search),
  Ctrl+?=the shortcuts window (GTK's own action, see below), Insert or Space=mark the row
  and go down (Total Commander's), Shift with the arrows, Page Up/Down, Home or End=mark
  what the cursor passes, Ctrl+A=mark everything, Ctrl+Shift+A=unmark everything,
  Num+ or Num−=mark or unmark the names that fit masks or a regular expression, Num*=turn
  the marks over (Total Commander's)
