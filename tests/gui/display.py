# SPDX-License-Identifier: GPL-3.0-or-later

"""The display the GUI tests run on: where their keys and clicks go, where a window is on
the screen, and how a window is closed the way its X button closes it.

Everything above this — AT-SPI, the driver's lookups, the tests — is the same whatever
the display; this module is the part that is not. ``GRUSTYFM_GUI_DISPLAY`` chooses:

* ``x11``, the default: Xvfb and a window manager, input through XTEST;
* ``wayland``: a headless GNOME Shell, which ``tests/gui/wayland-session.sh`` starts and
  sets this for, input through Mutter's RemoteDesktop API.
"""

import json
import os
import time

from gi.repository import Gio, GLib

# The buttons, by the numbers X gives them.
BUTTON_LEFT, BUTTON_MIDDLE, BUTTON_RIGHT = 1, 2, 3


def kind():
    """Which display this run is on: ``x11`` or ``wayland``."""
    chosen = os.environ.get("GRUSTYFM_GUI_DISPLAY", "x11")
    if chosen not in DISPLAYS:
        raise RuntimeError(f"GRUSTYFM_GUI_DISPLAY={chosen!r}; known: {sorted(DISPLAYS)}")
    return chosen


def for_app(pid):
    """The display, as one application started by a test sees it."""
    return DISPLAYS[kind()](pid)


def keyboard_supported():
    """Whether keys can be sent to the application on this display."""
    return DISPLAYS[kind()].keyboard_supported()


def gdk_backend():
    """What GDK_BACKEND the application is started with on this display."""
    return DISPLAYS[kind()].gdk_backend


def _has_window_manager():
    """Whether the current X display has a window manager."""
    try:
        from Xlib import X, display as xdisplay

        disp = xdisplay.Display()
        atom = disp.intern_atom("_NET_SUPPORTING_WM_CHECK")
        return disp.screen().root.get_full_property(atom, X.AnyPropertyType) is not None
    except Exception:
        return False


class X11Display:
    """Xvfb, and XTEST for the input.

    GNOME 50 has no X11 session, so this is the legacy run: it checks that the application
    still works where there is X.
    """

    gdk_backend = "x11"
    # AT-SPI gives no place for a widget in GTK 4.14 — (0, 0) for all of them — so the rows
    # are found on screen pictures instead (`App.row_geometry`).
    window_coordinates = False

    def __init__(self, pid):
        self.pid = pid
        self._xdisplay = None
        self._xwindow = None
        # Asked once: the question opens an X connection of its own, and it would be asked
        # before every event otherwise.
        self._window_manager = None

    @staticmethod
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

    # --- input ---

    def _ensure_x_focus(self):
        """Gives the application window the X input focus — only if nobody else will.

        With no window manager the focus belongs to nobody and XTEST events go nowhere,
        so we assign it ourselves. When a WM is present, though, there must be no
        meddling: it reparents the window into a frame, and focusing that frame takes
        the focus away from the application instead (measured under openbox — even the
        window accelerators stopped working).
        """
        if self._window_manager is None:
            self._window_manager = _has_window_manager()
        if self._xwindow is not None or self._window_manager:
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
                if prop and prop.value[0] == self.pid:
                    best = win
                    break
                best = best or win
            except Exception:
                continue
        if best is None:
            raise AssertionError(
                "The application's X window was not found — are the tests running "
                "outside X11? tests/gui/x11-session.sh is what it takes."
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

    def _send(self, event, detail=0, x=0, y=0):
        from Xlib.ext import xtest

        self._ensure_x_focus()
        self._keycode(0xFF1B)  # makes sure the X connection is open
        xtest.fake_input(self._xdisplay, event, detail, x=x, y=y)
        self._xdisplay.sync()

    def key(self, keysym, pressed):
        """Presses or lets go of the key that types `keysym`."""
        from Xlib import X

        self._ensure_x_focus()
        self._send(X.KeyPress if pressed else X.KeyRelease, self._keycode(keysym))

    def move(self, x, y):
        """Moves the pointer to a screen point."""
        from Xlib import X

        self._send(X.MotionNotify, x=x, y=y)

    def button(self, number, pressed):
        """Presses or lets go of a mouse button: BUTTON_LEFT, _MIDDLE or _RIGHT."""
        from Xlib import X

        self._send(X.ButtonPress if pressed else X.ButtonRelease, number)

    # --- windows ---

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

        With no `title` it is the main window: one that is over no other. With `title` given,
        only the window whose _NET_WM_NAME matches is returned. That property is a
        UTF8_STRING, so it is decoded rather than compared as bytes — every dialog title
        in this suite is Russian.
        """
        from Xlib import X, display as xdisplay
        # Here and not at the top: the driver imports this module.
        from driver import ACTION_TIMEOUT, Timeout, _deadline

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
                    if prop and prop.value[0] == self.pid:
                        protos = win.get_full_property(wm_protocols, X.AnyPropertyType)
                        attributes = win.get_attributes()
                        if (
                            attributes.map_state == X.IsViewable
                            and not attributes.override_redirect
                            and protos is not None
                            and wm_delete in list(protos.value)
                        ):
                            if title is None:
                                # A dialog stands over the main window, and is found first.
                                if win.get_wm_transient_for() is None:
                                    return d, win, wm_protocols, wm_delete
                                continue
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

    def close(self, title=None):
        """Closes a window of ours as its X button does — the main one, or the one titled
        `title` — by sending it WM_DELETE_WINDOW."""
        from Xlib import X, protocol

        d, target, wm_protocols, wm_delete = self._find_closable_window(title)
        target.send_event(
            protocol.event.ClientMessage(
                window=target,
                client_type=wm_protocols,
                data=(32, [wm_delete, X.CurrentTime, 0, 0, 0]),
            ),
            event_mask=X.NoEventMask,
        )
        d.flush()

    def window_box(self):
        """The main window's place on the screen: (x, y, width, height)."""
        d, win, *_ = self._find_closable_window()
        geometry = win.get_geometry()
        origin = win.translate_coords(d.screen().root, 0, 0)
        return -origin.x, -origin.y, geometry.width, geometry.height

    def resize(self, width, height):
        """Asks for the main window to be `width` × `height`, as a hand dragging its corner
        would: the window manager is asked, and the client told."""
        d, win, *_ = self._find_closable_window()
        win.configure(width=width, height=height)
        d.sync()

    def place(self, x, y):
        """Asks for the main window to stand with its corner at a screen point, as a hand
        dragging it there would."""
        d, win, *_ = self._find_closable_window()
        win.configure(x=int(x), y=int(y))
        d.sync()

    def snapshot(self, box):
        """The pixels of `box` on the screen, a row of bytes per line."""
        from Xlib import X, display as xdisplay

        x, y, width, height = box
        d = xdisplay.Display()
        data = d.screen().root.get_image(x, y, width, height, X.ZPixmap, 0xFFFFFFFF).data
        stride = len(data) // height
        return [data[line * stride:(line + 1) * stride] for line in range(height)]


_SHELL = ("org.gnome.Shell", "/org/gnome/Shell", "org.gnome.Shell")
_REMOTE_DESKTOP = "org.gnome.Mutter.RemoteDesktop"
_SCREEN_CAST = "org.gnome.Mutter.ScreenCast"

# Mutter takes the evdev codes of the buttons.
_EVDEV_BUTTON = {BUTTON_LEFT: 0x110, BUTTON_RIGHT: 0x111, BUTTON_MIDDLE: 0x112}


class _Bus:
    """The calls this module makes, on the session bus the shell is on."""

    def __init__(self):
        self.connection = Gio.bus_get_sync(Gio.BusType.SESSION)

    def call(self, name, path, interface, method, signature=None, args=(), reply=None):
        result = self.connection.call_sync(
            name, path, interface, method,
            GLib.Variant(signature, tuple(args)) if signature else None,
            GLib.VariantType(reply) if reply else None,
            Gio.DBusCallFlags.NONE, -1, None,
        )
        return result.unpack() if result is not None else None

    def property(self, name, path, interface, prop):
        return self.call(name, path, "org.freedesktop.DBus.Properties", "Get",
                         "(ss)", (interface, prop), "(v)")[0]

    def eval(self, script):
        """Runs JavaScript in the shell, and gives back what it returned.

        The shell runs it only in unsafe mode, which the wrapper's extension turns on.
        """
        ok, result = self.call(*_SHELL, "Eval", "(s)", (script,), "(bs)")
        if not ok:
            raise RuntimeError(
                f"the shell would not evaluate {script!r}: {result!r} — is unsafe mode on? "
                "tests/gui/wayland-session.sh is what turns it on"
            )
        return json.loads(result) if result else None


class _Input:
    """A RemoteDesktop session, for keys and the pointer — one for the whole run.

    Absolute pointer positions need a screen cast to be relative to, so the session records
    the monitor too; no frame of it is ever read, but the stream needs PipeWire running.
    """

    def __init__(self, bus):
        self.bus = bus
        self.session = bus.call(_REMOTE_DESKTOP, "/org/gnome/Mutter/RemoteDesktop",
                                _REMOTE_DESKTOP, "CreateSession", reply="(o)")[0]
        session_id = bus.property(_REMOTE_DESKTOP, self.session,
                                  _REMOTE_DESKTOP + ".Session", "SessionId")
        cast = bus.call(_SCREEN_CAST, "/org/gnome/Mutter/ScreenCast", _SCREEN_CAST,
                        "CreateSession", "(a{sv})",
                        ({"remote-desktop-session-id": GLib.Variant("s", session_id)},), "(o)")[0]
        connector, width, height = bus.eval(
            "(() => { const m = global.backend.get_monitor_manager().get_monitors()[0];"
            " const r = global.display.get_monitor_geometry(0);"
            " return [m.get_connector(), r.width, r.height]; })()"
        )
        self.stream = bus.call(_SCREEN_CAST, cast, _SCREEN_CAST + ".Session", "RecordMonitor",
                               "(sa{sv})", (connector, {}), "(o)")[0]
        self.notify("Start")
        time.sleep(0.5)
        # The session's devices come into being with their first event, and until then the
        # seat has none. Without a keyboard GTK never took its window for active: nothing
        # in it reported FOCUSED, though the shell had given it the focus, and the first
        # key only activated it — a Down left the cursor on "..". So Shift is tapped once.
        # And the first button press went nowhere until the pointer had moved once (the
        # click that should have put the cursor on a row left it where it was; the same
        # click again worked). Moved to the bottom-right corner: the top-left one is the
        # shell's hot corner, should the setting that turns it off ever be lost.
        self.notify("NotifyKeyboardKeysym", "(ub)", 0xFFE1, True)
        self.notify("NotifyKeyboardKeysym", "(ub)", 0xFFE1, False)
        self.move(width - 1, height - 1)
        time.sleep(0.3)

    def notify(self, method, signature=None, *args):
        self.bus.call(_REMOTE_DESKTOP, self.session, _REMOTE_DESKTOP + ".Session",
                      method, signature, args)

    def move(self, x, y):
        self.notify("NotifyPointerMotionAbsolute", "(sdd)", self.stream, float(x), float(y))


class WaylandDisplay:
    """A headless GNOME Shell, and Mutter's RemoteDesktop API for the input — what a GNOME
    session is now. ``tests/gui/wayland-session.sh`` starts the shell; see there."""

    gdk_backend = "wayland"
    # GTK 4.22 gives a widget's place in its window over AT-SPI, and the shell gives the
    # window's on the screen: the rows are found without pictures.
    window_coordinates = True
    _input = None

    def __init__(self, pid):
        self.pid = pid
        self._bus = _Bus()
        self._focused = False
        if WaylandDisplay._input is None:
            WaylandDisplay._input = _Input(self._bus)

    @staticmethod
    def keyboard_supported():
        """Always: the shell is the run's own, so there is nobody's focus to take."""
        return True

    def _ensure_focus(self):
        """Waits, before the first key, for the shell to give one of our windows the
        keyboard.

        The application turns up on AT-SPI before the shell has mapped its window, and a
        key sent before then goes to whatever holds the focus, or nowhere. Should the focus
        not come at all — another application's window keeping it, as Sushi's did — that
        is said here, naming the window that has it, rather than as keys that seemed not to
        work: a few tests in one full run lost every key, and nothing said where they went.
        """
        if self._focused:
            return
        from driver import ACTION_TIMEOUT, Timeout, _deadline

        holder = None
        for _ in _deadline(ACTION_TIMEOUT):
            holder = self._bus.eval(
                "(w => w ? [w.get_pid(), w.get_title(), w.get_wm_class()] : null)"
                "(global.display.focus_window)"
            )
            if holder is not None and holder[0] == self.pid:
                self._focused = True
                return
        raise Timeout(f"the shell never gave our window the keyboard; it is with {holder!r}")

    def key(self, keysym, pressed):
        self._ensure_focus()
        self._input.notify("NotifyKeyboardKeysym", "(ub)", keysym, pressed)

    def move(self, x, y):
        self._input.move(x, y)

    def button(self, number, pressed):
        self._input.notify("NotifyPointerButton", "(ib)", _EVDEV_BUTTON[number], pressed)

    def _windows(self, then):
        """JavaScript that finds our windows, as `windows`, and goes on with `then`."""
        return (
            "(() => { const windows = global.get_window_actors().map(a => a.meta_window)"
            f".filter(w => w.get_pid() === {self.pid}); {then} }})()"
        )

    def _wait_for(self, script, what):
        from driver import ACTION_TIMEOUT, Timeout, _deadline

        for _ in _deadline(ACTION_TIMEOUT):
            found = self._bus.eval(script)
            if found is not None:
                return found
        raise Timeout(f"no {what} of ours on the shell")

    def window_box(self):
        """The main window's place on the screen: (x, y, width, height).

        Its frame, which is where GTK counts a widget's place from — not its buffer, which
        is wider by the shadow (25 pixels round a window that is not maximized; a drag
        measured from the buffer missed its row).
        """
        return tuple(self._wait_for(self._windows(
            "const w = windows.find(w => !w.get_transient_for());"
            " if (!w) return null; const r = w.get_frame_rect();"
            " return [r.x, r.y, r.width, r.height];"
        ), "main window"))

    def resize(self, width, height):
        """Has the shell make the main window's frame `width` × `height`, where it stands —
        as a resize by the user: the client is sent the new size."""
        self._wait_for(self._windows(
            "const w = windows.find(w => !w.get_transient_for());"
            " if (!w) return null; const r = w.get_frame_rect();"
            f" w.move_resize_frame(true, r.x, r.y, {int(width)}, {int(height)}); return true;"
        ), "main window")

    def place(self, x, y):
        """Has the shell put the main window's frame with its corner at a screen point."""
        self._wait_for(self._windows(
            "const w = windows.find(w => !w.get_transient_for());"
            f" if (!w) return null; w.move_frame(true, {int(x)}, {int(y)}); return true;"
        ), "main window")

    def snapshot(self, box):
        raise NotImplementedError("on Wayland the rows are placed by AT-SPI, not by pictures")

    def close(self, title=None):
        """Closes a window of ours as its X button does — the main one, or the one titled
        `title`: the shell asks the client to close it, ``xdg_toplevel.close``, just as for
        a click on the button."""
        match = "!w.get_transient_for()" if title is None else f"w.get_title() === {json.dumps(title)}"
        self._wait_for(self._windows(
            f"const w = windows.find(w => {match});"
            " if (!w) return null; w.delete(global.get_current_time()); return true;"
        ), "window" if title is None else f"window titled {title!r}")


DISPLAYS = {"x11": X11Display, "wayland": WaylandDisplay}
