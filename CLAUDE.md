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
    replace_dialog.rs — the question about a file or a folder of the same name there already
    link_ops.rs      — making links from the menu of files: the dialog's answer, an operation
    opening.rs       — what other programs hand over (`grustyfm <path>`): to the panels there are
    window_state.rs  — the window's size and the divider between the panels, kept between runs
    mark_group.rs    — Num+, Num−, Num*: a group marked by its names, the dialog that counts it
    skip_question.rs — the question about what a copy cannot read, and the list at the end
    operations_view.rs — the header bar's button of the operations, their list, the close question
    delete_ops.rs    — deleting: into the wastebasket or past it, and the question before
    shortcuts.rs     — the keyboard-shortcuts window (GTK's, built when asked for)
    history_window.rs — the history window: visits and file operations, one timeline
    undo.rs          — undoing a file operation, as an operation: Ctrl+Z, a toast's button, the history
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
  fingerprint.rs     — what a copy was like when made, one number for a tree: undoing checks it
  traces.rs          — how a copy left each thing it made: F6, a stop and undoing know it by that
  placed.rs          — where this program has put something, in order: an answer older than that is
                       out of date
  links.rs           — links from the menu: where one may be made, what a symbolic one holds
  state_file.rs      — the files in $XDG_STATE_HOME/grustyfm, written a moment late, 0600
  trash.rs           — the wastebasket, gvfs's trash:///: what it holds, a path's place in it,
                       putting back, deleting for good — for its panel and for undoing
  mounts.rs          — what /proc/self/mounts says: which mount points are far away, and what is
                       mounted inside a folder
  gfile.rs           — every file operation on a path, through GIO (local and gvfs alike)
  copy_plan.rs       — one walk of the source tree: what a copy will do
  transfer_look.rs   — what the questions before a copy or a move go by: one look, off the main thread
  merge.rs           — what a merge finds already in the folder it pours into, and does with it
  copy_manager.rs    — carrying a copy plan out, with progress
  unreadable.rs      — what a copy cannot read: its thread asks whether to go on without it, and waits
  deletion.rs        — deleting: into the wastebasket by the item, past it one walk and each entry
  within.rs          — the way down a tree already walked, by open folders: a link put in a
                       folder's place meanwhile leads a deletion or a change of permissions nowhere
  operations.rs      — the operations in the background: the queue by disks, sleep held off, the dock
  progress_dialog.rs — an operation's counters, and its detailed window (a view, not modal)
  aside.rs           — calls to a server or a far disk, made so that they can be let go; how long
                       a cancelled operation waits to clear up after itself
  in_turn.rs         — what is far away in a folder of this machine's: a thread a place, a moment's wait
  attributes.rs      — a file's extended attributes and access lists, carried by a copy and a move
  thread_pool.rs     — the shared pool short tasks run in, and threads of their own for the rest
  ui.rs              — dialog helpers both `app/` and `file_panel/` can reach
  utils.rs           — helper functions (incl. format_file_size, path_exists)
  i18n.rs            — finding and binding the message catalogue, tr!'s translator
data/                — GSettings schema, the desktop file and the AppStream metainfo (their text
                       through po/)
po/                  — translations: grustyfm.pot, ru.po, LINGUAS, update.sh
tests/gui/           — GUI tests via AT-SPI (Python), and their notes in a CLAUDE.md of their own
docs/dev/            — the architecture notes by topic (see "Architecture" below)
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
                     # (clippy.toml adds a rule of ours: see "What holds everywhere")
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

Two layers. The unit tests need nothing. The GUI tests need no locale generated and no
language pack: they run in `C.UTF-8` and look for the English in the sources, whatever
languages there are translations into — see "the locale is pinned" in tests/gui/CLAUDE.md.

```bash
cargo test                                  # unit tests, headless
env -u DBUS_SESSION_BUS_ADDRESS cargo test  # ...as CI runs them: no session bus

# GUI tests on Wayland — a headless GNOME Shell of their own, full set, ~25 min → 356 passed.
# What a GNOME 50 session is; see "the Wayland run" in tests/gui/CLAUDE.md.
tests/gui/wayland-session.sh pytest tests/gui/ -v

# GUI tests on X11 — the legacy run, full set, ~26 min → 351 passed, 5 skipped (clicks on
# toolbar buttons, whose place on the screen only the Wayland run knows:
# `widget_points_supported`).
# The runtime directory of its own is what the archive tests need; on 24.04 the single
# test it costs is the external previewer's, on 26.04 none. See "two runs, not one" there.
tests/gui/x11-session.sh pytest tests/gui/ -v

# ...and on 24.04 the previewer test, which needs the real runtime directory, ~40 s → 2 passed
env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \
  dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v -k previewer'

# GUI tests — quick, ~12 s, on the live session
pytest tests/gui/ -v
```

**The GUI tests have notes of their own**, [tests/gui/CLAUDE.md](tests/gui/CLAUDE.md):
the driver, the two runs and why each part of them is there, and what AT-SPI does and
does not give — Claude Code reads it when it works in `tests/gui`; read it before
changing a test or the driver. Checking a real device or an online drive with
`gvfs_probe` is in [docs/dev/remote-and-archives.md](docs/dev/remote-and-archives.md).

## Architecture

The notes are by topic in [docs/dev](docs/dev), each read when its part is worked on:

- [Windows, dialogs and keys](docs/dev/windows-and-dialogs.md) — The widgets and how they
  are built and taken down, the two kinds of dialog, the window kept as it was closed, the
  shortcuts window, and which key controller takes which key.
- [Threads and I/O](docs/dev/threads-and-io.md) — What runs where: the shared pool and
  threads of their own, asynchronous reads, D-Bus on the main loop, the spinner, and how
  results come back to the main thread.
- [File operations](docs/dev/file-operations.md) — Copying, moving, deleting, links and
  checksums: the plan, GIO underneath, how a file is written, replacing and merging, the
  operations in the background, F5 and F6.
- [Archives, servers and the administrator](docs/dev/remote-and-archives.md) — Places
  reached through gvfs: an archive as a folder, servers and Google Drive, and admin:/// —
  and checking a real device or online drive with gvfs_probe.
- [Navigation](docs/dev/navigation.md) — Where a panel stands and how it gets there: the
  path entry, completion, the history of places, breadcrumbs, bookmarks, the volumes
  dropdown, the folder watched.
- [The file list](docs/dev/file-list.md) — What a panel shows and what is done in it:
  columns, sorting, the cursor and the marks, groups, the context menu, the quick search,
  drag and drop.
- [The wastebasket, the recent files and the search](docs/dev/lists.md) — Lists that are no
  plain folder: the wastebasket as a place, the recent files, and a search of the tree whose
  results stand in the panel.
- [The desktop around it](docs/dev/desktop.md) — What goes to and comes from the rest of the
  desktop: the previewer, the terminal, activation tokens, being the file manager, the
  properties and permissions windows.
- [Internationalisation](docs/dev/i18n.md) — why the C library's gettext, one domain reached
  two ways, the extraction, what was measured.

**What holds everywhere**, each a lesson paid for once; the reasons are in the notes named:

- **Nothing that can wait without bound goes into the shared thread pool** — an operation,
  a walk of unknown size, a call that a server may never answer: each has a thread of its
  own (`thread_pool::spawn_own`, or `spawn_for` where the path says which). One such task
  starves every listing, in silence. See [Threads and I/O](docs/dev/threads-and-io.md).
- **Nothing on the main thread asks the disk about a path that may be a server's** —
  `exists()`, `is_dir()`, a synchronous GIO call: a hung mount freezes the window. The
  answer is asked off it, and the panel goes back if it is no.
- **"No answer" is not "no"**: after a cancellation `gfile::exists` says no. What deletes or
  reports by it asks `gfile::absent`, or looks at the error. A cancellation is waited for no
  longer than a moment, whatever the server does ([aside.rs](src/aside.rs)); see
  [Threads and I/O](docs/dev/threads-and-io.md).
- **Every file operation goes through GIO** ([gfile.rs](src/gfile.rs)), and a file GIO
  hands back is named with `gfile::path_of`, never `path()`, which an `admin://` file does
  not have. See [File operations](docs/dev/file-operations.md).
- **Nothing is written over or deleted unless the user answered about it**, and only while it
  is still what they were shown: the answer carries it (`Info::still`), and everything else is
  made only as new. A path is not the thing: a deletion looks at it once more right before
  (`Within::delete`, `Info::is`), and never goes by the path alone; nor is what stands at a
  copy's path the copy, unless it is as the copy left it ([traces.rs](src/traces.rs)); and
  another disk mounted inside a folder is not the folder's (`mounts::inside`). A name may be
  another's place too — FAT does not tell the case of letters. See [File
  operations](docs/dev/file-operations.md).
- **A dialog whose answer carries an operation answers when it is closed**, and a modal one
  closes before its answer runs. A question is made by `ui::question`, never by hand: the
  libadwaita of Ubuntu 24.04 says nothing of one closed by Escape. See
  [Windows, dialogs and keys](docs/dev/windows-and-dialogs.md).
- **No window is kept hidden**: GTK 4.14 crashes under any AT-SPI client with one about.
- **No walk over a tree is recursion**: a deep tree overflowed the thread's stack.
- **Every listing of a folder through GIO goes through `gfile::listing`**, which passes over
  the names no file can have: an archive's `..` walked a copy round gvfs's mounts for as long
  as memory lasted. `clippy.toml` refuses `enumerate_children` anywhere else. See
  [Archives, servers and the administrator](docs/dev/remote-and-archives.md).
- **Nothing is decided from translated text**, and a module nothing declares in `main.rs`
  loses its translations (see Internationalisation below).

## Internationalisation

gettext, through [gettext-rs](https://crates.io/crates/gettext-rs) and the `tr!` macro.
The msgids are English; `po/ru.po` holds the Russian. Adding a user-visible string means
wrapping it in `tr!` (or `_()` in `.blp`), running `make pot`, and filling in the new
`msgstr`.

The why and the how of the catalogue — the C library, one domain, the extraction,
what was measured — are in [docs/dev/i18n.md](docs/dev/i18n.md).

**Write whole sentences.** Russian has three plural forms and inflects nouns after a
verb, so a message assembled from parts cannot be translated. Use
`tr!("{n} item moved" | "{n} items moved" % n)` for counts, and a separate complete
string per branch instead of slotting a noun into a frame — `tr!("Delete the file
\"{}\"?")` and `tr!("Delete the folder \"{}\"?")`, not `"Delete {} ?"` plus
`"file"`/`"folder"`. Both patterns were in this code and both are gone.

**Where a user-facing message goes.** Three mechanisms, and the choice is not free:

- a **toast** for what needs no acknowledgement — `AppWindow::show_toast` from `app/`,
  `FilePanel::report_error` from `file_panel/`, which funnels into the same overlay. Made
  by `ui::toast` and nowhere else (`clippy.toml` refuses it): libadwaita reads a toast's text
  as markup unless told not to, and one about a folder `R&D` came up empty. A preferences
  row does the same — `use_markup(false)` on any that shows a name or an error;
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

**No name of a person's or an organisation's own goes into the repository** — a server, a
login, a home folder, a project or a tool of somebody's work: examples say `example-server`,
`user@example-server`, `/home/u/projects`. Those that were in it were taken out of the whole
history, which was written anew for it (2026-12-17 and 2026-12-23).

**Everything in the sources is English.** Comments, doc comments, Python docstrings,
`tracing` messages, `assert!`/`expect`/test exceptions — and the user-visible strings
too, which are the msgids. Russian lives in [po/ru.po](po/ru.po) and nowhere else.

Cyrillic is right in two places, and a grep for it should turn up nothing else:

- **in what a test feeds the code** or finds in the interface, where letters past ASCII are
  the point: names of files, texts searched. Not a label: the GUI tests look widgets up by
  the English ones;
- **quoted, in a comment or a note** — a letter, a word, a label as the screen has it — where
  the note is about that very text: "ё" between "е" and "ж", "1,5 КБ".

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
  **A push stops the run of the one before it** (`concurrency`), and one of notes alone
  (`**.md`, `docs/**`) starts none.
  **The toolchain is pinned to 1.94** in the workflow, so that a new release's lints turn
  nothing red; raise it by hand, with the local one. The workflow reads the repository
  and nothing more (`permissions: contents: read`). **The build runs on both Ubuntus**,
  24.04 and 26.04, named: `ubuntu-latest` became 26.04 in the autumn of 2026, and 24.04 was
  then built nowhere. **The GUI tests run there too**, as the commands above run them: the
  X11 run on both (`gui-x11`; 24.04's GTK 4.14 is what the suite was written against) and
  the Wayland run on 26.04 (`gui-wayland`, GNOME 50), its session's logs kept as an
  artifact when it fails. A test that fails there fails CI, as the build does.
- Hotkeys: F2=Rename, F3=View, F4=Edit, F5=Copy, Shift+F5=copy without the dialog (or,
  with `copy-at-once`, through it), F6=Move, Shift+F6=move without the dialog (or, with
  `move-at-once`, through it), F7=Create folder,
  F8 or Delete=Delete (into the wastebasket), Shift+F8 or Shift+Delete=delete permanently,
  past it (Total Commander's and Nautilus's), F9=a terminal in the panel's folder (Double
  Commander's), F10=the main menu (GTK's own key for it, `primary` in the markup); Tab=switch panel,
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
