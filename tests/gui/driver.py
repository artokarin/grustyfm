# SPDX-License-Identifier: GPL-3.0-or-later

"""The driver for grustyfm's GUI tests, over AT-SPI.

The application is started with an isolated HOME, so both panels open in a prepared
directory and the starting state is deterministic.

Two displays, one set of tests (see display.py). On Wayland, under a headless GNOME
Shell — what a GNOME 50 session is::

    tests/gui/wayland-session.sh pytest tests/gui/ -v

On X11, the legacy run, keyboard scenarios included::

    tests/gui/x11-session.sh pytest tests/gui/ -v

A quick run on the live session (the keyboard tests skip themselves)::

    pytest tests/gui/ -v

The Wayland wrapper explains itself. Why the X11 one, x11-session.sh, looks like that —
every part was measured, none of it inferred from the documentation:

* ``GDK_BACKEND=x11`` (set by the driver itself) is required. With ``WAYLAND_DISPLAY``
  merely unset, GTK still finds the ``wayland-0`` socket in ``XDG_RUNTIME_DIR`` and
  connects to the real compositor — the window goes to the real screen, bypassing Xvfb.
* ``dbus-run-session`` is needed because the AT-SPI registry injects keys through XTEST
  on its own display. The registry of the main session sits on :0 and cannot reach Xvfb.
* A window manager is needed: without one GTK never treats the window as active, no
  widget holds focus and the arrow keys go nowhere. When a WM is present, though, the
  X focus must be left alone — you would land on the frame the WM reparented the window
  into and thereby steal focus from the application (see :meth:`App._ensure_x_focus`).
* Headless does not work at all: under ``GDK_BACKEND=broadway`` GTK4 creates no AT-SPI
  context (it does so only for X11/Wayland) and the application is invisible to the
  driver.
* A runtime directory of its own (``XDG_RUNTIME_DIR``) is what makes the archive tests
  work, and it has to be set **outside** ``dbus-run-session``, not by this driver. gvfsd is started by D-Bus
  activation and therefore inherits the environment of the *bus daemon*, not of the
  application that asked for it — so a variable set for the application alone never
  reaches it. gvfsd-fuse mounts at ``$XDG_RUNTIME_DIR/gvfs``, and the fresh session's copy
  cannot take the real one (the login session already holds it, and the mount is refused
  with "Permission denied"), leaving an archive mounted with no local path to reach it by.
  Without the variable the archive tests skip themselves; see :func:`gvfs_dir`.

Marking files: the list (``ColumnView``, role ``tree table``) exposes no ``Selection``
interface, the ``Table``/``TableCell`` interfaces do not exist in GTK 4.14 at all, and a
row's only action is ``listitem.scroll-to``. Nautilus behaves identically — this is a
GTK4 gap, not a defect of this application. Hence marks are made with keys
(:meth:`App.mark_current_row`, ``Insert``) and read off the name cell's description
(:meth:`App.marked_rows`), and the cursor position is read through :meth:`App.focused_row`
from the ``FOCUSED`` state. With nothing marked the operations take the row under the
cursor, so most tests need no marks at all.
"""

import contextlib
import functools
import glob
import os
import pathlib
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.parse
import typing
import zipfile

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

import display  # noqa: E402

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BINARY = os.path.join(REPO_ROOT, "target", "debug", "grustyfm")
APP_ID = "io.github.artokarin.GrustyFM"
SCHEMA_SOURCE = os.path.join(REPO_ROOT, "data", f"{APP_ID}.gschema.xml")

# Settings every test starts with, unless it asks for something else.
#
# The external previewer is turned off because the tests assert on the built-in viewer's
# window. Its default is on, and under ``dbus-run-session`` the fresh bus can see the
# system-wide org.gnome.NautilusPreviewer.service — so on a machine with gnome-sushi
# installed F3 would really start Sushi and the viewer window would never appear.
#
# The breadcrumbs are pinned off, though their default is on: in their place the path
# entry is a hidden page of a stack, and `panel_path` reads the entry. A test that wants
# them asks for them.
#
# Copies and moves run in the background, which is not their default: by default each
# shows its progress window, modal. The tests written for operations in the background
# wait on the header bar's button and expect no window; those of the window in front ask
# for it with "false".
DEFAULT_SETTINGS = {
    "use-external-previewer": "false",
    "path-breadcrumbs": "false",
    "copy-in-background": "true",
    "move-in-background": "true",
}

# The locale the application is started in: the untranslated interface, the msgids in the
# sources themselves. It comes with glibc, so there is nothing to generate or to install,
# whatever languages there are translations into.
C_LOCALE = "C.UTF-8"
# The one a test about languages builds for itself; see `build_real_locale`.
REAL_LOCALE = "en_US.UTF-8"

# A fresh D-Bus session starts gvfs and the portals from scratch — that takes ~30 s
STARTUP_TIMEOUT = 90.0
# Dialogs and panel refreshes happen asynchronously
ACTION_TIMEOUT = 5.0
POLL_INTERVAL = 0.1

# How deep the tree walks go. Deep enough for everything in the main window, and cheap
# because it stops there: the popovers hang off it and are deeper still.
SEARCH_DEPTH = 12
# What a popover's own contents need. A menu item is around a dozen nodes down as it is,
# and a row that holds two widgets — an item and the button that removes it — is one more.
POPOVER_DEPTH = 20
# How deep a context menu's items are: the menu hangs from the file list, itself deep in
# the window, and each item sits in a stack, a box and a section of its own.
MENU_DEPTH = 40
# What a menu's items are called, by kind: a plain item, a check item (a setting's switch).
MENU_ITEM_ROLES = ("menu item", "check menu item", "radio menu item")
# The accessible name of the field under a list that shows what a quick search has typed.
QUICK_SEARCH = "Quick search"
# What a marked row's name cell says of itself, as its description.
MARKED = "marked"
# The search of the tree: its dialog's title, and what the line under the results says
# while it runs and once it has found something.
SEARCH_DIALOG = "Find Files"
SEARCH_BUTTON = "Find files"
SEARCH_FOUND = "Found:"
SEARCH_RUNNING = "searching"
# How deep the search dialog's rows are: a box, a group, a list, the row and its boxes —
# and an expander's rows are a list deeper again.
DIALOG_DEPTH = 30
# The lock button on each panel's top row: the folder as the administrator. A toggle button,
# named in the markup. No test presses it — pkexec would ask the developer's own desktop.
ADMIN_BUTTON = "As the administrator"
# The button between the history's and the path on each panel: the folder read again.
REFRESH_BUTTON = "Refresh"

# The X11 keysyms for press(). F7 = 0xFFC4 was confirmed by experiment.
KEY = {
    "F1": 0xFFBE, "F2": 0xFFBF, "F3": 0xFFC0, "F4": 0xFFC1,
    "F5": 0xFFC2, "F6": 0xFFC3, "F7": 0xFFC4, "F8": 0xFFC5,
    "Tab": 0xFF09, "Return": 0xFF0D, "Escape": 0xFF1B,
    "Up": 0xFF52, "Down": 0xFF54, "Left": 0xFF51, "Right": 0xFF53,
    "F9": 0xFFC6, "F10": 0xFFC7, "Menu": 0xFF67, "Home": 0xFF50, "End": 0xFF57,
    "space": 0x0020, "Insert": 0xFF63, "Delete": 0xFFFF,
    "BackSpace": 0xFF08,
    "slash": 0x002F, "asciitilde": 0x007E,
    # The keypad's: Num+, Num− and Num* mark a group, as in Total Commander.
    "KP_Add": 0xFFAB, "KP_Subtract": 0xFFAD, "KP_Multiply": 0xFFAA,
    # "?" is a shifted key on the usual layouts, so it goes with mods=["ctrl", "shift"]
    "question": 0x003F,
}
# Every lower-case letter and every digit is its own keysym, which is its code point.
KEY.update({char: ord(char) for char in "abcdefghijklmnopqrstuvwxyz0123456789"})

MODIFIER = {"ctrl": 0xFFE3, "shift": 0xFFE1, "alt": 0xFFE9}

_atspi_ready = False


def _ensure_atspi():
    global _atspi_ready
    if not _atspi_ready:
        Atspi.init()
        _atspi_ready = True


def build_real_locale(folder):
    """Builds a locale in `folder` for `App(real_locale=folder)`, and says whether it could.

    `localedef` needs no rights for it and nothing generated on the machine, only the
    sources of the locales, which on Ubuntu are in the package `locales`. English stands
    for them all: the order of the letters is the same table's in nearly every one, and
    `App(language=…)` puts the interface into any language there is a catalogue for."""
    built = os.path.join(folder, REAL_LOCALE)
    try:
        subprocess.run(
            ["localedef", "-i", "en_US", "-f", "UTF-8", built], capture_output=True, timeout=60, check=False
        )
    except (OSError, subprocess.SubprocessError):
        return False
    # Its exit status is not zero for a mere warning too.
    return os.path.exists(os.path.join(built, "LC_COLLATE"))


def _schema_dir():
    """The directory build.rs compiled the GSettings schema into.

    A debug build finds its schema there when the application is not installed
    system-wide (see src/settings.rs), and ``gsettings`` has to be pointed at the same
    place to seed a value. Several stale ``out/`` directories from earlier builds sit
    alongside the current one, so the copy of the schema each of them holds is compared
    against the source — that identifies the current build without relying on mtimes.
    """
    with open(SCHEMA_SOURCE, "rb") as fh:
        current = fh.read()

    matches = []
    for out in glob.glob(os.path.join(REPO_ROOT, "target", "debug", "build", "grustyfm-*", "out")):
        copied = os.path.join(out, f"{APP_ID}.gschema.xml")
        if not os.path.exists(os.path.join(out, "gschemas.compiled")):
            continue
        try:
            with open(copied, "rb") as fh:
                if fh.read() == current:
                    matches.append(out)
        except OSError:
            continue

    if not matches:
        raise RuntimeError(
            "no compiled GSettings schema matching data/ under target/debug/build. "
            "Build the debug binary first: cargo build"
        )
    return max(matches, key=os.path.getmtime)


# The data folder the wrappers give the session's bus, where gvfsd-trash looks for the home
# trash (tests/gui/x11-session.sh, wayland-session.sh): None outside them.
TEST_DATA_HOME = os.environ.get("GRUSTYFM_TEST_DATA_HOME")


def trash_isolated():
    """Whether the wastebasket the tests see is theirs alone: under the wrappers, and with
    nothing in `trash:///` from anywhere else. gvfsd-trash lists every mounted disk's own
    trash besides the home one — a stick's `.Trash-1000` on the developer's machine — and a
    test that empties the wastebasket would empty that too. Asked once the session is up,
    while the run's own trash is still empty."""
    if TEST_DATA_HOME is None:
        return False
    try:
        listed = subprocess.run(
            ["gio", "list", "-a", "standard::target-uri", "trash:///"],
            capture_output=True, text=True, timeout=30,
        )
    except (OSError, subprocess.TimeoutExpired):
        return False
    return listed.returncode == 0 and not listed.stdout.strip()


def _fresh_data_home(home):
    """The application's XDG_DATA_HOME for a test, emptied of what an earlier test left.

    Under the wrappers it is the session's own, the bus's: gvfsd-trash, which shows the
    wastebasket through `trash:///`, is started by D-Bus with the bus's environment, and
    looks for the home trash in that one folder only — the application's trash has to be
    there for the wastebasket to show it. A test's own folder would have been the
    developer's for gvfsd-trash. So it is shared by the tests of a run, one after another,
    and emptied before each: all of it but gvfs's metadata, which its daemon keeps open,
    and the trash's own folders, which gvfsd-trash watches — they are emptied instead.
    Outside the wrappers it is the test's HOME's, as it always was.
    """
    if TEST_DATA_HOME is None:
        return os.path.join(home, ".local", "share")
    for name in os.listdir(TEST_DATA_HOME):
        path = os.path.join(TEST_DATA_HOME, name)
        if name == "gvfs-metadata":
            continue
        if name == "Trash":
            # Each item moved out of the trash whole, then deleted: gvfsd-trash takes an item
            # going in or out, and warns that its picture of the trash is no longer to be
            # trusted when something inside one changes — a folder emptied where it lies.
            scratch = tempfile.mkdtemp(prefix="grustyfm-emptied-")
            for part in ("files", "info", "expunged"):
                inner = os.path.join(path, part)
                for entry in os.listdir(inner) if os.path.isdir(inner) else []:
                    os.rename(os.path.join(inner, entry), os.path.join(scratch, f"{part}-{entry}"))
            _remove_tree(scratch)
            # And gvfsd-trash told to look again, as the application tells it after anything
            # goes out (trash::settle): until then, an item of a name it had seen go was
            # not seen to come.
            subprocess.run(["gio", "list", "trash:///"], capture_output=True, timeout=30)
            continue
        _remove_entry(path)
    return TEST_DATA_HOME


def _remove_entry(path):
    """Removes a file, a link as a link, or a folder with all in it."""
    if os.path.islink(path) or not os.path.isdir(path):
        os.unlink(path)
    else:
        _remove_tree(path)


def _remove_tree(path):
    """Removes a directory a test was given, whatever permissions the test left in it.

    A folder of mode 000 cannot be listed, so ``rmtree`` left it — and the home around it —
    in /tmp after every full run. Each folder is opened to its owner on the way down, links
    left alone: through a link the change would reach whatever it leads to."""
    try:
        os.chmod(path, 0o700)
    except OSError:
        return
    for root, folders, _files in os.walk(path):
        for name in folders:
            folder = os.path.join(root, name)
            if not os.path.islink(folder):
                try:
                    os.chmod(folder, 0o700)
                except OSError:
                    pass
    shutil.rmtree(path, ignore_errors=True)


def _stopped(signum, _frame):
    raise KeyboardInterrupt(signal.Signals(signum).name)


# A run that is stopped ends as Ctrl+C ends one: the test's ``with App(...)`` closes the
# application and removes its directories. Python's default for SIGTERM and SIGHUP is to
# die where it stands, and every run stopped so left a home and a state directory in /tmp.
signal.signal(signal.SIGTERM, _stopped)
signal.signal(signal.SIGHUP, _stopped)


def _deadline(timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        yield
        time.sleep(POLL_INTERVAL)


class Timeout(AssertionError):
    """The expected UI state did not arrive in the time allowed."""


def _wait_for_the_keyboard(window, timeout=1.0):
    """Waits until the window manager has given `window` the keyboard, for a moment only: it
    may be about to close, or stay behind another."""
    for _ in _deadline(timeout):
        try:
            if window.get_state_set().contains(Atspi.StateType.ACTIVE):
                return
        except GLib.Error:
            return


def _read_whole(read):
    """Has `read`, a look at several nodes, begun again when one of them goes meanwhile: a
    list built anew, a window closed. What it had read by then was of a tree that is no more.

    The walks (`_search`, `_collect`) pass over a node that is gone, but what they find is
    read after them: a column header gone between the two failed a run in CI. An application
    that has gone itself says the same of every node, and is told by saying so still."""
    @functools.wraps(read)
    def whole(*args, **kwargs):
        for _ in range(20):
            try:
                return read(*args, **kwargs)
            except GLib.Error as error:
                if not gone(error, below_root=True):
                    raise
            time.sleep(POLL_INTERVAL)
        return read(*args, **kwargs)

    return whole


def gvfs_dir():
    """Where gvfsd-fuse mounts, which is where a mounted archive appears.

    It exists only once gvfs has been used, so its absence does not by itself mean the
    environment is wrong — see the note about ``XDG_RUNTIME_DIR`` at the top of this
    module for the case where it never appears at all.
    """
    return os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/nonexistent"), "gvfs")


def widget_points_supported():
    """Whether :meth:`App.widget_point` can place a widget on the screen: on Wayland. On
    X11, under Xvfb and openbox, GTK 4.22 counts a widget's place in the window from a
    corner 17 pixels off the window's geometry (measured on the F8 button), and the rows
    are found by pictures instead."""
    return display.DISPLAYS[display.kind()].window_coordinates


def tokens_without_a_desktop_file():
    """Whether a program started by its name, with no desktop file, is handed an activation
    token: on Wayland, through xdg-activation. X11's GDK gives none without an application
    to name — and the application asks for none there, since a startup sequence nobody
    answers keeps a busy cursor for half a minute."""
    return display.kind() == "wayland"


def keyboard_supported():
    """Whether keys can be sent to the application — the display's answer, see
    :mod:`display`."""
    return display.keyboard_supported()


def complaints(output):
    """The lines of the application's output in which GTK or GLib complains.

    Only the application's own diagnostics count. A test session brings up portals and an
    accessibility bus that grumble for reasons of their own.
    """
    return [
        line
        for line in output.splitlines()
        if ("CRITICAL" in line or "assertion" in line or "WARNING **" in line)
        and "xdg-desktop-portal" not in line
        and "dbind-WARNING" not in line
        and "libEGL" not in line
        # gvfs's own, where no udisks2 runs — a container, a CI machine: nothing of ours.
        and "GVFS-RemoteVolumeMonitor" not in line
    ]


def criticals(output):
    """Those of them that no test may end with, and the panics of the application's threads."""
    panics = [line for line in output.splitlines() if "panicked at" in line]
    return panics + [line for line in complaints(output) if "CRITICAL" in line]


class App:
    """A running instance of grustyfm, driven over AT-SPI.

    Used as a context manager — the process is killed for certain, even when the test
    fails.
    """

    def __init__(
        self,
        files=(),
        dirs=(),
        links=None,
        archives=None,
        real_locale=None,
        language=None,
        settings=None,
        history=(),
        journal=None,
        mtimes=None,
        modes=None,
        apps=None,
        copy_limit=None,
        entry_pace=None,
        disk=None,
        recent=(),
        file_manager=None,
        bookmarks=(),
        silent_home=False,
    ):
        """files is names, each written with its own name for contents, or {name: contents}.

        links is {name: target}; the target need not exist (a broken link).

        archives is {name: {member path: contents}}, written as zip files with the
        standard library — the archive tests need no external tool. A member path with
        slashes in it creates the folders inside the archive.

        real_locale is a folder `build_real_locale` has built one in, for the few tests about
        what a locale brings: the order of the letters, a translation — of the language
        `language` names, "ru" say, and the msgids without it. The others run in C_LOCALE,
        and look widgets up by the English in the sources: the machine's own locale would
        make them pass or fail by the machine, and a translator's by the wording.

        settings is {key: value} of GSettings to seed, merged over DEFAULT_SETTINGS.
        Values are in the syntax ``gsettings set`` takes, i.e. "true"/"false"; None leaves
        a key to the schema's default, one DEFAULT_SETTINGS pins included.

        history is paths to put in the history file before the application starts, as if
        each had been visited once a minute ago; one that starts with "~/" is in the
        temporary HOME.

        journal is the text of the journal of operations to start with, in its own format
        (GVariant's text form, see src/journal.rs), with "{home}" standing for the
        temporary HOME and "{now}" for the time now.

        mtimes is {name: unix seconds} and modes is {name: permission bits}, applied to
        what files and dirs made, for the columns to show.

        apps is {id: {"name": …, "types": [MIME types], "default": bool}}: applications
        installed into the temporary HOME, each a script that writes the paths it is
        handed to ``opened(id)``. With "default" it is what the desktop opens those types
        with. GIO reads them when the application starts, from ``.local/share`` and
        ``.config`` — the XDG directories are pinned there for that.

        copy_limit holds the application's copies to so many megabytes a second
        (``GRUSTYFM_TEST_COPY_MBPS``, which nothing but the tests sets): for a test whose
        copy has to be still going when it is paused. Only the pace differs — the blocks
        are read, written and reported as without it — and a file under a megabyte waits
        for nanoseconds, so a test of small copies would not see it anyway.

        entry_pace holds the operations that go by the entry — deletions, into the
        wastebasket or past it, items put back, links, an undo — to so many a second
        (``GRUSTYFM_TEST_ENTRIES_PER_SECOND``, which nothing but the tests sets): for a test
        whose deletion has to be still going when it is paused. On this machine a thousand
        files go in a few hundredths of a second.

        disk is a folder in the home that the application takes for another disk mounted there
        (``GRUSTYFM_TEST_DISK``, which nothing but the tests sets): to mount one takes a right
        the tests have not.

        recent is names in the home, or whole paths, the last opened first, put on GTK's list of recent
        files (``recently-used.xbel`` in the home's data folder) as opened a minute apart.
        An entry may be ``(name, {"mime": …, "private": True})`` instead: written down as of
        that type, or marked private, as an application may.

        file_manager is None, "installed" — the application's own desktop file put in the
        home's applications, as ``make install`` puts it, which being made the file manager
        needs — or "default": installed and the default for folders, as the preferences
        make it. Not by default: GrustyFM would then be among "Open with"'s applications.

        bookmarks is ``(uri, name)`` each, written to GTK's bookmarks file in the temporary
        config home; see `write_bookmarks`.

        silent_home has the home taken for a server's, mounted there, that says nothing until
        `home_answers` (``GRUSTYFM_TEST_SERVER``, which nothing but the tests sets).

        The home trash is in the data folder the application is given
        (`_fresh_data_home`): under the wrappers the run's own, which gvfsd-trash looks in.
        """
        _ensure_atspi()
        self.home = tempfile.mkdtemp(prefix="grustyfm-test-")
        # The history goes to $XDG_STATE_HOME. Outside HOME, so that the folder it creates
        # does not turn up in the panels; and set at all, so that a developer's own
        # XDG_STATE_HOME cannot collect the visits the tests make.
        self.state = tempfile.mkdtemp(prefix="grustyfm-state-")
        self.data_home = _fresh_data_home(self.home)
        if history:
            self._plant_history(history)
        if journal:
            os.makedirs(os.path.dirname(self.operations_file()), exist_ok=True)
            with open(self.operations_file(), "w") as fh:
                fh.write(journal.replace("{home}", self.home).replace("{now}", str(int(time.time()))))
        for name in dirs:
            os.makedirs(os.path.join(self.home, name), exist_ok=True)
        contents = files if isinstance(files, dict) else {name: name for name in files}
        for name, text in contents.items():
            path = os.path.join(self.home, name)
            os.makedirs(os.path.dirname(path), exist_ok=True)
            with open(path, "w") as fh:
                fh.write(text)
        for name, mode in (modes or {}).items():
            os.chmod(os.path.join(self.home, name), mode)
        for name, at in (mtimes or {}).items():
            os.utime(os.path.join(self.home, name), (at, at))
        for name, target in (links or {}).items():
            os.symlink(target, os.path.join(self.home, name))
        self._install_apps(apps or {})
        if file_manager:
            self._install_self(file_manager == "default")
        for name, members in (archives or {}).items():
            with zipfile.ZipFile(os.path.join(self.home, name), "w") as archive:
                for member, contents in members.items():
                    archive.writestr(member, contents)

        # The GDK backend is the display's (see display.py), and never left to GTK: with
        # WAYLAND_DISPLAY merely unset it still finds wayland-0 in XDG_RUNTIME_DIR, and an
        # X11 run's window went to the real compositor. Broadway strips the application
        # of its AT-SPI context entirely.
        #
        # GSETTINGS_BACKEND=keyfile is what keeps the settings inside the temporary
        # HOME. The default dconf backend would not: dconf-service is already running
        # for the real user and serves that user's database whatever HOME its client
        # was given, so both the seeding below and anything the application saves would
        # land in the developer's own configuration.
        env = dict(
            os.environ,
            HOME=self.home,
            XDG_STATE_HOME=self.state,
            GDK_BACKEND=display.gdk_backend(),
            GSETTINGS_BACKEND="keyfile",
            # Where GIO looks for applications and for which one opens a type; pinned so
            # that a developer's own cannot leak in, and so that `apps` lands there.
            XDG_DATA_HOME=self.data_home,
            XDG_CONFIG_HOME=os.path.join(self.home, ".config"),
        )
        if env["GDK_BACKEND"] == "x11":
            env.pop("WAYLAND_DISPLAY", None)
        # Pinned, all of it: glibc ignores LANGUAGE while the locale is C.UTF-8, but not in
        # a real one, where the developer's own would choose the translation.
        locale = REAL_LOCALE if real_locale else C_LOCALE
        env.update(LC_ALL=locale, LANG=locale)
        for name, value in (("LOCPATH", real_locale), ("LANGUAGE", language)):
            if value:
                env[name] = value
            else:
                env.pop(name, None)
        env.pop("GRUSTYFM_TEST_COPY_MBPS", None)
        if copy_limit:
            env["GRUSTYFM_TEST_COPY_MBPS"] = str(copy_limit)
        env.pop("GRUSTYFM_TEST_ENTRIES_PER_SECOND", None)
        if entry_pace:
            env["GRUSTYFM_TEST_ENTRIES_PER_SECOND"] = str(entry_pace)
        env.pop("GRUSTYFM_TEST_DISK", None)
        if disk:
            env["GRUSTYFM_TEST_DISK"] = os.path.join(os.path.realpath(self.home), disk)
        env.pop("GRUSTYFM_TEST_SERVER", None)
        if silent_home:
            env["GRUSTYFM_TEST_SERVER"] = os.path.realpath(self.home)
            pathlib.Path(self._silence()).touch()
        if recent:
            self._plant_recent(env["XDG_DATA_HOME"], recent)
        self._config_home = env["XDG_CONFIG_HOME"]
        if bookmarks:
            self.write_bookmarks(bookmarks)

        try:
            self._seed_settings(env, dict(DEFAULT_SETTINGS, **(settings or {})))
        except BaseException:
            # No compiled schema, say: the application is never started, and the two
            # directories would be left in /tmp — where, sorted by name, they come before
            # the home of any later test that lists /tmp, and push it out of sight.
            self.home_answers()
            _remove_tree(self.home)
            _remove_tree(self.state)
            raise
        self._env = env

        self.proc = subprocess.Popen(
            [BINARY],
            env=env,
            cwd=REPO_ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        # Whether the test has seen the application end, as it meant it to.
        self._seen_off = False
        self._display = display.for_app(self.proc.pid)
        try:
            self._accessible = self._wait_for_app()
        except BaseException:
            # The application never came up — the fixture will not reach close(),
            # because the object is never handed over. Clean up after ourselves.
            self.close(quietly=True)
            raise

    def _silence(self):
        return os.path.realpath(self.home) + ".silent"

    def home_answers(self):
        """Has the server the home is on (`silent_home`) answer, now and from then on."""
        with contextlib.suppress(FileNotFoundError):
            os.unlink(self._silence())

    def open_another_window(self, timeout=STARTUP_TIMEOUT):
        """Starts the application again, as a launcher in the dock would: the second process
        hands the activation to this one over D-Bus and exits, and this one opens another
        window. Waits for it to be there."""
        windows = self._accessible.get_child_count()
        subprocess.run(
            [BINARY], env=self._env, cwd=REPO_ROOT, timeout=timeout,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True,
        )
        for _ in _deadline(timeout):
            if self._accessible.get_child_count() > windows:
                return
        raise Timeout("no other window came up")

    def open_paths(self, *paths, timeout=STARTUP_TIMEOUT):
        """Hands paths to the running application as another program does: `grustyfm
        <path>` is what "Open with" and a folder's default application run. The second
        process passes them to this one over D-Bus and exits."""
        subprocess.run(
            [BINARY, *paths], env=self._env, cwd=REPO_ROOT, timeout=timeout,
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=True,
        )

    def threads(self):
        """The names of the application's threads: what it waits for has one of its own."""
        names = []
        for comm in pathlib.Path(f"/proc/{self.proc.pid}/task").glob("*/comm"):
            with contextlib.suppress(OSError):  # It has ended since it was listed.
                names.append(comm.read_text().strip())
        return names

    def set_setting(self, key, value):
        """Changes a setting while the application runs, as the preferences window does.

        The keyfile backend watches its file, so the application hears of it as it would
        of a switch flipped in its own window.
        """
        self._seed_settings(self._env, {key: value})

    def get_setting(self, key):
        """A setting as ``gsettings get`` prints it: what the application last saved."""
        result = subprocess.run(
            ["gsettings", "get", APP_ID, key],
            env=dict(self._env, GSETTINGS_SCHEMA_DIR=_schema_dir()),
            check=True,
            capture_output=True,
            text=True,
        )
        return result.stdout.strip()

    def _install_apps(self, apps):
        applications = os.path.join(self.data_home, "applications")
        defaults = []
        for app_id, spec in apps.items():
            os.makedirs(applications, exist_ok=True)
            script = os.path.join(self.state, f"{app_id}.sh")
            with open(script, "w") as fh:
                fh.write(
                    "#!/bin/sh\n"
                    f'printf "%s\\n" "${{XDG_ACTIVATION_TOKEN:-$DESKTOP_STARTUP_ID}}" >> "{self._tokens(app_id)}"\n'
                    f'for f; do printf "%s\\n" "$f" >> "{self.opened(app_id)}"; done\n'
                )
            os.chmod(script, 0o755)
            with open(os.path.join(applications, f"{app_id}.desktop"), "w") as fh:
                fh.write(
                    "[Desktop Entry]\nType=Application\n"
                    f"Name={spec['name']}\nExec={script} %F\nStartupNotify=true\n"
                    f"MimeType={';'.join(spec['types'])};\n"
                )
            if spec.get("default"):
                defaults += [f"{t}={app_id}.desktop" for t in spec["types"]]
        if defaults:
            os.makedirs(os.path.join(self.home, ".config"), exist_ok=True)
            with open(os.path.join(self.home, ".config", "mimeapps.list"), "w") as fh:
                fh.write("[Default Applications]\n" + "\n".join(defaults) + "\n")

    def _install_self(self, default):
        applications = os.path.join(self.data_home, "applications")
        os.makedirs(applications, exist_ok=True)
        with open(os.path.join(applications, f"{APP_ID}.desktop"), "w") as fh:
            fh.write(
                "[Desktop Entry]\nType=Application\nName=GrustyFM\n"
                f"Exec={BINARY} %U\nMimeType=inode/directory;\n"
            )
        if default:
            os.makedirs(os.path.join(self.home, ".config"), exist_ok=True)
            with open(os.path.join(self.home, ".config", "mimeapps.list"), "a") as fh:
                fh.write(f"[Default Applications]\ninode/directory={APP_ID}.desktop\n")

    def file_manager_service(self):
        """Where being made the file manager puts the service file that has the bus start
        the application: the home's data folder, which the tests' bus never reads."""
        return os.path.join(
            self.data_home, "dbus-1", "services", "org.freedesktop.FileManager1.service"
        )

    def folders_open_in_it(self):
        """Whether the home's mimeapps.list makes the application the default for folders."""
        mimeapps = os.path.join(self.home, ".config", "mimeapps.list")
        if not os.path.exists(mimeapps):
            return False
        with open(mimeapps) as fh:
            return f"inode/directory={APP_ID}.desktop" in fh.read()

    def file_manager_call(self, method, paths):
        """Calls org.freedesktop.FileManager1 as a browser's "Show in folder" does."""
        uris = "[" + ", ".join(repr(pathlib.Path(path).as_uri()) for path in paths) + "]"
        subprocess.run(
            ["gdbus", "call", "--session", "--dest", "org.freedesktop.FileManager1",
             "--object-path", "/org/freedesktop/FileManager1",
             "--method", f"org.freedesktop.FileManager1.{method}", uris, "''"],
            env=self._env, check=True, capture_output=True, text=True, timeout=30,
        )

    def bus_name_owner(self, name):
        """Who holds `name` on the tests' bus, or None."""
        result = subprocess.run(
            ["gdbus", "call", "--session", "--dest", "org.freedesktop.DBus",
             "--object-path", "/org/freedesktop/DBus",
             "--method", "org.freedesktop.DBus.GetNameOwner", name],
            env=self._env, capture_output=True, text=True, timeout=30,
        )
        return result.stdout.strip() or None if result.returncode == 0 else None

    def opened(self, app_id):
        """The file an application from ``apps`` writes the paths it was handed to."""
        return os.path.join(self.state, f"{app_id}.opened")

    def _tokens(self, app_id):
        return os.path.join(self.state, f"{app_id}.tokens")

    def activation_tokens(self, app_id):
        """The activation token an application from ``apps`` was started with, one line a
        start — empty where it was handed none. Its desktop file says
        ``StartupNotify=true``, as GNOME's applications' do: GIO asks for a token only then."""
        if not os.path.exists(self._tokens(app_id)):
            return []
        with open(self._tokens(app_id)) as fh:
            return fh.read().splitlines()

    def wait_for_opened(self, app_id, timeout=ACTION_TIMEOUT):
        """The paths an application from ``apps`` was handed, once it has been."""
        for _ in _deadline(timeout):
            if os.path.exists(self.opened(app_id)):
                with open(self.opened(app_id)) as fh:
                    lines = fh.read().splitlines()
                if lines:
                    return lines
        raise Timeout(f"{app_id} was never started")

    def _plant_recent(self, data_home, names):
        """Writes GTK's list of recent files, as GBookmarkFile writes it."""
        now = time.time()
        bookmarks = []
        for age, entry in enumerate(names):
            name, options = entry if isinstance(entry, tuple) else (entry, {})
            at = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - 60 * (age + 1)))
            uri = "file://" + urllib.parse.quote(os.path.join(self.home, name))
            mime = options.get("mime", "text/plain")
            private = "        <bookmark:private/>\n" if options.get("private") else ""
            bookmarks.append(
                f'  <bookmark href="{uri}" added="{at}" modified="{at}" visited="{at}">\n'
                '    <info>\n'
                '      <metadata owner="http://freedesktop.org">\n'
                f'        <mime:mime-type type="{mime}"/>\n'
                '        <bookmark:applications>\n'
                '          <bookmark:application name="editor" exec="&apos;editor %u&apos;"'
                f' modified="{at}" count="1"/>\n'
                '        </bookmark:applications>\n'
                + private +
                '      </metadata>\n'
                '    </info>\n'
                '  </bookmark>\n'
            )
        os.makedirs(data_home, exist_ok=True)
        with open(os.path.join(data_home, "recently-used.xbel"), "w") as fh:
            fh.write(
                '<?xml version="1.0" encoding="UTF-8"?>\n'
                '<xbel version="1.0"\n'
                '      xmlns:bookmark="http://www.freedesktop.org/standards/desktop-bookmarks"\n'
                '      xmlns:mime="http://www.freedesktop.org/standards/shared-mime-info"\n'
                '>\n' + "".join(bookmarks) + "</xbel>\n"
            )

    def trash_files(self):
        """The home trash's ``files`` — the wastebasket's, under the tests."""
        return os.path.join(self.data_home, "Trash", "files")

    def trash_infos(self):
        """The home trash's ``info``."""
        return os.path.join(self.data_home, "Trash", "info")

    def history_file(self):
        """Where the application keeps the history of visited folders."""
        return os.path.join(self.state, "grustyfm", "history")

    def operations_file(self):
        """Where the application keeps the journal of file operations."""
        return os.path.join(self.state, "grustyfm", "operations")

    def activate_action(self, name):
        """Runs one of the application's actions — what a menu item does.

        The menu's items have no accessible name, so they cannot be clicked; the actions
        behind them are on the bus, at the application's own path.
        """
        subprocess.run(
            ["gdbus", "call", "--session", "--dest", APP_ID,
             "--object-path", "/" + APP_ID.replace(".", "/"),
             "--method", "org.gtk.Actions.Activate", name, "[]", "{}"],
            env=self._env,
            check=True,
            capture_output=True,
            text=True,
        )

    def _plant_history(self, paths):
        visited = int(time.time()) - 60
        paths = [
            os.path.join(self.home, path[2:]) if path.startswith("~/") else path
            for path in paths
        ]
        places = ", ".join(f"('{path}', '{path}', 1, [{visited}])" for path in paths)
        os.makedirs(os.path.dirname(self.history_file()), exist_ok=True)
        with open(self.history_file(), "w") as fh:
            fh.write(f"(1, [{places}])")

    @staticmethod
    def _seed_settings(env, settings):
        """Writes the settings into the temporary HOME, before the application starts.

        GIO is left to create the keyfile itself rather than the path being guessed at:
        ``gsettings`` runs in the same environment the application will, so whatever it
        writes is what the application reads. The schema is not installed system-wide
        during development, hence GSETTINGS_SCHEMA_DIR.
        """
        if not settings:
            return

        seed_env = dict(env, GSETTINGS_SCHEMA_DIR=_schema_dir())
        for key, value in settings.items():
            if value is None:
                continue
            subprocess.run(
                ["gsettings", "set", APP_ID, key, value],
                env=seed_env,
                check=True,
                capture_output=True,
                text=True,
            )

    # --- lifecycle ---

    def __enter__(self):
        return self

    def __exit__(self, kind, *_):
        # A test that failed already says why; what the application had to say goes beside it.
        self.close(quietly=kind is not None)

    def close(self, quietly=False):
        """Ends the application, and fails the test if it had ended by itself, had panicked or
        had GTK complain (`criticals`): one that crashed after the test's last look at it used to
        pass. `quietly` only prints it."""
        crashed = self.proc.poll() is not None and not self._seen_off
        self._seen_off = True
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        output = self._read_out()
        wrong = criticals(output)
        if crashed:
            wrong = [f"the application ended by itself, with {self.proc.returncode}:", *output.splitlines()[-20:]]
        self._remove_folders()
        if wrong and quietly:
            print("\n".join(wrong), file=sys.stderr)
        elif wrong:
            raise AssertionError("\n".join(wrong))

    def _read_out(self, timeout=2):
        """What the application, ended, has printed since the start — said again when asked again."""
        try:
            output, _ = self.proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired as error:
            # A program started from it still holds the pipe.
            output = error.output
        # The pipe is opened in binary mode, and a path in the output need not be UTF-8.
        return (output or b"").decode("utf-8", "replace")

    def _remove_folders(self):
        self.home_answers()
        _remove_tree(self.home)
        _remove_tree(self.state)
        if self.data_home == TEST_DATA_HOME:
            _fresh_data_home(self.home)

    def close_dialog_gracefully(self, title):
        """Closes one dialog the way its X button does, and leaves the app running.

        :meth:`close_window_gracefully` cannot be used for this: it waits for the process
        to exit, so it ends the test. This closes the dialog the same way and returns,
        which is the only way to exercise what the application does when a dialog is
        dismissed without any of its buttons being pressed — a path that used to abandon
        a whole copy in silence.
        """
        self._display.close(title)

    def request_close(self):
        """Asks the main window to close, as its X button does, and returns at once — for
        a window that asks first, which :meth:`close_window_gracefully` would wait on."""
        self._display.close()

    def wait_for_exit(self, timeout=20):
        """Waits for the process to end and returns (exit code, output)."""
        try:
            self.proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            raise Timeout(f"the application was still running after {timeout} s")
        self._seen_off = True
        return self.proc.returncode, self._read_out()

    def close_window_gracefully(self, timeout=20):
        """Closes the window the way the X button does, and returns (exit code, output).

        SIGTERM — what :meth:`close` sends — kills the process outright, so GTK never
        runs dispose and a whole class of teardown bugs stays invisible. This asks the
        display to close the window instead, as its X button does, which is what makes GTK
        shut the window down properly.
        """
        self._display.close()

        try:
            return self.wait_for_exit(timeout)
        except Timeout:
            self.proc.kill()
            raise Timeout("the window did not close as its X button closes it")

    def _wait_for_app(self):
        """Finds our own application by PID rather than by name, so no other instance is picked up."""
        desktop = Atspi.get_desktop(0)
        for _ in _deadline(STARTUP_TIMEOUT):
            if self.proc.poll() is not None:
                out = self.proc.stdout.read().decode(errors="replace")
                raise AssertionError(f"grustyfm exited during startup:\n{out}")
            for i in range(desktop.get_child_count()):
                node = desktop.get_child_at_index(i)
                if node is None:
                    continue
                try:
                    if Atspi.Accessible.get_process_id(node) == self.proc.pid:
                        return node
                except Exception:
                    continue
        raise Timeout("the application never appeared on the a11y bus")

    # --- file paths ---

    def path(self, *parts):
        """An absolute path inside the isolated HOME."""
        return os.path.join(self.home, *parts)

    def exists(self, *parts):
        return os.path.exists(self.path(*parts))

    def lexists(self, *parts):
        """Whether the entry exists, without following a symbolic link."""
        return os.path.lexists(self.path(*parts))

    # --- windows ---

    def window_titles(self):
        """The titles of the application's open windows.

        A window can close at any point of this — the progress window closes itself on
        completion, while wait_for_dialog_closed is polling exactly this. Between the
        count and the lookup it comes back as None (hence _children); between the lookup
        and get_name its proxy is stale, and AT-SPI raises "The application no longer
        exists" — about that window, not the application. Either way it is gone, which
        is what the caller is asking about. The lookup itself can raise the same, and for
        as long as the registry still counts the closed window — counting again for half a
        second was not always enough (the progress window's test failed one run in three):
        each window is looked up on its own, and one that raises is skipped.
        """
        titles = []
        for i in range(self._accessible.get_child_count()):
            try:
                window = self._accessible.get_child_at_index(i)
                if window is not None:
                    titles.append(window.get_name())
            except GLib.Error:
                continue
        return titles

    def main_window(self, timeout=ACTION_TIMEOUT):
        """The main window, the first the application opened.

        AT-SPI hands it back as None for a moment now and then, as it does any child
        (`_children`), and a walk begun from None failed a run in CI."""
        for _ in _deadline(timeout):
            window = self._accessible.get_child_at_index(0)
            if window is not None:
                return window
        raise Timeout("the application shows no main window")

    def app_root(self):
        """The application root: its children are every open window.

        Needed for the dialogs without a title (GtkAlertDialog), which main_window()
        cannot see.
        """
        return self._accessible

    def busy_spinners(self):
        """The spinners that turn now, or None where they cannot be seen: GTK 4.14 has no
        `GtkSpinner` in the AT-SPI tree at all, 4.22 has it as a "progress bar"."""
        version = tuple(int(part) for part in self._accessible.get_toolkit_version().split(".")[:2])
        return self.find_all("progress bar") if version >= (4, 22) else None

    def wait_for_dialog(self, title, timeout=ACTION_TIMEOUT):
        """Waits for the window with the given title and returns it, once it has the keyboard.

        AT-SPI shows a window up to a tenth of a second before the window manager gives it
        the keyboard, and a key pressed in between goes to the window behind it, or nowhere.
        A window that is never given it — one that opened behind another — is returned
        all the same, a moment later.
        """
        for _ in _deadline(timeout):
            for i in range(self._accessible.get_child_count()):
                win = self._accessible.get_child_at_index(i)
                if win is not None and win.get_name() == title:
                    _wait_for_the_keyboard(win)
                    return win
        raise Timeout(f"dialog {title!r} never appeared; open: {self.window_titles()}")

    def secondary_window_labels(self, depth=20):
        """Every piece of text in every open window except the main one.

        This is how the keyboard-shortcuts window has to be read. It is a
        ``GtkShortcutsWindow``, and AT-SPI presents it as a nameless ``panel`` rather
        than a titled ``frame`` — even though the window does carry a title, which
        ``_NET_WM_NAME`` shows — so :meth:`wait_for_dialog` cannot find it at all. Its
        rows also sit deeper than the default search depth, hence the larger limit.

        ``caption`` is collected next to ``label`` because a group's title is not a
        label in the tree: GtkShortcutsGroup builds it with
        ``accessible-role: CAPTION`` (gtkshortcutsgroup.c), so a search for labels
        alone finds every shortcut and not one group heading. A caption also has no
        accessible *name* — its text is reachable only through the Text interface,
        which is why the name is not simply read off every node.
        """
        root = self.app_root()
        found = []
        for i in range(1, root.get_child_count()):
            window = root.get_child_at_index(i)
            if window is None:
                continue
            for role in ("label", "caption"):
                _collect(window, role, found, limit=depth)

        texts = []
        for node in found:
            text = node.get_name()
            if not text:
                try:
                    text = Atspi.Text.get_text(node, 0, -1)
                except Exception:
                    text = ""
            texts.append(text)
        return texts

    def wait_for_dialog_closed(self, title, timeout=ACTION_TIMEOUT):
        for _ in _deadline(timeout):
            if title not in self.window_titles():
                return
        raise Timeout(f"dialog {title!r} never closed")

    # --- the file operations going on in the background ---
    #
    # A copy or a move runs in the background, shown by a button in the header bar
    # ("File operations") that comes up only once one has been going for half a second,
    # and shows a tick for three seconds after the last is done. Its description says
    # which: "40% done", "All operations are done", "An operation failed". A hidden
    # button is not in the tree at all.

    OPERATIONS = "File operations"
    OPERATIONS_DONE = "All operations are done"

    def operations_button(self):
        """The header bar's button of the operations, or None while it is hidden."""
        return _search(self.main_window(), "toggle button", self.OPERATIONS, limit=SEARCH_DEPTH)

    @_read_whole
    def _operations_say(self):
        """What the operations' button says of them, or None while it is hidden."""
        button = self.operations_button()
        return None if button is None else button.get_description()

    def wait_for_operations_done(self, timeout=30):
        """Waits until no operation is going on: the button says all are done, or it has
        stayed away long enough that one still going would have brought it up."""
        quiet_since = None
        for _ in _deadline(timeout):
            says = self._operations_say()
            if says is None:
                quiet_since = quiet_since or time.monotonic()
                if time.monotonic() - quiet_since > 0.8:
                    return
                continue
            quiet_since = None
            if says == self.OPERATIONS_DONE:
                return
        raise Timeout(f"the operations were still going after {timeout} s")

    @staticmethod
    def _open_menu_of(button):
        """Opens the menu of a menu button, unless it is open: pressed again, it would close, and
        its items be read on their way out. Open, the button is PRESSED and never CHECKED, on
        GTK 4.14 and 4.22 alike (measured; its parent, the menu button, is EXPANDED)."""
        if not button.get_state_set().contains(Atspi.StateType.PRESSED):
            button.do_action(0)

    def open_operations(self):
        """Opens the operations' list and hands back the names of its buttons — each is
        the action and the operation it acts on: "Pause: Copying "a.txt""."""
        # Its rows are no sign of its being open: read while they were being built again, the
        # open list held none, and was closed so.
        self._open_menu_of(self.find("toggle button", self.OPERATIONS))
        for _ in _deadline(ACTION_TIMEOUT):
            names = self.operation_buttons()
            if names:
                return names
        raise Timeout("the operations' list never opened")

    @_read_whole
    def operation_buttons(self):
        """The names of the buttons in the open operations' list."""
        return [
            name
            for button in self.find_all("push button", root=self.app_root(), depth=POPOVER_DEPTH)
            if ": " in (name := button.get_name() or "")
        ]

    @_read_whole
    def _operation_button(self, action, operation):
        for button in self.find_all("push button", root=self.app_root(), depth=POPOVER_DEPTH):
            wanted, _, title = (button.get_name() or "").partition(": ")
            if wanted == action and (operation is None or title == operation):
                return button
        return None

    def click_operation(self, action, operation=None):
        """Presses the button `action` ("Pause", "Resume", "Cancel the operation", "Details",
        "Start now", "Remove from the list") of an operation in the list — of the one
        whose title is `operation`, or of the only one there."""
        self.open_operations()
        for _ in _deadline(ACTION_TIMEOUT):
            button = self._operation_button(action, operation)
            if button is not None:
                button.do_action(0)
                return
        raise Timeout(f"no {action!r} for {operation!r} in {self.operation_buttons()}")

    # --- finding widgets ---

    def find(self, role, label=None, root=None, timeout=ACTION_TIMEOUT, depth=SEARCH_DEPTH):
        """The first widget with the given role (and, optionally, name)."""
        root = root if root is not None else self.main_window()
        for _ in _deadline(timeout):
            hit = _search(root, role, label, limit=depth)
            if hit is not None:
                return hit
        raise Timeout(f"no {role} {label!r} found")

    def find_all(self, role, root=None, depth=SEARCH_DEPTH):
        root = root if root is not None else self.main_window()
        found = []
        _collect(root, role, found, limit=depth)
        return found

    def click(self, label, root=None, depth=SEARCH_DEPTH, timeout=ACTION_TIMEOUT):
        """Clicks a button by its label, once it is there."""
        button = self.find("push button", label, root=root, depth=depth, timeout=timeout)
        if not button.do_action(0):
            raise AssertionError(f"could not click {label!r}")

    def type_into(self, widget, text):
        """Types text into an entry field."""
        Atspi.EditableText.set_text_contents(widget, text)

    # --- keyboard ---

    def press(self, key, times=1, mods=()):
        """Presses a key: ``press("F5")``, ``press("Down", times=2)``,
        ``press("a", mods=["ctrl"])``.

        Input goes through the display (XTEST, or Mutter's RemoteDesktop) rather than
        through ``Atspi.generate_keyboard_event``: that call's argument means a keysym for
        ``SYM`` but a keycode for ``PRESS``/``RELEASE``, which makes modifier
        combinations impossible to build — they silently never arrive.
        """
        keysym = KEY.get(key)
        if keysym is None:
            raise KeyError(f"unknown key {key!r}; known: {sorted(KEY)}")
        for mod in mods:
            if mod not in MODIFIER:
                raise KeyError(f"unknown modifier {mod!r}; known: {sorted(MODIFIER)}")

        def send(sym, pressed):
            self._display.key(sym, pressed)
            time.sleep(0.05)

        for _ in range(times):
            for mod in mods:
                send(MODIFIER[mod], True)
            send(keysym, True)
            send(keysym, False)
            for mod in reversed(mods):
                send(MODIFIER[mod], False)
            time.sleep(0.3)

    def press_holding(self, mods, *keys):
        """Presses `keys` one after another with the modifiers `mods` held down throughout,
        as a hand holding Shift does — :meth:`press` lets them go after every key."""

        def send(sym, pressed):
            self._display.key(sym, pressed)
            time.sleep(0.05)

        for mod in mods:
            send(MODIFIER[mod], True)
        for key in keys:
            send(KEY[key], True)
            send(KEY[key], False)
            time.sleep(0.2)
        for mod in reversed(mods):
            send(MODIFIER[mod], False)
        time.sleep(0.3)

    @contextlib.contextmanager
    def hold(self, mods):
        """Holds the modifiers `mods` down while the block runs, and lets them go after it,
        whatever happens in it: what the test reads meanwhile is what a hand holding Shift
        sees — the context menu's "Delete permanently", the F8 button's tooltip."""
        for mod in mods:
            self._display.key(MODIFIER[mod], True)
            time.sleep(0.05)
        try:
            time.sleep(0.3)
            yield
        finally:
            for mod in reversed(mods):
                self._display.key(MODIFIER[mod], False)
                time.sleep(0.05)
            time.sleep(0.3)

    def tab_to(self, node, limit=60):
        """Presses Tab until `node` has the keyboard.

        For what AT-SPI cannot press: a `GtkCheckButton` offers no action in GTK 4.14, and
        an `AdwEntryRow` shows its apply button only for text typed into it, not for text
        set over AT-SPI. With the focus there, Space ticks a box and keys type.
        """
        for _ in range(limit):
            if node.get_state_set().contains(Atspi.StateType.FOCUSED):
                return
            self.press("Tab")
        raise Timeout(f"Tab never reached {role_of(node)} {node.get_name()!r}")

    def mark_current_row(self):
        """Marks the row under the cursor — or takes its mark off — and moves the cursor down
        a row, as ``Insert`` does in Total Commander."""
        self.press("Insert")

    @_read_whole
    def marked_rows(self, side=0):
        """The names of the marked rows a panel shows: 0 is the left one, 1 the right.

        A mark is bold and coloured on screen, and to AT-SPI it is the name cell's
        description — the application puts it on the name's label, and GTK hands it on to
        the cell.
        """
        tables = self.find_all("tree table")
        if len(tables) <= side:
            raise AssertionError(f"there is no panel {side}")
        marked = []
        for row in self.find_all("table row", root=tables[side]):
            for i in range(row.get_child_count()):
                cell = row.get_child_at_index(i)
                if cell is not None and role_of(cell) == "table cell":
                    if cell.get_description() == MARKED:
                        marked.append(cell.get_name())
                    break
        return marked

    @_read_whole
    def focused_row(self):
        """The name of the row under the cursor in the file list, or None.

        The main way of telling where the keyboard cursor is: the list exposes no
        Selection interface (a GTK4 limitation), but the rows do report their FOCUSED
        state correctly.
        """
        for row in self.find_all("table row"):
            if row.get_state_set().contains(Atspi.StateType.FOCUSED):
                cells = _cells(row)
                return cells[0] if cells else None
        return None

    def focus_row(self, name, limit=12):
        """Walks the cursor to the row with the given name, in the list the keyboard is in —
        down, or up where the row is above it.

        Not only down: a row that the folder's watch reads again — a test has just changed
        something in the folder shown — is a new row, and GTK hands the keyboard to it only
        at the next layout. A look in between finds the cursor on a neighbour, a press then
        takes it a row further, and a walk that only went down went past the row and never
        came back (a full Wayland run failed so). A row not on screen yet is below.
        """
        for _ in range(limit):
            here, rows = self._cursor_and_rows()
            if here == name:
                return
            above = here in rows and name in rows and rows.index(name) < rows.index(here)
            self.press("Up" if above else "Down")
        raise Timeout(f"could not walk the cursor to {name!r}; it is at {self.focused_row()!r}")

    @_read_whole
    def keyboard_side(self):
        """Which panel's list the keyboard is in: 0 the left, 1 the right, None neither."""
        for side, table in enumerate(self.find_all("tree table")):
            for row in self.find_all("table row", root=table):
                if row.get_state_set().contains(Atspi.StateType.FOCUSED):
                    return side
        return None

    def enter(self, name, timeout=ACTION_TIMEOUT):
        """Walks the cursor to `name` and presses Enter — into a folder, or up from one with
        ".." — and comes back once the panel has read where it leads: its path is another
        and its rows are the new folder's. Hands back the panel's side.

        In place of a pause after Enter, which was a guess: too short when a run was slow,
        and time lost on every other."""
        self.focus_row(name)
        side = self.keyboard_side()
        path, rows = self.panel_path(side), self._whole_files(side)
        self.press("Return")
        for _ in _deadline(timeout):
            if self.panel_path(side) != path and self._whole_files(side) != rows:
                return side
        raise Timeout(f"Enter on {name!r} led nowhere: panel {side} still says {path!r}")

    def wait_for_new_listing(self, before, side=0, timeout=ACTION_TIMEOUT):
        """Waits until panel `side` shows rows other than `before` — a folder gone to some
        other way than by Enter has been read."""
        for _ in _deadline(timeout):
            if self._whole_files(side) != before:
                return
        raise Timeout(f"panel {side} still shows {before}")

    @_read_whole
    def _cursor_and_rows(self):
        """The name of the row under the cursor and the names of its list's rows on screen,
        in order — `(None, [])` while no list has the keyboard."""
        for table in self.find_all("tree table"):
            names, here = [], None
            for row in self.find_all("table row", root=table):
                cells = _cells(row)
                if not cells:
                    continue
                names.append(cells[0])
                if row.get_state_set().contains(Atspi.StateType.FOCUSED):
                    here = cells[0]
            if here is not None:
                return here, names
        return None, []

    # --- the mouse, where AT-SPI gives no coordinates ---

    def _select_by_typing(self, name):
        """Puts the cursor on `name` and selects it, through the quick search: its first
        letters, as many as tell it from the rest, then Escape."""
        others = [other for other in self.panel_files(0) if other != name]
        for length in range(1, len(name) + 1):
            prefix = name[:length].lower()
            if not any(other.lower().startswith(prefix) for other in others):
                break
        for letter in prefix:
            self.press(letter)
        self.press("Escape")
        if self.focused_row() != name:
            raise AssertionError(f"typing {prefix!r} put the cursor on {self.focused_row()!r}")

    def row_geometry(self, first, second):
        """Where the rows of the file lists are: ``(x, top, height, width)`` — `x` a little
        into the left panel's names, `top` the middle of its first row (".."), `height` a
        row's, `width` the window's.

        On X11 it is measured off the screen, since there AT-SPI reports (0, 0) for every
        row in GTK 4.14. `first` and `second` are two rows of the left panel with a row
        between them: each is selected in turn through the quick search, and the lines of
        pixels that change between the two pictures are those two rows — the first losing
        its highlight, the second gaining it. Their middles and their places in the list
        give the rest. The rows of the right panel line up with these, half a window across.

        On Wayland the rows' places in the window are read off AT-SPI (GTK 4.22 has them)
        and the window's on the screen asked of the shell. The two rows are selected all the
        same, so that the cursor is left where the tests expect it.
        """
        names = self.panel_files(0)
        i, j = names.index(first), names.index(second)
        if j - i < 2:
            raise ValueError("the two rows must have a row between them")
        if self._display.window_coordinates:
            self._select_by_typing(first)
            self._select_by_typing(second)
            x0, y0, width, _ = self._display.window_box()
            table = self.find_all("tree table")[0]
            rows = [row for row in self.find_all("table row", root=table) if _cells(row)]
            top, below = (row.get_extents(Atspi.CoordType.WINDOW) for row in rows[:2])
            return x0 + top.x + 40, y0 + top.y + top.height / 2, below.y - top.y, width
        box = self._display.window_box()
        self._select_by_typing(first)
        time.sleep(0.3)
        before = self._display.snapshot(box)
        self._select_by_typing(second)
        time.sleep(0.3)
        after = self._display.snapshot(box)

        half = len(before[0]) // 2
        changed = [line for line in range(len(before)) if before[line][:half] != after[line][:half]]
        bands = []
        for line in changed:
            if bands and line == bands[-1][1] + 1:
                bands[-1][1] = line
            else:
                bands.append([line, line])
        # The rows are the lowest two: the toolbar above may change too, its F3 button
        # following what is selected.
        bands = [band for band in bands if band[1] - band[0] > 4][-2:]
        if len(bands) != 2:
            raise AssertionError(f"expected two rows to change, found the lines {bands}")
        middles = [(start + end) / 2 for start, end in bands]
        height = (middles[1] - middles[0]) / (j - i)
        top = middles[0] - i * height
        # The name sits a little in from the row's start; the row starts where the
        # changed pixels of the first band do.
        line = bands[0][0] + 2
        pixel = 4
        row_start = next(
            column
            for column in range(half // pixel)
            if before[line][column * pixel:(column + 1) * pixel] != after[line][column * pixel:(column + 1) * pixel]
        )
        x0, y0, width, _ = box
        return x0 + row_start + 40, y0 + top, height, width

    def row_point(self, geometry, name, side=0):
        """The screen point of the row of `name` in panel `side`, from `row_geometry`."""
        x, top, height, width = geometry
        index = self._whole_files(side).index(name)
        return int(x + side * width / 2), int(top + index * height)

    def empty_point(self, geometry, side=0):
        """A screen point below the last row of panel `side`: its folder, for a drop."""
        x, top, height, width = geometry
        return int(x + side * width / 2), int(top + (len(self._whole_files(side)) + 2) * height)

    def _whole_files(self, side):
        """The names in panel `side`, read until two reads in a row agree, for a place on
        the screen to be counted from.

        One read walks the rows over AT-SPI, a tenth of a second or two, and a row the
        folder's watch swaps for a new one while it walks is missed: the watch reads the
        folder again 300 ms after a change and replaces every row that differs — a folder
        whose atime the other panel's reading of it has just moved, say. The names after it
        then come out a row early, and the drag began on the row above (measured: a
        directory dragged instead of a file, one X11 run in fifteen). Two reads torn alike
        would take two swaps; a swap leaves the names where they were.
        """
        names = self.panel_files(side)
        for _ in range(20):
            again = self.panel_files(side)
            if again == names:
                return names
            names = again
        raise AssertionError(f"panel {side} would not hold still to be read: {names}")

    def window_size(self):
        """The main window's size on the screen: (width, height) — its frame, without the
        shadow round it."""
        return tuple(self._display.window_box()[2:])

    def app_window_size(self):
        """The main window's size as the application knows it, over AT-SPI — which is
        after GTK has taken in what the display says. The display may know a new size first:
        a window closed in between writes the old one."""
        size = self.main_window().get_size()
        return (size.x, size.y)

    def resize_window(self, width, height):
        """Resizes the main window as a hand would, through the display."""
        self._display.resize(width, height)

    def panel_widths(self):
        """How wide the two file lists are, left then right, in pixels."""
        return [table.get_extents(Atspi.CoordType.WINDOW).width for table in self.find_all("tree table")]

    def widget_point(self, node):
        """The screen point at the middle of `node`, a widget of the main window.

        Only where :func:`widget_points_supported`: there the shell says where the window is
        and AT-SPI where the widget is in it (see :meth:`row_geometry`)."""
        if not self._display.window_coordinates:
            raise NotImplementedError("a widget's place is not known on this display")
        x0, y0, _, _ = self._display.window_box()
        extents = node.get_extents(Atspi.CoordType.WINDOW)
        return int(x0 + extents.x + extents.width / 2), int(y0 + extents.y + extents.height / 2)

    def mouse_click(self, point, button=display.BUTTON_LEFT, mods=()):
        """Presses and releases a mouse button at a screen point, through the display, with
        the modifiers `mods` held ("ctrl", "shift")."""
        steps = (
            [lambda: self._display.move(*point)]
            + [lambda mod=mod: self._display.key(MODIFIER[mod], True) for mod in mods]
            + [lambda: self._display.button(button, True), lambda: self._display.button(button, False)]
            + [lambda mod=mod: self._display.key(MODIFIER[mod], False) for mod in reversed(mods)]
        )
        for step in steps:
            step()
            time.sleep(0.1)
        time.sleep(0.3)

    def drag(self, start, end, button=display.BUTTON_LEFT, mods=(), over=(), steps=20):
        """Drags with the mouse from `start` to `end`, screen points, through the display:
        down, across in steps past GTK's threshold, a moment over the target, up. `mods`
        are held throughout, as a user holds Shift to move. `over` is more points to go by on
        the way, with a moment over each; in one step the pointer is there at once, and moves no
        more."""
        self._display.move(*start)
        time.sleep(0.2)
        for mod in mods:
            self._display.key(MODIFIER[mod], True)
        self._display.button(button, True)
        time.sleep(0.1)
        for target in (*over, end):
            for step in range(1, steps + 1):
                self._display.move(
                    int(start[0] + (target[0] - start[0]) * step / steps),
                    int(start[1] + (target[1] - start[1]) * step / steps),
                )
                time.sleep(0.03)
            time.sleep(0.5)
            start = target
        self._display.button(button, False)
        for mod in reversed(mods):
            self._display.key(MODIFIER[mod], False)
        time.sleep(0.3)

    @contextlib.contextmanager
    def another_program(self, *names):
        """A window of another program (another_program.py) over the left panel, to drag the
        home's files `names` out of. Gives the screen point to drag from, and a function that
        says what the program was told as each drag ended: "moved", and it has deleted them, or
        "kept"."""
        told = os.path.join(tempfile.mkdtemp(dir=self.state), "told")
        script = os.path.join(os.path.dirname(os.path.abspath(__file__)), "another_program.py")
        program = subprocess.Popen(
            [sys.executable, script, told, *(self.path(name) for name in names)], env=self._env
        )

        def heard():
            if not os.path.exists(told):
                return []
            with open(told) as fh:
                return fh.read().split()

        try:
            window = display.for_app(program.pid)
            left, top, _, _ = self._display.window_box()
            for _ in _deadline(ACTION_TIMEOUT):
                # Where a window manager puts a new window is its own affair, and the pointer
                # is over it only once the window has been told so: a button pressed before
                # that is nobody's.
                window.place(left + 40, top + 200)
                x, y, width, height = window.window_box()
                point = (x + width // 2, y + height // 2)
                self._display.move(*point)
                if "here" in heard() and abs(x - left - 40) < 20 and abs(y - top - 200) < 50:
                    break
                self._display.move(point[0] + 5, point[1])
            else:
                raise Timeout(f"the other program's window, at {(x, y)}, has not seen the pointer")
            yield point, lambda: [what for what in heard() if what != "here"]
        finally:
            program.kill()
            program.wait()

    @_read_whole
    def selection_active(self):
        """Whether the "F3 View" button is enabled.

        This is not "is anything marked" but "is the row under the cursor viewable": F3
        views that row, marks or none, and update_button_states (app/helpers.rs) greys the
        button out for directories and for "..".
        GTK 4 reports a greyed widget by the absence of ``SENSITIVE``; ``ENABLED``, which
        this used to read, it never sets — so this answered False whatever was selected.
        """
        button = self.find("push button", "F3 View")
        return button.get_state_set().contains(Atspi.StateType.SENSITIVE)

    # --- panel contents ---

    def panel_rows(self, side=0, timeout=ACTION_TIMEOUT):
        """The rows of a panel's file list, each as the text of its cells, the name first:
        0 is the left panel, 1 the right.

        Read cell by cell because a row's own accessible name is every cell's text run
        together — ``'a.txt text 5 bytes 12:02 -rw-r--r--'``. The header is a row too, of
        column headers rather than cells, and is left out.
        """
        for _ in _deadline(timeout):
            tables = self.find_all("tree table")
            if len(tables) > side:
                rows = [
                    cells
                    for row in self.find_all("table row", root=tables[side])
                    if (cells := _cells(row))
                ]
                if rows:
                    return rows
        raise Timeout(f"panel {side} never filled up")

    @_read_whole
    def panel_columns(self, side=0, timeout=ACTION_TIMEOUT):
        """The titles of the columns a panel shows, in order: 0 is the left one, 1 the right.

        The header is a row of its own, and its children are not column headers but
        ``filler``s named by the titles, with no action — so a header cannot be clicked
        this way. A hidden column is not among them at all.
        """
        for _ in _deadline(timeout):
            tables = self.find_all("tree table")
            if len(tables) > side:
                for row in self.find_all("table row", root=tables[side]):
                    titles = [
                        child.get_name()
                        for i in range(row.get_child_count())
                        if (child := row.get_child_at_index(i)) is not None
                        and role_of(child) == "filler"
                    ]
                    if titles:
                        return titles
        raise Timeout(f"panel {side} has no column headers")

    def panel_files(self, side=0, timeout=ACTION_TIMEOUT):
        """The file names in a panel: 0 is the left one, 1 the right."""
        return [cells[0] for cells in self.panel_rows(side, timeout)]

    def row_cells(self, name, side=0, timeout=ACTION_TIMEOUT):
        """The text of every cell in the row of `name`, the name first.

        Waits for the row: one read again — its file changed, its column shown another way
        — is a new row, which reaches AT-SPI with the next layout, and until then there is
        none of that name. On a slow machine a look fell in between."""
        for _ in _deadline(timeout):
            for cells in self.panel_rows(side):
                if cells[0] == name:
                    return cells
        raise Timeout(f"no row {name!r} in panel {side}")

    def volume_label(self, side=0):
        """What a panel's volumes dropdown says: 0 is the left one, 1 the right.

        The dropdown cannot be *operated* through AT-SPI, but it can be read: the
        `GtkDropDown` template declares itself ``labelled-by`` the item shown on its
        button, so its accessible name is the selected volume's own text.
        """
        combos = self.find_all("combo box")
        if len(combos) <= side:
            raise AssertionError(f"panel {side} has no volumes dropdown")
        return combos[side].get_name()

    def pick_volume(self, *keys):
        """Picks in the active panel's volumes dropdown, by keys alone: its list is not in the
        AT-SPI tree. `keys` go to the row from the one the panel stands on — End to the last,
        where the sticks of disks.py are. Never where the disks may be real ones
        (NEEDS_TEST_DISKS): one row off mounts one.
        """
        if TEST_DATA_HOME is None:
            raise AssertionError("the volumes here are the machine's own")
        self.press("l", mods=["ctrl"])
        dropdown = self.find_all("combo box")[self._active_side()]
        for _ in range(12):
            if self._holds_focus(dropdown):
                break
            self.press("Tab", mods=["shift"])
        else:
            raise AssertionError("Shift+Tab from the path entry never came to the volumes dropdown")
        self.press("space")
        for _ in _deadline(ACTION_TIMEOUT):
            if not self._holds_focus(dropdown):
                break
        else:
            raise Timeout("the volumes dropdown did not open")
        for key in keys:
            self.press(key)
        self.press("Return")

    @staticmethod
    def _holds_focus(node):
        """Whether the keyboard is on `node` or on a child of its."""
        children = [node.get_child_at_index(i) for i in range(node.get_child_count())]
        return any(
            each is not None and each.get_state_set().contains(Atspi.StateType.FOCUSED)
            for each in [node, *children]
        )

    # --- the path entry ---

    def _panel_root(self, side):
        """The node a panel's widgets are under: the nearest above its file list that holds
        its search button — each panel has one, named alike."""
        tables = self.find_all("tree table")
        if len(tables) <= side:
            raise AssertionError(f"there is no panel {side}")
        node = tables[side]
        for _ in range(8):
            node = node.get_parent()
            if node is None:
                break
            buttons = self.find_all("push button", root=node, depth=6)
            if any(button.get_name() == SEARCH_BUTTON for button in buttons):
                return node
        raise AssertionError(f"the widgets of panel {side} could not be told apart")

    @_read_whole
    def path_entry(self, side=0):
        """A panel's path entry: 0 is the left one, 1 the right.

        Looked for under the panel itself, not counted across the window: an entry on a
        stack page out of sight is not in the tree at all — behind the breadcrumbs, or the
        line of a search's results — and the other panel's would have taken its place in
        the count. A dialog's entry is not among them: a dialog is a window of its own.
        Neither is the quick search's field, told apart by its name, the path entry having
        none.
        """
        entries = [
            entry
            for entry in self.find_all("text", root=self._panel_root(side))
            if entry.get_name() != QUICK_SEARCH
        ]
        if not entries:
            raise AssertionError(f"panel {side} shows no path entry")
        return entries[0]

    @_read_whole
    def refresh_button(self, side=0):
        """A panel's refresh button: 0 is the left one, 1 the right. Each panel has one,
        named alike, so it is looked for under the panel."""
        for button in self.find_all("push button", root=self._panel_root(side)):
            if button.get_name() == REFRESH_BUTTON:
                return button
        raise AssertionError(f"panel {side} has no refresh button")

    def refresh(self, side=0):
        """Presses a panel's refresh button, as a click does."""
        if not self.refresh_button(side).do_action(0):
            raise AssertionError(f"could not press panel {side}'s refresh button")

    @_read_whole
    def panel_path(self, side=0):
        """What a panel's path entry says — a path, or the address of a server."""
        entry = self.path_entry(side)
        return Atspi.Text.get_text(entry, 0, Atspi.Text.get_character_count(entry))

    @_read_whole
    def quick_search(self):
        """The quick search under the list, while one is on: ``(text, found)``, or None.

        A hidden field is not in the tree at all, and only the panel with the keyboard can
        be searching — leaving a list ends its search — so the one field there is the one.
        Nothing found is ``INVALID_ENTRY``, which the field sets along with its red.
        """
        for field in self.find_all("text", root=self.main_window()):
            if field.get_name() == QUICK_SEARCH:
                text = Atspi.Text.get_text(field, 0, Atspi.Text.get_character_count(field))
                found = not field.get_state_set().contains(Atspi.StateType.INVALID_ENTRY)
                return text, found
        return None

    # --- searching the tree ---

    def open_search(self, key="f", mods=("ctrl",)):
        """Opens the search dialog by its keys — Ctrl+F unless told otherwise — for the
        active panel."""
        self.press(key, mods=list(mods))
        return self.wait_for_dialog(SEARCH_DIALOG)

    def search_field(self, dialog, title):
        """A text field of the search dialog by its title. An `AdwEntryRow` is a ``list
        item`` named by its title twice, and the ``text`` inside it by its title once; the
        rows lie deeper than a popover's contents."""
        return self.find("text", title, root=dialog, depth=DIALOG_DEPTH)

    def field_text(self, field):
        return Atspi.Text.get_text(field, 0, Atspi.Text.get_character_count(field))

    def search_switch(self, dialog, title):
        """A switch of the search dialog: a row's, or the one that turns a filter on — a
        ``check box`` named by its row's title, and once the filter is open by its rows'
        titles too, hence by the start."""
        for _ in _deadline(ACTION_TIMEOUT):
            for box in self.find_all("check box", root=dialog, depth=DIALOG_DEPTH):
                if (box.get_name() or "").startswith(title):
                    return box
        raise Timeout(f"no switch {title!r} in the search dialog")

    def set_search_number(self, dialog, title, value):
        """Sets a number of the search dialog's filters. An `AdwSpinRow` is a ``text`` named
        by its title, with a ``spin button`` inside that takes a value over AT-SPI.

        Under GTK 4.22 and libadwaita 1.9 the rows of an `AdwExpanderRow` are not in the
        tree at all — open or not, to a client that has walked the dialog before or not —
        though they are on screen. The filter's switch still is, named after the filter
        and then after its rows' titles; so a number that is its filter's first is reached
        from the switch by Tab and typed in, as a hand would. Any other is not reachable.
        """
        for _ in _deadline(ACTION_TIMEOUT):
            for row in self.find_all("text", root=dialog, depth=DIALOG_DEPTH):
                if row.get_name() == title:
                    spin = self.find("spin button", root=row, depth=DIALOG_DEPTH)
                    Atspi.Value.set_current_value(spin, float(value))
                    return
            for switch in self.find_all("check box", root=dialog, depth=DIALOG_DEPTH):
                _, _, rows = (switch.get_name() or "").partition(" ")
                if rows.startswith(title + " "):
                    self.tab_to(switch)
                    self.press("Tab")
                    self.press("a", mods=["ctrl"])
                    for char in str(value):
                        self.press(char)
                    # Leaving the field is what makes a spin button take its text.
                    self.press("Tab")
                    return
        raise Timeout(f"no number {title!r} in the search dialog")

    def search(self, names="", text=None, look_in=None, switches=(), numbers=None, dialog=None):
        """Searches from the active panel — or with a dialog already open — and waits for
        it to end: what the line under the results says then.

        `switches` are turned over by their titles: a filter's turns it on, with its
        defaults (sizes in megabytes, "not older than 7 days") unless `numbers` sets them.
        """
        dialog = dialog if dialog is not None else self.open_search()
        if look_in is not None:
            self.type_into(self.search_field(dialog, "Look in"), look_in)
        self.type_into(self.search_field(dialog, "Name"), names)
        if text is not None:
            self.type_into(self.search_field(dialog, "Text inside"), text)
        for title in switches:
            self.search_switch(dialog, title).do_action(0)
        for title, value in (numbers or {}).items():
            self.set_search_number(dialog, title, value)
        self.click("Find", root=dialog, depth=DIALOG_DEPTH)
        self.wait_for_dialog_closed(SEARCH_DIALOG)
        return self.wait_for_search()

    @_read_whole
    def search_statuses(self):
        """What the line under the results says, in each panel showing results: the
        line is not in the tree while a panel shows a folder."""
        return [
            name
            for label in self.find_all("label", root=self.main_window())
            if SEARCH_FOUND in (name := label.get_name() or "")
        ]

    def wait_for_search(self, timeout=ACTION_TIMEOUT):
        """Waits for a search to end, and gives what the line under its results says."""
        for _ in _deadline(timeout):
            done = [status for status in self.search_statuses() if SEARCH_RUNNING not in status]
            if done:
                return done[0]
        raise Timeout(f"the search never ended: {self.search_statuses()}")

    def go_to(self, text):
        """Types a line into the active panel's path entry and presses Enter.

        Ctrl+L is what gets the entry the keyboard; nothing over AT-SPI can — its
        ``activate`` action reports success and emits nothing, `Component.grab_focus`
        raises, and its extents come back at (0, 0), so there is nowhere to click either.
        Setting the text *does* work over AT-SPI, and once the entry has the focus an Enter
        sent through XTEST activates it. Needs the keyboard, so NEEDS_KEYBOARD.
        """
        self.press("l", mods=["ctrl"])
        self.type_into(self.path_entry(self._active_side()), text)
        self.press("Return")

    def _active_side(self):
        """Which panel's entry Ctrl+L has just focused: the one holding the focus now."""
        for side in (0, 1):
            try:
                entry = self.path_entry(side)
            except AssertionError:
                continue
            if entry.get_state_set().contains(Atspi.StateType.FOCUSED):
                return side
        raise AssertionError("Ctrl+L focused neither path entry")

    # --- the bookmarks ---

    BOOKMARKS_BUTTON = "Bookmarks"

    def write_bookmarks(self, bookmarks):
        """Writes GTK's bookmarks file in the temporary config home: `(uri, name)` each, a
        name of None leaving the bookmark to be named by its place. The application watches
        the file, so this works while it runs as well as before it starts."""
        folder = os.path.join(self._config_home, "gtk-3.0")
        os.makedirs(folder, exist_ok=True)
        lines = [uri if name is None else f"{uri} {name}" for uri, name in bookmarks]
        with open(os.path.join(folder, "bookmarks"), "w") as fh:
            fh.write("".join(line + "\n" for line in lines))

    def open_bookmarks_menu(self, expect, side=0):
        """Opens a panel's bookmarks menu once it holds `expect`, and hands back the labels
        of its items. The items are buttons in one box — see bookmarks.rs — so they are read
        from the one asked for; the button is found by its name, pinned in the markup."""
        buttons = [
            button
            for button in self.find_all("toggle button", root=self.main_window())
            if button.get_name() == self.BOOKMARKS_BUTTON
        ]
        if len(buttons) <= side:
            raise AssertionError(f"panel {side} has no bookmarks button")
        self._open_menu_of(buttons[side])
        item = self.find(
            "push button", expect, root=self.app_root(), timeout=ACTION_TIMEOUT,
            depth=POPOVER_DEPTH,
        )
        return [
            child.get_name()
            for child in _children(item.get_parent())
            if role_of(child) == "push button"
        ]

    def click_bookmark(self, label):
        """Picks an item of the open bookmarks menu by its label."""
        self.click(label, root=self.app_root(), depth=POPOVER_DEPTH)

    # --- the network menu ---

    NETWORK_BUTTON = "Network locations"
    CONNECT_ITEM = "Connect to server…"
    FORGET_ITEM = 'Forget the server "{}"'

    @_read_whole
    def admin_buttons(self):
        """The two lock buttons, left first; none where gvfs's admin backend is missing,
        which is when the application hides them — and a hidden widget is not in the
        tree."""
        return [
            button
            for button in self.find_all("toggle button", root=self.main_window())
            if button.get_name() == ADMIN_BUTTON
        ]

    def open_network_menu(self, side=0):
        """Opens a panel's network menu and hands back the labels of its items.

        The button is a `GtkMenuButton`, so its AT-SPI role is ``toggle button``, and it
        is found by name — the tooltip is what names it, the same way the MD5 switch in
        the copy dialog is found. Index would not do: the volumes dropdown's own button
        is a toggle button too.
        """
        buttons = [
            button
            for button in self.find_all("toggle button", root=self.main_window())
            if button.get_name() == self.NETWORK_BUTTON
        ]
        if len(buttons) <= side:
            raise AssertionError(f"panel {side} has no network button")

        self._open_menu_of(buttons[side])
        for _ in _deadline(ACTION_TIMEOUT):
            items = self.network_menu_items()
            if items:
                return items
        raise Timeout("the network menu never opened")

    def network_menu_items(self):
        """The labels of the items in the open network menu, in order.

        Found from the one item that is always there: everything in the menu is a child of
        the same box. Items are push buttons rather than list rows precisely so this is
        possible — see connect.rs.

        A server's row is a box of two buttons, the item and the one that forgets it, so
        what the row *is* is the first button in it. The connect item is a button of its
        own. That extra level is also why the search goes deeper than the default: a menu
        item sits about a dozen nodes down before any of this.
        """
        try:
            connect = self.find(
                "push button", self.CONNECT_ITEM,
                root=self.app_root(), timeout=1, depth=POPOVER_DEPTH,
            )
        except Timeout:
            return []

        items = []
        for child in _children(connect.get_parent()):
            # The row of a server just forgotten goes while it is read: a CI run on Wayland
            # met it. It is no item any more, and the next look finds the menu settled.
            try:
                if role_of(child) == "push button":
                    items.append(child.get_name())
                    continue
                buttons = [c for c in _children(child) if role_of(c) == "push button"]
                if buttons:
                    items.append(buttons[0].get_name())
            except GLib.Error as error:
                if not gone(error, below_root=True):
                    raise
        return items

    def click_network_item(self, label):
        """Activates an item of the open network menu by its label."""
        self.click(label, root=self.app_root(), depth=POPOVER_DEPTH)

    def forget_network_server(self, label):
        """Drops a server from the menu, through the button on its row."""
        self.click(self.FORGET_ITEM.format(label), root=self.app_root(), depth=POPOVER_DEPTH)

    # --- the context menu ---

    def open_context_menu(self, key="Menu", mods=()):
        """Opens the file list's context menu from the keyboard and hands back its items.

        A right click cannot be sent over AT-SPI — the rows report no coordinates — but the
        Menu key and Shift+F10 open the same menu, under the cursor's row.
        """
        self.press(key, mods=mods)
        for _ in _deadline(ACTION_TIMEOUT):
            items = self.menu_items()
            if items:
                return items
        raise Timeout("the context menu never opened")

    @_read_whole
    def menu_items(self):
        """The items of the menu that is open, in order, as ``MenuItem``s.

        An item of a ``GtkPopoverMenu`` has no accessible name in GTK 4.14. It does have a
        ``labelled-by`` relation, and the label at the other end gives the text through
        the Text interface — measured. Only items that are showing count: a submenu's page
        is in the tree while the main page is up, and a closed menu can linger in it.
        """
        found = []
        _collect_roles(self.app_root(), MENU_ITEM_ROLES, found, limit=MENU_DEPTH)
        items = []
        for node in found:
            states = node.get_state_set()
            if not states.contains(Atspi.StateType.SHOWING):
                continue
            items.append(MenuItem(
                _menu_text(node),
                states.contains(Atspi.StateType.SENSITIVE),
                states.contains(Atspi.StateType.CHECKED),
                node,
            ))
        return items

    def menu_texts(self):
        """The text of each item of the open menu."""
        return [item.text for item in self.menu_items()]

    def click_menu_item(self, text):
        """Activates the open menu's item with this text — a submenu's opens it."""
        for item in self.menu_items():
            if item.text == text:
                if not item.node.do_action(0):
                    raise AssertionError(f"could not click {text!r}")
                return
        raise AssertionError(f"no menu item {text!r} in {self.menu_texts()}")

    def wait_for_menu_closed(self):
        for _ in _deadline(ACTION_TIMEOUT):
            if not self.menu_items():
                return
        raise Timeout("the menu never closed")

    def wait_for_file_in_panel(self, name, side=0, timeout=ACTION_TIMEOUT):
        """Waits for the name to show up in the list — a panel refreshes asynchronously."""
        for _ in _deadline(timeout):
            if name in self.panel_files(side, timeout=0.5):
                return
        raise Timeout(f"{name!r} never appeared in panel {side}")


def has_action(node):
    """Whether a node offers anything to do over AT-SPI."""
    action = node.get_action_iface()
    return action is not None and action.get_n_actions() > 0


def role_of(node):
    """A node's role, by the name this suite uses for it: GTK 4.14's and libatspi 2.52's
    (Ubuntu 24.04), which the tests were written against.

    Ubuntu 26.04 renamed two, and each failed a run of tests:

    - libatspi 2.60 calls ``ATSPI_ROLE_PUSH_BUTTON`` "button" — the same role, 43 — so
      every lookup of a button missed;
    - GTK 4.22 gives a ``GtkSwitch`` a role of its own, "switch", where 4.14 said "check
      box", and an ``AdwSwitchRow`` that role too, where 4.14 said "list item". Both are
      named by the row's title; the switch has a ``toggle`` action and the row none, which
      is what tells them apart here.
    """
    role = node.get_role()
    if role == Atspi.Role.PUSH_BUTTON:
        return "push button"
    if role == getattr(Atspi.Role, "SWITCH", None):
        return "check box" if has_action(node) else "list item"
    return node.get_role_name()


def _children(node):
    """A node's children, skipping the ones AT-SPI hands back as None."""
    return [
        child
        for child in (node.get_child_at_index(i) for i in range(node.get_child_count()))
        if child is not None
    ]


# libatspi's error codes, which its introspection data does not carry (AtspiError):
# 0 is the application gone, 1 a call that failed — for a node, one that is gone.
_ATSPI_APPLICATION = 0
_ATSPI_IPC = 1


def gone(error, below_root=False):
    """Whether an AT-SPI error says the node itself is gone: a row its list replaced, or
    any widget destroyed, between being listed and being read — "no interface Accessible
    on the object". It failed a walk of the tree one run in a few, on X11 and on Wayland
    alike.

    "The application no longer exists" is that too for a node `below_root` of a walk: a
    window closing while it is walked. GTK 4.14 says so of every node in it, and a search
    begun at once after the F5 dialog's "Copy" went into that dialog — on 24.04 every
    time, failing two tests in CI. The root of a walk saying it is the application gone, a
    crash, and is left to the caller; a search that polls meets it there at its next look."""
    if error.domain != "atspi_error":
        return False
    return error.code == _ATSPI_IPC or (below_root and error.code == _ATSPI_APPLICATION)


def _search(node, role, label, depth=0, limit=SEARCH_DEPTH):
    try:
        if role_of(node) == role and (label is None or node.get_name() == label):
            return node
        children = _children(node) if depth < limit else []
    except GLib.Error as error:
        if not gone(error, below_root=depth > 0):
            raise
        return None
    for child in children:
        hit = _search(child, role, label, depth + 1, limit)
        if hit is not None:
            return hit
    return None


def _cells(row):
    """The text of a file-list row's cells, or [] for a row that has none (the header) —
    or that is gone."""
    try:
        return [child.get_name() for child in _children(row) if role_of(child) == "table cell"]
    except GLib.Error as error:
        if not gone(error):
            raise
        return []


class MenuItem(typing.NamedTuple):
    text: str
    sensitive: bool
    checked: bool
    node: object


def _menu_text(item):
    """A menu item's text, off the label it is labelled by."""
    for relation in item.get_relation_set():
        if relation.get_relation_type() != Atspi.RelationType.LABELLED_BY:
            continue
        for i in range(relation.get_n_targets()):
            try:
                return Atspi.Text.get_text(relation.get_target(i), 0, -1)
            except Exception:
                continue
    return item.get_name()


def _collect_roles(node, roles, out, depth=0, limit=SEARCH_DEPTH):
    """Like _collect, for several roles at once, in the order of the tree."""
    try:
        matches = role_of(node) in roles
        children = _children(node) if depth < limit else []
    except GLib.Error as error:
        if not gone(error, below_root=depth > 0):
            raise
        return
    if matches:
        out.append(node)
    for child in children:
        _collect_roles(child, roles, out, depth + 1, limit)


def _collect(node, role, out, depth=0, limit=SEARCH_DEPTH):
    _collect_roles(node, (role,), out, depth, limit)
