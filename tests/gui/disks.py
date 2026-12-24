#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""The disks the GUI tests see: none, or the sticks a test offers — never the machine's own.

What the volumes dropdown lists comes from gvfs's `gvfs-udisks2-volume-monitor`, a service on
the session's bus that asks the *system's* bus and the kernel: a session of its own hid nothing,
and the dropdown of an application under test offered the developer's disks, one Enter away from
being mounted. So the wrappers have D-Bus start this file in that service's place
(`disks_of_our_own` in runtime-dir.sh). It speaks gvfs's `org.gtk.Private.RemoteVolumeMonitor`,
as much of it as listing and mounting take, and offers nothing until a test asks it to.

Imported, it is the tests' end of it: `with two_sticks() as sticks`. A stick is mounted when the
test says so and not before (`Sticks.mount`): what happens *while* one is being mounted needs no
guess at how long that takes.
"""

import contextlib
import os
import shutil
import tempfile

from gi.repository import Gio, GLib

NAME = "org.gtk.vfs.UDisks2VolumeMonitor"
PATH = "/org/gtk/Private/RemoteVolumeMonitor"
MONITOR = "org.gtk.Private.RemoteVolumeMonitor"
# What the tests say to it, beside what gvfs does.
CONTROL = "io.github.artokarin.GrustyFM.TestDisks"

# A drive, a volume and a mount as gvfs's own client reads them: the same in 1.54 and 1.60.
DRIVE = "(ssssbbbbbbbbuasa{ss}sa{sv})"
VOLUME = "(ssssssbbssa{ss}sa{sv})"
MOUNT = "(ssssssbsassa{sv})"

# How long after a mount appears whoever asked for it is answered, in milliseconds. A real disk
# keeps no order between the two; answered at once, the application sometimes heard that first,
# and what it does on seeing the mount — where it once crashed — was then not reached.
ANSWER_LATER = 300

INTERFACES = f"""<node>
<interface name="{MONITOR}">
  <method name="IsSupported"><arg type="b" direction="out"/></method>
  <method name="List">
    <arg type="a{DRIVE}" direction="out"/>
    <arg type="a{VOLUME}" direction="out"/>
    <arg type="a{MOUNT}" direction="out"/>
  </method>
  <method name="CancelOperation">
    <arg type="s" direction="in"/><arg type="b" direction="out"/>
  </method>
  <method name="VolumeMount">
    <arg type="s" direction="in"/><arg type="s" direction="in"/>
    <arg type="u" direction="in"/><arg type="s" direction="in"/>
  </method>
</interface>
<interface name="{CONTROL}">
  <method name="Offer"><arg type="a(sss)" direction="in"/></method>
  <method name="Asked"><arg type="as" direction="out"/></method>
  <method name="Mount"><arg type="s" direction="in"/></method>
</interface>
</node>"""


# --- the tests' end ---------------------------------------------------------------------


class Sticks:
    """Sticks in the machine, as far as anything on the session's bus can tell."""

    def __init__(self, names, label):
        # Not under /tmp, where the dropdown takes a mount for housekeeping and hides it.
        self._root = tempfile.mkdtemp(prefix="grustyfm-sticks-", dir="/var/tmp")
        self.label = label
        for name in names:
            os.mkdir(self.folder(name))
            with open(os.path.join(self.folder(name), f"on-{name}.txt"), "w") as fh:
                fh.write(name)
        self._call("Offer", "(a(sss))", [(name, label, self.folder(name)) for name in names])

    def folder(self, name):
        """Where the stick is mounted, once it is; `on-<name>.txt` is what it holds."""
        return os.path.join(self._root, name)

    def asked(self):
        """The sticks anybody has asked to have mounted, in that order."""
        return self._call("Asked")[0]

    def mount(self, name):
        """The one asked for is mounted, and whoever asked has been told when this returns."""
        self._call("Mount", "(s)", name)

    def take_out(self):
        self._call("Offer", "(a(sss))", [])
        shutil.rmtree(self._root, ignore_errors=True)

    @staticmethod
    def _call(method, signature=None, *arguments):
        bus = Gio.bus_get_sync(Gio.BusType.SESSION)
        given = GLib.Variant(signature, arguments) if signature else None
        answer = bus.call_sync(
            NAME, PATH, CONTROL, method, given, None, Gio.DBusCallFlags.NONE, 10_000, None
        )
        return answer.unpack()


@contextlib.contextmanager
def two_sticks():
    """Two sticks with no labels and of one size, `one` and `two`: gvfs names both alike."""
    sticks = Sticks(["one", "two"], label="16 GB Volume")
    try:
        yield sticks
    finally:
        sticks.take_out()


# --- the service ------------------------------------------------------------------------


class Monitor:
    def __init__(self, bus):
        self._bus = bus
        # By id: (name, folder).
        self._volumes = {}
        self._mounted = set()
        self._asked = []
        # The calls to mount a volume that have not been answered yet, by its id.
        self._waiting = {}

    def _volume(self, id):
        name, _ = self._volumes[id]
        icon = "drive-removable-media"
        mount = f"mount-{id}" if id in self._mounted else ""
        uuid = f"uuid-{id}"
        # Can be mounted, and not by itself: the shell of the session mounts what may be.
        return (id, name, icon, icon, uuid, "", True, False, "", mount, {"uuid": uuid}, id, {})

    def _mount(self, id):
        name, folder = self._volumes[id]
        icon = "drive-removable-media"
        root = Gio.File.new_for_path(folder).get_uri()
        return (f"mount-{id}", name, icon, icon, f"uuid-{id}", root, True, id, [], id, {})

    def _say(self, signal, id, signature, what):
        given = GLib.Variant(f"(ss{signature})", (NAME, id, what))
        self._bus.emit_signal(None, PATH, MONITOR, signal, given)

    def on_call(self, _bus, _sender, _path, _interface, method, given, call):
        answer = getattr(self, method)(call, *given.unpack())
        if answer is not None:
            call.return_value(answer)

    # What gvfs asks.

    def IsSupported(self, _call):
        return GLib.Variant("(b)", (True,))

    def List(self, _call):
        volumes = [self._volume(id) for id in self._volumes]
        mounts = [self._mount(id) for id in self._volumes if id in self._mounted]
        return GLib.Variant(f"(a{DRIVE}a{VOLUME}a{MOUNT})", ([], volumes, mounts))

    def CancelOperation(self, _call, _id):
        return GLib.Variant("(b)", (False,))

    def VolumeMount(self, call, id, _cancellation, _flags, _operation):
        self._asked.append(id)
        self._waiting.setdefault(id, []).append(call)

    # What the tests ask.

    def Offer(self, _call, volumes):
        for id in list(self._volumes):
            if id in self._mounted:
                self._say("MountRemoved", f"mount-{id}", MOUNT, self._mount(id))
                self._mounted.remove(id)
            self._say("VolumeRemoved", id, VOLUME, self._volume(id))
            del self._volumes[id]
        self._asked.clear()
        for calls in self._waiting.values():
            for call in calls:
                call.return_dbus_error(f"{CONTROL}.TakenOut", "The stick was taken out")
        self._waiting.clear()
        for id, name, folder in volumes:
            self._volumes[id] = (name, folder)
            self._say("VolumeAdded", id, VOLUME, self._volume(id))
        return GLib.Variant("()", ())

    def Asked(self, _call):
        return GLib.Variant("(as)", (self._asked,))

    def Mount(self, call, id):
        self._mounted.add(id)
        self._say("MountAdded", f"mount-{id}", MOUNT, self._mount(id))
        self._say("VolumeChanged", id, VOLUME, self._volume(id))
        GLib.timeout_add(ANSWER_LATER, self._answer, id, call)

    def _answer(self, id, call):
        for waiting in self._waiting.pop(id, []):
            waiting.return_value(None)
        call.return_value(GLib.Variant("()", ()))
        return GLib.SOURCE_REMOVE


def serve():
    loop = GLib.MainLoop()
    bus = Gio.bus_get_sync(Gio.BusType.SESSION)
    monitor = Monitor(bus)
    for interface in Gio.DBusNodeInfo.new_for_xml(INTERFACES).interfaces:
        bus.register_object(PATH, interface, monitor.on_call, None, None)
    # Lost with the bus, too: the session is over.
    Gio.bus_own_name_on_connection(
        bus, NAME, Gio.BusNameOwnerFlags.DO_NOT_QUEUE, None, lambda *_: loop.quit()
    )
    loop.run()


if __name__ == "__main__":
    serve()
