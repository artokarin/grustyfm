#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-or-later
"""Another program to drag files out of: a window that is all one drag source.

It keeps to the contract of `GtkDragSource`: told as the drag ends that the files were moved
(`delete_data`), it deletes them, for whoever took them has them now. What it hears goes to the
file named first, a line each: "here" as the pointer comes over it, and as a drag ends "moved" or
"kept".
"""

import os
import sys

import gi

gi.require_version("Gdk", "4.0")
gi.require_version("Gtk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

TITLE = "Another program"


def main(told, *paths):
    Gtk.init()
    loop = GLib.MainLoop()
    window = Gtk.Window(title=TITLE, default_width=260, default_height=160)
    window.set_child(Gtk.Label(label="Drag from here"))
    source = Gtk.DragSource(actions=Gdk.DragAction.COPY | Gdk.DragAction.MOVE)
    files = Gdk.FileList.new_from_list([Gio.File.new_for_path(path) for path in paths])
    source.connect("prepare", lambda *_: Gdk.ContentProvider.new_for_value(files))

    def say(what):
        with open(told, "a") as handle:
            handle.write(f"{what}\n")

    def ended(_source, _drag, delete_data):
        if delete_data:
            for path in paths:
                os.unlink(path)
        say("moved" if delete_data else "kept")

    source.connect("drag-end", ended)
    window.add_controller(source)
    pointer = Gtk.EventControllerMotion()
    pointer.connect("enter", lambda *_: say("here"))
    window.add_controller(pointer)
    window.connect("close-request", lambda *_: loop.quit())
    window.present()
    loop.run()


if __name__ == "__main__":
    main(*sys.argv[1:])
