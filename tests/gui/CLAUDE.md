# The GUI tests

*Part of the notes for working on GrustyFM, read when working in `tests/gui`; the rest is in [CLAUDE.md](../../CLAUDE.md) and [docs/dev](../../docs/dev).*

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
([runtime-dir.sh](runtime-dir.sh)), **once the session has ended and nothing is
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
    app.click("F7 Folder")                # or app.press("F7")
    dialog = app.wait_for_dialog("Create a new folder")
    app.type_into(app.find("text", root=dialog), "fresh")
    app.click("Create", root=dialog)
    assert app.exists("fresh")
```

**A test waits for what it expects, never for a time** — `_wait_until`, `App.enter` (Enter
on a row, back once the panel has read where it leads), `wait_for_new_listing`,
`wait_for_dialog`. A pause is left only before an assertion that nothing happened; anything
else was too short on a slow run and time thrown away on every other.
**And for what the application says, where it says it**: the disk is ahead of it. A file is
there while still empty, a moved one is there before its move is journalled for Ctrl+Z
(`_undo` waits for the operations), and a row read again is in no list until the next layout
(`row_cells` waits for it). Each passed here and failed in CI.

**A failure that comes only in CI is looked for on a slow machine**, and a CPU quota makes
one of this without loading it: at 45% of a core a session takes the time CI's does, so
several may go at once. It repeated one of the failures of CI at once, and a race it does
not hit is found by holding a process still (`SIGSTOP`) at the moment in question.

```bash
systemd-run --user --scope -p CPUQuota=45% tests/gui/wayland-session.sh pytest tests/gui/ -v -k undo
```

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

**The bus of a run has a home of its own** (`home_of_our_own` in
[runtime-dir.sh](runtime-dir.sh)). What D-Bus starts on demand gets the environment of the bus,
not the application's nor the shell's, and the bus had the developer's `HOME`: the shell asks for
the calendar, so a second evolution worked in the developer's `~/.cache/evolution` beside the
desktop's own, and tried to move the calendars' caches out of the way as nobody's; `goa-daemon`
took up the online accounts, and there was a second `dconf-service`. Only pytest itself has the
developer's home, which it may be installed in (`DEVELOPERS_HOME`). To look at a session, list
the `HOME` in `/proc/<pid>/environ` of whatever carries its `XDG_RUNTIME_DIR`.

**Two displays, one set of tests: the Wayland run and the X11 run.** Everything the tests
do through AT-SPI is the same on both; what is not — where keys and clicks go, where a
window is, how one is closed as its X button closes it — is
[display.py](display.py), chosen by `GRUSTYFM_GUI_DISPLAY`. The Wayland run is
what a GNOME 50 session is, where there is no X11 session at all; the X11 run is kept to
check the application still works where there is X. **The Wayland run is a headless GNOME
Shell of its own**, started by [wayland-session.sh](wayland-session.sh), which
says what each of its parts is for. Measured, not assumed:

- **Input is Mutter's RemoteDesktop API**: `NotifyKeyboardKeysym` for keys, modifiers
  held or not, and for the pointer `NotifyPointerMotionAbsolute`, which takes positions
  relative to a screen cast — so the session records the monitor (no frame is read), and
  that needs PipeWire and WirePlumber running in the session. One RemoteDesktop session
  serves the whole run.
- **WirePlumber runs with its `policy` profile, which touches no hardware.** With the usual
  one each run opened the machine's own sound card, and signed up with its bluetoothd, which
  is on the system bus and so shared. Three runs begun together brought the whole machine
  down (2026-12-22): a NULL pointer in the kernel's sound driver, `sof_ipc4_widget_setup`,
  called by a run's wireplumber — kdump had it. Whatever a session starts must be kept to
  what is its own: a bus and a runtime directory of its own do not keep it from `/dev`.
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
- **A window is on AT-SPI before it has the keyboard**, by 2 to 83 ms (measured, at 45% of
  a core). A key pressed at once was lost: Escape at a question that had just come up left
  it open, 12 times of 16. `wait_for_dialog` therefore waits for `ACTIVE` too, for a second
  at most — a window that opens behind another never has it.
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
  in an active window (`focus_row_of` in [mod.rs](../../src/file_panel/mod.rs)). On X11 the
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

**The wastebasket is gvfsd-trash's (`trash:///`), and the tests have one of their own.**
gvfsd-trash is D-Bus activated with the bus daemon's environment, not the application's, and
looks for the home trash in its `XDG_DATA_HOME`: with the developer's, it showed the
developer's trash. So the wrappers give the bus a data folder of the run's own
(`$runtime/data`, its `Trash/files` and `Trash/info` made at once: gvfsd-trash, up before the
first test, never noticed them made later) and hand it on in `GRUSTYFM_TEST_DATA_HOME`; the
driver gives the application that same folder as its `XDG_DATA_HOME` (`_fresh_data_home`),
emptied before each test — the trash item by item, moved out whole and deleted outside,
since gvfsd-trash warns its picture can no longer be trusted when something inside an item
changes, then `gio list trash:///` to have it look again (see `trash::settle`). Outside the
wrappers it is the test's HOME's, as before. gvfsd-trash also lists every mounted disk's own
trash — a stick's `.Trash-1000` — and a test that empties the wastebasket would empty it:
**`NEEDS_TEST_TRASH`** (`trash_isolated`) skips the wastebasket's tests unless under a
wrapper `trash:///` lists nothing at all as the run begins. CI has no such disk.
`App.trash_files()` and `trash_infos()` say where the home trash is. The **recent files** are GTK's list in the
home's data folder (`recently-used.xbel`, read by `GtkRecentManager` in the application),
which `App(recent=[…])` writes before the start, the last opened first. Neither the
wastebasket nor the recent files can be picked from the volumes dropdown over AT-SPI, so
the tests type `trash:///` and `recent:///` into the path entry, as a user may too.

**The disks are the tests' own too** ([disks.py](disks.py)). The volumes dropdown lists what
gvfs's `gvfs-udisks2-volume-monitor` says, and that asks the *system's* bus and the kernel,
which a session of its own does not hide: the application under test offered the developer's
disks and network mounts, one Enter from being opened or mounted. The wrappers put a service
file into `$runtime/dbus-1/services` (`disks_of_our_own`), the folder the bus looks in before
all others, and disks.py is started in that service's place: no disks at all until a test
says `with two_sticks() as sticks`, and a stick mounted when the test says `sticks.mount`.
**`NEEDS_TEST_DISKS`** skips such a test outside the wrappers, where a pick would mount a real
disk. With no way to test a mount, a change that crashed the application at every disk mounted
from the dropdown had passed the whole suite.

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

**A home on a server is a folder taken for one** (`App(silent_home=True)`, through
`GRUSTYFM_TEST_SERVER`): to mount NFS takes a right the tests have not. Its listing waits for
as long as a file `<home>.silent` stands beside it, which `App.home_answers()` removes; every
other question about the folder is answered at once. `App.threads()` names the application's
threads: what waits for a server has one of its own, called after what it does (`listing`).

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

**`App.close()` fails a test whose application ended by itself, panicked or had GTK write a
`CRITICAL`** (`criticals`): one that crashed after the test's last look at it used to pass. A
test that means the application to end says so by waiting for it (`wait_for_exit`,
`close_window_gracefully`); one that has failed already keeps its own reason, and what the
application said goes to stderr beside it.

**It sends SIGTERM**, which kills the process before GTK runs dispose — so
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

**The locale is pinned, not inherited, and it is no language's.** Tests look widgets up by
their visible label, so `App` starts the application in `C.UTF-8`, where the labels are the
msgids, the English in the sources: it comes with glibc, so there is nothing to generate or
to install, and a translator's change of wording breaks no test. They ran in `ru_RU.UTF-8`
until 2026-12-24, which asked for `sudo locale-gen` and a language pack, and would have asked
for more with every translation. **A test takes no locale from the machine**: the two that
are about what one brings — the order of the letters, and every catalogue in `po/LINGUAS`
reaching the screen — get `a_real_locale`, which `localedef` builds in a folder of the
tests' own, found through `LOCPATH`; `App(real_locale=…, language="ru")` is then the
interface in Russian. What to expect of a translation is read from its `.po`, never written
in a test.

**Why the X11 invocation is that baroque** ([x11-session.sh](x11-session.sh)) —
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
  application sets on the name's label (`marked`) and GTK hands on to the `table cell`. Not
  the cell's own `accessible-description` nor the box around the label: GTK 4.14 carries
  neither over to AT-SPI (measured). `focus_row` walks up or down, whichever way the row is
  in the list the keyboard is in — a row not on screen yet counts as below. It used to walk
  only down, and a test that had just changed something in the folder shown failed: the
  watch read that row again under the walking cursor, GTK gave the keyboard to the new row
  only at the next layout, and a press in between took the cursor past it for good.
  **`press(key, mods=…)` lets the modifiers go after every key**; `App.press_holding(
  ["shift"], "Down", "Down", "Up")` holds them throughout, as a hand does — the marks'
  Shift is tested both ways.
- **`App.selection_active()` is not "is anything marked".** It reads the `F3 View`
  button, which `update_button_states` disables when the row under the cursor is a
  directory or "..". To check that the app really takes what a test meant, press `F5` and
  assert the copy dialog opens — but first move one panel elsewhere: both panels start in
  the same directory, and a transfer into the folder the files already live in is refused
  with a toast, so F5 opens nothing. It reads `SENSITIVE`: until the quick search it read
  `ENABLED`, which GTK 4 never sets, so it answered False whatever was selected.
- **A file-list row's accessible name is every cell's text run together** —
  `'a.txt text 5 bytes 12:02 -rw-r--r--'` — so names are read off a row's first `table cell`,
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
  already-open menu closes if the button is activated again, so `_open_menu_of` looks first.
  **A toggle button that is down is `PRESSED`, never `CHECKED`**, a menu button's and a plain
  `GtkToggleButton` alike, on GTK 4.14 and 4.22 (measured). Two of the menus were looked at for
  `CHECKED`: opening an open one closed it, and the test passed only if it pressed an item
  before the menu was gone.
- **The path entry is driven through Ctrl+L, not through AT-SPI** (`App.go_to`). Over
  AT-SPI alone it cannot be — measured all three ways: its `activate` action reports
  success and emits nothing, `Atspi.Component.grab_focus` raises `atspi_error`, and its
  extents come back at (0, 0), so there is nowhere to click either. But Ctrl+L sent through
  XTEST gives it the keyboard, `set_text_contents` then works as it does in any dialog,
  and an XTEST Enter activates it. So it needs `NEEDS_KEYBOARD`. *Reading* it is
  `panel_path()`. Shift+Tab does **not** get there — tried first, and Enter went elsewhere.
- **A `GtkListBoxRow` carries no accessible action and no extents either** (0, 0, like
  everything else here). That is why the network menu and the bookmarks are boxes of flat
  **buttons** ([connect.rs](../../src/file_panel/connect.rs),
  [bookmarks.rs](../../src/file_panel/bookmarks.rs)) and not `GtkListBox`es — the bookmarks were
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
  a hidden window about; see the shortcuts window in [windows-and-dialogs.md](../../docs/dev/windows-and-dialogs.md). A **node**
  that goes between being listed and being read — a row its list has just replaced —
  raises another code, 1 ("no interface Accessible on the object"), which failed a walk
  of the tree one full run in a few on either display; the walks skip such a node and
  what was under it (`gone` in the driver), and still raise the application's. What a walk
  has found is read after it, and may go in between just the same — a column header did, its
  columns put back in order, and failed a run in CI: so what reads several nodes is begun
  again whole (`_read_whole`), and `_wait_until` takes it for "not yet". A new reader of
  the driver's gets that decorator, unless it presses something: a press is not to be made
  twice. **GTK 4.14
  says code 0 of every node in a window that is closing**: a search from `app_root()` begun
  at once after the F5 dialog's "Copy" went into that dialog, every time on 24.04 —
  two tests failed so in their first CI run. Below a walk's root code 0 is therefore skipped
  too; at the root it is still raised, and a polling search meets a crash there at its next
  look.
- **A `GtkSpinner` does not appear in the AT-SPI tree of GTK 4.14 at all**, visible or not —
  during a read the only node that shows up is the scroll bar. In 4.22 it is a "progress
  bar". So a test asks `App.busy_spinners()`, which says None where they cannot be seen, and
  goes on without them there: two tests written on 26.04 waited for one and failed in CI on
  24.04. How it looks was verified by recording the screen with `ffmpeg -f x11grab` while a
  slow read ran and looking at the frames. A single `import -window root` is too slow for
  this (~0.8 s per shot) and misses windows shorter than that.
- **The tree walks stop at a depth, and a popover's contents are past it.** `find`,
  `find_all` and `click` default to `SEARCH_DEPTH` (12), which covers the main window;
  anything inside a popover needs `depth=POPOVER_DEPTH`. This is not theoretical — wrapping
  each network-menu row in a box to hold its forget button pushed every server one level
  down, and the menu then read back as empty rather than as an error.
- **A `GtkMenuButton` with no label takes its accessible name from what its popover
  holds.** The network button came out called "Connect to server…", and with servers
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
  label of its own.
- **An `adw::SwitchRow` is a `list item` on GTK 4.14 and a `check box` on 4.22, and it carries
  the state itself** — measured on the preferences dialog. The box in it is a `check box` on
  both, and both go by the row's title: a title asked for as a `check box` finds one that can
  be flipped, and whether it is greyed is asked of the row (`_option` and `_flip_option` in
  the tests, for F5's options). The row holds two `label` children (title and subtitle) and a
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
  `AdwEntryRow` is a `list item` named by its title twice ("As a number As a number") holding a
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
- **The quick search's field is a `text` as well**, named "Quick search" — the path
  entries have no name, and `App.path_entry` leaves it out by that. While hidden it is not
  in the tree at all; `App.quick_search()` reads it as `(text, found)`, nothing found being
  `INVALID_ENTRY`, which the field sets along with its red.
- **A modifier held while the test looks is `App.hold(["shift"])`**, a `with` block: down
  before it, let go after it whatever happened inside. That is how the context menu's
  "Delete permanently" and the F8 button's tooltip are read — a tooltip is the widget's
  AT-SPI *description*, and GTK keeps it in step while it changes.
- **A widget's place on the screen is `App.widget_point(node)`, on Wayland only**
  (`widget_points_supported()`): the shell gives the window's frame, AT-SPI the widget's
  place in it. On X11 under Xvfb and openbox GTK 4.22's `WINDOW` extents are 17–18 pixels
  off the X window's geometry (measured on the F8 button), so the tests that click a
  toolbar button with the mouse — Shift+click on F8, Shift+click and Ctrl+click on F5
  and F6 — are skipped there, and were checked by hand on X11 with that offset added.
- **libadwaita's `AlertDialog` is a window named by its heading** when its parent is no
  `AdwWindow`, as the main window is not: `wait_for_dialog('Delete the file
  "a.txt" permanently?')` finds it. Over an `AdwWindow` it is a sheet inside it, no window at all.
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
- **A drag out of another program is out of [another_program.py](another_program.py)**, a
  window that is all one GTK drag source and deletes its files when told they were moved, as
  GTK has a source do. `with app.another_program("alpha.txt") as (point, heard)` puts it over
  the left panel (`display.place`) and gives the point to drag from; `heard()` is what it was
  told, "moved" or "kept". The window is there before the pointer is known to be over it, and a
  button pressed in between is nobody's — one Wayland run in two — so the program says when it
  has seen the pointer, and the driver nudges it until then.
- **The search dialog is driven over AT-SPI as it stands** (`App.search`), deeper than a
  popover (`DIALOG_DEPTH`). An `AdwEntryRow`'s `text` is named by its title; a switch is a
  `check box` with a `toggle` action — an `AdwExpanderRow`'s enable switch too, named by
  its title and, once open, its rows' titles after it; an `AdwSpinRow` is a `text` named
  by its title with a `spin button` inside that takes `Value.set_current_value`. The
  units' `DropDown`s and the calendar are not driven: the defaults (megabytes, days) do,
  and "between dates" is the unit tests'. The results' line is a `label` holding
  "Found:", in the tree only while a panel shows results (`search_statuses`). The
  calendar was checked by hand: a click on the day already selected — today — emits no
  `day-selected`, and is caught by its cell on the press.
- **A copy or a move is waited for through the header bar's button**, not a window: it
  opens none. The button ("File operations") is in the tree only while shown — half a
  second into an operation, and for three seconds after the last with "All operations
  are done" as its description — so `App.wait_for_operations_done()` takes either that
  description or the button staying away long enough that one still going would have
  brought it up. The list's buttons are named "<action>: <operation>" ("Pause: Copying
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
  [copy_manager.rs](../../src/copy_manager.rs), a sleep between blocks in slices of 5 ms, each
  followed by the checkpoint that parks a pause and takes a cancellation); a file under a
  megabyte waits nanoseconds, and the tests of small copies are not held. The operations that
  go by the entry — deletions, into the wastebasket or past it, items put back, links, an
  undo — are held the same way (`App(entry_pace=…)`, through
  `GRUSTYFM_TEST_ENTRIES_PER_SECOND`, `Steps` in
  [progress_dialog.rs](../../src/progress_dialog.rs)): three hundred files here go in a few
  hundredths of a second. The test of putting back plants the items straight into the test's
  trash, a `.trashinfo` and a file each, and lists `trash:///` for gvfsd-trash to see them.
  `App.request_close()` asks the window to close without waiting for the process, for the
  question it puts up first.
  **Run in parts at once, the suite wants its files in memory**: the tests of the big copy
  stand together, so that the parts come to them at the same moment, 3 GB each. On a disk —
  a container's `/tmp` — everything stood still for seconds, the application's main thread
  included, and the tests about there failed, another few each time ("open: []", "shows no
  main window"). With `/tmp` itself a tmpfs none did. Not `TMPDIR` pointed at one elsewhere:
  the tests of a share look for its folder under `/tmp`, and those of the wastebasket fail
  there too.
- **The volumes `DropDown` cannot be driven through AT-SPI.** It shows up as role
  `combo box` with no actions, its popover contents never appear in
  the tree — not even after opening it with a real XTEST mouse click — and its extents
  come back as `(0, 0)`. Two things are reachable:
  - **What it says.** The `GtkDropDown` template declares itself `labelled-by` the item
    on its button, so the combo box's accessible *name* is the selected volume's text —
    `App.volume_label(side)`, which is what
    `test_the_volumes_dropdown_names_where_the_panel_is` asserts.
  - **A pick, by keys**: `App.pick_volume` goes to it from the path entry by Shift+Tab, opens
    it by Space and walks the rows blind, `End` being the last. Which rows there are is known
    only because the disks are the tests' own (below), and it refuses to run where they are not.
    The eject buttons in the rows are still for a hand and a physical drive.
