# SPDX-License-Identifier: GPL-3.0-or-later

"""The driver for grustyfm's GUI tests, over AT-SPI.

The application is started with an isolated HOME, so both panels open in a prepared
directory and the starting state is deterministic.

The full set, keyboard scenarios included::

    env -u WAYLAND_DISPLAY GRUSTYFM_GUI_KEYBOARD=1 xvfb-run -a \\
      dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; pytest tests/gui/ -v'

A quick run on the live session (the keyboard tests skip themselves)::

    pytest tests/gui/ -v

Why the wrapper looks like that — every part was measured, none of it inferred from
the documentation:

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
* ``XDG_RUNTIME_DIR=$(mktemp -d)`` is what makes the archive tests work, and it has to be
  set **outside** ``dbus-run-session``, not by this driver. gvfsd is started by D-Bus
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

import glob
import os
import shutil
import signal
import subprocess
import tempfile
import time
import typing
import zipfile

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

REPO_ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
BINARY = os.path.join(REPO_ROOT, "target", "debug", "grustyfm")
APP_ID = "com.github.grustyfm"
SCHEMA_SOURCE = os.path.join(REPO_ROOT, "data", f"{APP_ID}.gschema.xml")

# Settings every test starts with, unless it asks for something else.
#
# The external previewer is turned off because the tests assert on the built-in viewer's
# window. Its default is on, and under ``dbus-run-session`` the fresh bus can see the
# system-wide org.gnome.NautilusPreviewer.service — so on a machine with gnome-sushi
# installed F3 would really start Sushi and the viewer window would never appear.
#
# The breadcrumbs are pinned off, though that is their default too: in their place the
# path entry is a hidden page of a stack, and `panel_path` reads the entry. A test that
# wants them asks for them.
DEFAULT_SETTINGS = {"use-external-previewer": "false", "path-breadcrumbs": "false"}

# The locale the application is started in. It has to be an actual, generated locale:
# glibc treats C.UTF-8 as the C locale and then ignores LANGUAGE entirely, so
# "LC_ALL=C.UTF-8 LANGUAGE=ru" yields untranslated text. Measured, not assumed.
RUSSIAN_LOCALE = "ru_RU.UTF-8"
# The untranslated interface, i.e. the msgids themselves.
C_LOCALE = "C.UTF-8"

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
QUICK_SEARCH = "Быстрый поиск"
# What a marked row's name cell says of itself, as its description.
MARKED = "помечен"
# The search of the tree: its dialog's title, and what the line under the results says
# while it runs and once it has found something.
SEARCH_DIALOG = "Поиск файлов"
SEARCH_BUTTON = "Найти файлы"
SEARCH_FOUND = "Найдено:"
SEARCH_RUNNING = "ищу"
# How deep the search dialog's rows are: a box, a group, a list, the row and its boxes —
# and an expander's rows are a list deeper again.
DIALOG_DEPTH = 30
# The lock button on each panel's top row: the folder as the administrator. A toggle button,
# named in the markup. No test presses it — pkexec would ask the developer's own desktop.
ADMIN_BUTTON = "От имени администратора"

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
    # "?" is a shifted key on the usual layouts, so it goes with mods=["ctrl", "shift"]
    "question": 0x003F,
}
# Every lower-case letter and every digit is its own keysym, which is its code point.
KEY.update({char: ord(char) for char in "abcdefghijklmnopqrstuvwxyz0123456789"})

MODIFIER = {"ctrl": 0xFFE3, "shift": 0xFFE1, "alt": 0xFFE9}

_atspi_ready = False
_checked_locales = set()


def _ensure_atspi():
    global _atspi_ready
    if not _atspi_ready:
        Atspi.init()
        _atspi_ready = True


def _ensure_locale(lang):
    """Fails early, and legibly, when the locale a test asks for is not generated.

    Without this the application would silently fall back to the C locale and show the
    untranslated interface, and every lookup by a Russian label would fail as a plain
    "widget not found" — a symptom that says nothing about the real cause.
    """
    if lang in _checked_locales:
        return

    wanted = lang.replace("-", "").replace("_", "").replace(".", "").lower()
    available = subprocess.run(
        ["locale", "-a"], capture_output=True, text=True, check=False
    ).stdout.split()
    if not any(wanted == n.replace("-", "").replace("_", "").replace(".", "").lower() for n in available):
        raise RuntimeError(
            f"the {lang} locale is not generated, so the application cannot be started "
            f"in it. Generate it with: sudo locale-gen {lang} && sudo update-locale"
        )
    _checked_locales.add(lang)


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


def _deadline(timeout):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        yield
        time.sleep(POLL_INTERVAL)


class Timeout(AssertionError):
    """The expected UI state did not arrive in the time allowed."""


def _has_window_manager():
    """Whether the current display has a window manager."""
    try:
        from Xlib import X, display as xdisplay

        disp = xdisplay.Display()
        atom = disp.intern_atom("_NET_SUPPORTING_WM_CHECK")
        return disp.screen().root.get_full_property(atom, X.AnyPropertyType) is not None
    except Exception:
        return False


def gvfs_dir():
    """Where gvfsd-fuse mounts, which is where a mounted archive appears.

    It exists only once gvfs has been used, so its absence does not by itself mean the
    environment is wrong — see the note about ``XDG_RUNTIME_DIR`` at the top of this
    module for the case where it never appears at all.
    """
    return os.path.join(os.environ.get("XDG_RUNTIME_DIR", "/nonexistent"), "gvfs")


def keyboard_supported():
    """Whether keys can be sent to the application.

    XTEST delivers events to whichever window holds the X focus, so on a live session
    the keys would land in the user's own window. The tests must not take that focus
    away, so keyboard scenarios are enabled explicitly — through
    ``GRUSTYFM_GUI_KEYBOARD=1``, which the documented Xvfb wrapper sets.

    Without the variable, the keyboard is enabled only on a display with no WM: there
    is no focus owner there anyway, so there is nobody to take it from.
    """
    forced = os.environ.get("GRUSTYFM_GUI_KEYBOARD")
    if forced is not None:
        return forced == "1"
    return not _has_window_manager()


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
        lang=RUSSIAN_LOCALE,
        settings=None,
        history=(),
        journal=None,
        mtimes=None,
        modes=None,
        apps=None,
    ):
        """files is names, each written with its own name for contents, or {name: contents}.

        links is {name: target}; the target need not exist (a broken link).

        archives is {name: {member path: contents}}, written as zip files with the
        standard library — the archive tests need no external tool. A member path with
        slashes in it creates the folders inside the archive.

        lang pins the application's locale. It has to be pinned: the tests look widgets
        up by their visible label, so an inherited locale would make them pass or fail
        depending on the machine. Pass C_LOCALE to get the untranslated msgids.

        settings is {key: value} of GSettings to seed, merged over DEFAULT_SETTINGS.
        Values are in the syntax ``gsettings set`` takes, i.e. "true"/"false".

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
        """
        _ensure_atspi()
        _ensure_locale(lang)
        self.home = tempfile.mkdtemp(prefix="grustyfm-test-")
        # The history goes to $XDG_STATE_HOME. Outside HOME, so that the folder it creates
        # does not turn up in the panels; and set at all, so that a developer's own
        # XDG_STATE_HOME cannot collect the visits the tests make.
        self.state = tempfile.mkdtemp(prefix="grustyfm-state-")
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
        for name, members in (archives or {}).items():
            with zipfile.ZipFile(os.path.join(self.home, name), "w") as archive:
                for member, contents in members.items():
                    archive.writestr(member, contents)

        # X11 is required: under Wayland XTEST never reaches the application, and
        # broadway strips it of its AT-SPI context entirely.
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
            GDK_BACKEND="x11",
            GSETTINGS_BACKEND="keyfile",
            # Where GIO looks for applications and for which one opens a type; pinned so
            # that a developer's own cannot leak in, and so that `apps` lands there.
            XDG_DATA_HOME=os.path.join(self.home, ".local", "share"),
            XDG_CONFIG_HOME=os.path.join(self.home, ".config"),
        )
        env.pop("WAYLAND_DISPLAY", None)
        # LANGUAGE would be ignored anyway whenever the locale is C or C.UTF-8, so the
        # locale itself is what gets set. It is cleared so that a LANGUAGE inherited
        # from the developer's session cannot override the locale asked for here.
        env.update(LC_ALL=lang, LANG=lang)
        env.pop("LANGUAGE", None)

        try:
            self._seed_settings(env, dict(DEFAULT_SETTINGS, **(settings or {})))
        except BaseException:
            # No compiled schema, say: the application is never started, and the two
            # directories would be left in /tmp — where, sorted by name, they come before
            # the home of any later test that lists /tmp, and push it out of sight.
            shutil.rmtree(self.home, ignore_errors=True)
            shutil.rmtree(self.state, ignore_errors=True)
            raise
        self._env = env

        self.proc = subprocess.Popen(
            [BINARY],
            env=env,
            cwd=REPO_ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
        )
        try:
            self._accessible = self._wait_for_app()
        except BaseException:
            # The application never came up — the fixture will not reach close(),
            # because the object is never handed over. Clean up after ourselves.
            self.close()
            raise

        self._xdisplay = None
        self._xwindow = None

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
        applications = os.path.join(self.home, ".local", "share", "applications")
        defaults = []
        for app_id, spec in apps.items():
            os.makedirs(applications, exist_ok=True)
            script = os.path.join(self.state, f"{app_id}.sh")
            with open(script, "w") as fh:
                fh.write(f'#!/bin/sh\nfor f; do printf "%s\\n" "$f" >> "{self.opened(app_id)}"; done\n')
            os.chmod(script, 0o755)
            with open(os.path.join(applications, f"{app_id}.desktop"), "w") as fh:
                fh.write(
                    "[Desktop Entry]\nType=Application\n"
                    f"Name={spec['name']}\nExec={script} %F\n"
                    f"MimeType={';'.join(spec['types'])};\n"
                )
            if spec.get("default"):
                defaults += [f"{t}={app_id}.desktop" for t in spec["types"]]
        if defaults:
            os.makedirs(os.path.join(self.home, ".config"), exist_ok=True)
            with open(os.path.join(self.home, ".config", "mimeapps.list"), "w") as fh:
                fh.write("[Default Applications]\n" + "\n".join(defaults) + "\n")

    def opened(self, app_id):
        """The file an application from ``apps`` writes the paths it was handed to."""
        return os.path.join(self.state, f"{app_id}.opened")

    def wait_for_opened(self, app_id, timeout=ACTION_TIMEOUT):
        """The paths an application from ``apps`` was handed, once it has been."""
        for _ in _deadline(timeout):
            if os.path.exists(self.opened(app_id)):
                with open(self.opened(app_id)) as fh:
                    lines = fh.read().splitlines()
                if lines:
                    return lines
        raise Timeout(f"{app_id} was never started")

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

    def __exit__(self, *exc):
        self.close()

    def close(self):
        if self.proc.poll() is None:
            self.proc.send_signal(signal.SIGTERM)
            try:
                self.proc.wait(timeout=5)
            except subprocess.TimeoutExpired:
                self.proc.kill()
                self.proc.wait(timeout=5)
        shutil.rmtree(self.home, ignore_errors=True)
        shutil.rmtree(self.state, ignore_errors=True)

    def _find_closable_window(self, title=None):
        """Finds one of our mapped toplevels that accepts WM_DELETE_WINDOW.

        The whole tree, not just the root's children: a window manager reparents the
        client into a frame. And the window must be mapped — GTK also creates an
        unmapped group-leader window that carries _NET_WM_PID and WM_PROTOCOLS just
        like the real one, and silently ignores the close message. Nor may it be
        override-redirect: a popover is a window of its own on X11, mapped and carrying
        the same two properties, and it sits before the main window in the tree — with
        the path entry's completion list up, the close went to the list and nothing
        closed. No window manager sends WM_DELETE_WINDOW to a window it does not manage.

        With `title` given, only the window whose _NET_WM_NAME matches is returned, which
        is how a dialog is told from the main window behind it. That property is a
        UTF8_STRING, so it is decoded rather than compared as bytes — every dialog title
        in this suite is Russian.
        """
        from Xlib import X, display as xdisplay

        d = xdisplay.Display()
        pid_atom = d.intern_atom("_NET_WM_PID")
        wm_protocols = d.intern_atom("WM_PROTOCOLS")
        wm_delete = d.intern_atom("WM_DELETE_WINDOW")
        name_atom = d.intern_atom("_NET_WM_NAME")

        for _ in _deadline(ACTION_TIMEOUT):
            stack = [d.screen().root]
            while stack:
                win = stack.pop()
                try:
                    prop = win.get_full_property(pid_atom, X.AnyPropertyType)
                    if prop and prop.value[0] == self.proc.pid:
                        protos = win.get_full_property(wm_protocols, X.AnyPropertyType)
                        attributes = win.get_attributes()
                        if (
                            attributes.map_state == X.IsViewable
                            and not attributes.override_redirect
                            and protos is not None
                            and wm_delete in list(protos.value)
                        ):
                            if title is None:
                                return d, win, wm_protocols, wm_delete
                            named = win.get_full_property(name_atom, X.AnyPropertyType)
                            if named is not None:
                                value = named.value
                                if isinstance(value, bytes):
                                    value = value.decode("utf-8", "replace")
                                if value == title:
                                    return d, win, wm_protocols, wm_delete
                    stack.extend(win.query_tree().children)
                except Exception:
                    continue

        if title is None:
            raise Timeout("no mapped toplevel of ours accepts WM_DELETE_WINDOW")
        raise Timeout(f"no window of ours titled {title!r} accepts WM_DELETE_WINDOW")

    @staticmethod
    def _send_delete(d, target, wm_protocols, wm_delete):
        from Xlib import X, protocol

        target.send_event(
            protocol.event.ClientMessage(
                window=target,
                client_type=wm_protocols,
                data=(32, [wm_delete, X.CurrentTime, 0, 0, 0]),
            ),
            event_mask=X.NoEventMask,
        )
        d.flush()

    def close_dialog_gracefully(self, title):
        """Closes one dialog the way its X button does, and leaves the app running.

        :meth:`close_window_gracefully` cannot be used for this: it waits for the process
        to exit, so it ends the test. This sends the same WM_DELETE_WINDOW and returns,
        which is the only way to exercise what the application does when a dialog is
        dismissed without any of its buttons being pressed — a path that used to abandon
        a whole copy in silence.
        """
        self._send_delete(*self._find_closable_window(title))

    def close_window_gracefully(self, timeout=20):
        """Closes the window the way the X button does, and returns (exit code, output).

        SIGTERM — what :meth:`close` sends — kills the process outright, so GTK never
        runs dispose and a whole class of teardown bugs stays invisible. This sends the
        WM_DELETE_WINDOW client message instead, which is what a window manager sends
        and what makes GTK shut the window down properly.
        """
        self._send_delete(*self._find_closable_window())

        try:
            output, _ = self.proc.communicate(timeout=timeout)
        except subprocess.TimeoutExpired:
            self.proc.kill()
            self.proc.communicate()
            raise Timeout("the window did not close on WM_DELETE_WINDOW")
        # The pipe is opened in binary mode, and a path in the output need not be UTF-8
        return self.proc.returncode, (output or b"").decode("utf-8", "replace")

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

    def main_window(self):
        return self._accessible.get_child_at_index(0)

    def app_root(self):
        """The application root: its children are every open window.

        Needed for the dialogs without a title (GtkAlertDialog), which main_window()
        cannot see.
        """
        return self._accessible

    def wait_for_dialog(self, title, timeout=ACTION_TIMEOUT):
        """Waits for the window with the given title and returns it."""
        for _ in _deadline(timeout):
            for i in range(self._accessible.get_child_count()):
                win = self._accessible.get_child_at_index(i)
                if win is not None and win.get_name() == title:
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

    def click(self, label, root=None, depth=SEARCH_DEPTH):
        """Clicks a button by its label."""
        button = self.find("push button", label, root=root, depth=depth)
        if not button.do_action(0):
            raise AssertionError(f"could not click {label!r}")

    def type_into(self, widget, text):
        """Types text into an entry field."""
        Atspi.EditableText.set_text_contents(widget, text)

    # --- keyboard ---

    def _ensure_x_focus(self):
        """Gives the application window the X input focus — only if nobody else will.

        With no window manager the focus belongs to nobody and XTEST events go nowhere,
        so we assign it ourselves. When a WM is present, though, there must be no
        meddling: it reparents the window into a frame, and focusing that frame takes
        the focus away from the application instead (measured under openbox — even the
        window accelerators stopped working).
        """
        if self._xwindow is not None or _has_window_manager():
            return
        from Xlib import X, display as xdisplay

        self._xdisplay = xdisplay.Display()
        root = self._xdisplay.screen().root
        pid_atom = self._xdisplay.intern_atom("_NET_WM_PID")

        best = None
        for win in root.query_tree().children:
            try:
                if win.get_attributes().map_state != X.IsViewable:
                    continue
                geom = win.get_geometry()
                if geom.width < 200 or geom.height < 200:
                    continue
                prop = win.get_full_property(pid_atom, X.AnyPropertyType)
                if prop and prop.value[0] == self.proc.pid:
                    best = win
                    break
                best = best or win
            except Exception:
                continue
        if best is None:
            raise AssertionError(
                "The application's X window was not found — are the tests running "
                "outside X11? env -u WAYLAND_DISPLAY xvfb-run -a dbus-run-session -- … "
                "is what it takes."
            )
        best.set_input_focus(X.RevertToParent, X.CurrentTime)
        self._xdisplay.sync()
        self._xwindow = best
        time.sleep(0.3)

    def _keycode(self, keysym):
        from Xlib import display as xdisplay

        if self._xdisplay is None:
            self._xdisplay = xdisplay.Display()
        return self._xdisplay.keysym_to_keycode(keysym)

    def press(self, key, times=1, mods=()):
        """Presses a key: ``press("F5")``, ``press("Down", times=2)``,
        ``press("a", mods=["ctrl"])``.

        Input goes straight through XTEST rather than through
        ``Atspi.generate_keyboard_event``: that call's argument means a keysym for
        ``SYM`` but a keycode for ``PRESS``/``RELEASE``, which makes modifier
        combinations impossible to build — they silently never arrive.
        """
        from Xlib import X
        from Xlib.ext import xtest

        keysym = KEY.get(key)
        if keysym is None:
            raise KeyError(f"unknown key {key!r}; known: {sorted(KEY)}")
        for mod in mods:
            if mod not in MODIFIER:
                raise KeyError(f"unknown modifier {mod!r}; known: {sorted(MODIFIER)}")

        self._ensure_x_focus()
        self._keycode(keysym)  # makes sure the X connection is open
        mod_codes = [self._keycode(MODIFIER[m]) for m in mods]
        key_code = self._keycode(keysym)

        def send(event, code):
            xtest.fake_input(self._xdisplay, event, code)
            self._xdisplay.sync()
            time.sleep(0.05)

        for _ in range(times):
            for code in mod_codes:
                send(X.KeyPress, code)
            send(X.KeyPress, key_code)
            send(X.KeyRelease, key_code)
            for code in reversed(mod_codes):
                send(X.KeyRelease, code)
            time.sleep(0.3)

    def press_holding(self, mods, *keys):
        """Presses `keys` one after another with the modifiers `mods` held down throughout,
        as a hand holding Shift does — :meth:`press` lets them go after every key."""
        from Xlib import X
        from Xlib.ext import xtest

        self._ensure_x_focus()
        mod_codes = [self._keycode(MODIFIER[m]) for m in mods]
        key_codes = [self._keycode(KEY[key]) for key in keys]

        def send(event, code):
            xtest.fake_input(self._xdisplay, event, code)
            self._xdisplay.sync()
            time.sleep(0.05)

        for code in mod_codes:
            send(X.KeyPress, code)
        for code in key_codes:
            send(X.KeyPress, code)
            send(X.KeyRelease, code)
            time.sleep(0.2)
        for code in reversed(mod_codes):
            send(X.KeyRelease, code)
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
        """Walks the cursor down to the row with the given name."""
        for _ in range(limit):
            if self.focused_row() == name:
                return
            self.press("Down")
        raise Timeout(f"could not walk the cursor to {name!r}; it is at {self.focused_row()!r}")

    # --- the mouse, where AT-SPI gives no coordinates ---

    def _window_box(self):
        """The main window's place on the screen: (x, y, width, height)."""
        d, win, *_ = self._find_closable_window()
        geometry = win.get_geometry()
        origin = win.translate_coords(d.screen().root, 0, 0)
        return -origin.x, -origin.y, geometry.width, geometry.height

    def _snapshot(self, box):
        """The pixels of `box` on the screen, a row of bytes per line."""
        from Xlib import X, display as xdisplay

        x, y, width, height = box
        d = xdisplay.Display()
        data = d.screen().root.get_image(x, y, width, height, X.ZPixmap, 0xFFFFFFFF).data
        stride = len(data) // height
        return [data[line * stride:(line + 1) * stride] for line in range(height)]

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

        AT-SPI reports (0, 0) for every row, so it is measured off the screen. `first` and
        `second` are two rows of the left panel with a row between them: each is selected
        in turn through the quick search, and the lines of pixels that change between the
        two pictures are those two rows — the first losing its highlight, the second gaining
        it. Their middles and their places in the list give the rest. The rows of the right
        panel line up with these, half a window across.
        """
        names = self.panel_files(0)
        i, j = names.index(first), names.index(second)
        if j - i < 2:
            raise ValueError("the two rows must have a row between them")
        box = self._window_box()
        self._select_by_typing(first)
        time.sleep(0.3)
        before = self._snapshot(box)
        self._select_by_typing(second)
        time.sleep(0.3)
        after = self._snapshot(box)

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
        index = self.panel_files(side).index(name)
        return int(x + side * width / 2), int(top + index * height)

    def empty_point(self, geometry, side=0):
        """A screen point below the last row of panel `side`: its folder, for a drop."""
        x, top, height, width = geometry
        return int(x + side * width / 2), int(top + (len(self.panel_files(side)) + 2) * height)

    def mouse_click(self, point, button=1, mods=()):
        """Presses and releases a mouse button at a screen point, through XTEST, with the
        modifiers `mods` held ("ctrl", "shift")."""
        from Xlib import X
        from Xlib.ext import xtest

        self._ensure_x_focus()
        self._keycode(KEY["Escape"])  # makes sure the X connection is open
        d = self._xdisplay
        mod_codes = [self._keycode(MODIFIER[mod]) for mod in mods]
        events = (
            [(X.MotionNotify, 0)]
            + [(X.KeyPress, code) for code in mod_codes]
            + [(X.ButtonPress, button), (X.ButtonRelease, button)]
            + [(X.KeyRelease, code) for code in reversed(mod_codes)]
        )
        for event, detail in events:
            xtest.fake_input(d, event, detail, x=point[0], y=point[1])
            d.sync()
            time.sleep(0.1)
        time.sleep(0.3)

    def drag(self, start, end, button=1, mods=()):
        """Drags with the mouse from `start` to `end`, screen points, through XTEST: down,
        across in steps past GTK's threshold, a moment over the target, up. `mods` are held
        throughout, as a user holds Shift to move."""
        from Xlib import X
        from Xlib.ext import xtest

        self._ensure_x_focus()
        self._keycode(KEY["Escape"])  # makes sure the X connection is open
        d = self._xdisplay

        def send(event, detail=0, x=0, y=0):
            xtest.fake_input(d, event, detail, x=x, y=y)
            d.sync()

        mod_codes = [self._keycode(MODIFIER[mod]) for mod in mods]
        send(X.MotionNotify, x=start[0], y=start[1])
        time.sleep(0.2)
        for code in mod_codes:
            send(X.KeyPress, code)
        send(X.ButtonPress, button)
        time.sleep(0.1)
        steps = 20
        for step in range(1, steps + 1):
            send(
                X.MotionNotify,
                x=int(start[0] + (end[0] - start[0]) * step / steps),
                y=int(start[1] + (end[1] - start[1]) * step / steps),
            )
            time.sleep(0.03)
        time.sleep(0.5)
        send(X.ButtonRelease, button)
        for code in reversed(mod_codes):
            send(X.KeyRelease, code)
        time.sleep(0.3)

    def selection_active(self):
        """Whether the "F3 Просмотр" button is enabled.

        This is not "is anything marked" but "is the row under the cursor viewable": F3
        views that row, marks or none, and update_button_states (app/helpers.rs) greys the
        button out for directories and for "..".
        GTK 4 reports a greyed widget by the absence of ``SENSITIVE``; ``ENABLED``, which
        this used to read, it never sets — so this answered False whatever was selected.
        """
        button = self.find("push button", "F3 Просмотр")
        return button.get_state_set().contains(Atspi.StateType.SENSITIVE)

    # --- panel contents ---

    def panel_rows(self, side=0, timeout=ACTION_TIMEOUT):
        """The rows of a panel's file list, each as the text of its cells, the name first:
        0 is the left panel, 1 the right.

        Read cell by cell because a row's own accessible name is every cell's text run
        together — ``'a.txt text 5 Б 12:02 -rw-r--r--'``. The header is a row too, of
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

    def row_cells(self, name, side=0):
        """The text of every cell in the row of `name`, the name first."""
        for cells in self.panel_rows(side):
            if cells[0] == name:
                return cells
        raise AssertionError(f"no row {name!r} in panel {side}")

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

    def panel_path(self, side=0):
        """What a panel's path entry says — a path, or the address of a server."""
        entry = self.path_entry(side)
        return Atspi.Text.get_text(entry, 0, Atspi.Text.get_character_count(entry))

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
            self.type_into(self.search_field(dialog, "Искать в"), look_in)
        self.type_into(self.search_field(dialog, "Имя"), names)
        if text is not None:
            self.type_into(self.search_field(dialog, "Текст внутри"), text)
        for title in switches:
            self.search_switch(dialog, title).do_action(0)
        for title, value in (numbers or {}).items():
            self.set_search_number(dialog, title, value)
        self.click("Найти", root=dialog, depth=DIALOG_DEPTH)
        self.wait_for_dialog_closed(SEARCH_DIALOG)
        return self.wait_for_search()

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

    # --- the network menu ---

    NETWORK_BUTTON = "Сетевые ресурсы"
    CONNECT_ITEM = "Подключиться к серверу…"
    FORGET_ITEM = 'Забыть сервер "{}"'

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

        # The button toggles, so opening an already-open menu would close it — and the
        # rows would then be read from a popover on its way out.
        if not buttons[side].get_state_set().contains(Atspi.StateType.CHECKED):
            buttons[side].do_action(0)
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
            if role_of(child) == "push button":
                items.append(child.get_name())
                continue
            buttons = [c for c in _children(child) if role_of(c) == "push button"]
            if buttons:
                items.append(buttons[0].get_name())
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


def _search(node, role, label, depth=0, limit=SEARCH_DEPTH):
    if role_of(node) == role and (label is None or node.get_name() == label):
        return node
    if depth >= limit:
        return None
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child is None:
            continue
        hit = _search(child, role, label, depth + 1, limit)
        if hit is not None:
            return hit
    return None


def _cells(row):
    """The text of a file-list row's cells, or [] for a row that has none (the header)."""
    cells = []
    for i in range(row.get_child_count()):
        child = row.get_child_at_index(i)
        if child is not None and role_of(child) == "table cell":
            cells.append(child.get_name())
    return cells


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
    if role_of(node) in roles:
        out.append(node)
    if depth >= limit:
        return
    for child in _children(node):
        _collect_roles(child, roles, out, depth + 1, limit)


def _collect(node, role, out, depth=0, limit=SEARCH_DEPTH):
    if role_of(node) == role:
        out.append(node)
    if depth >= limit:
        return
    for i in range(node.get_child_count()):
        child = node.get_child_at_index(i)
        if child is not None:
            _collect(child, role, out, depth + 1, limit)
