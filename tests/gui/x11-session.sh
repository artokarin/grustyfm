#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# Runs a command — the GUI tests — on an X server of its own: Xvfb with openbox, on a bus
# of its own. The legacy run, kept to check the application still works where there is X;
# wayland-session.sh is what a GNOME 50 desktop is.
#   tests/gui/x11-session.sh pytest tests/gui/ -v
# Every part was measured (CLAUDE.md, "Why the X11 invocation is that baroque"):
# - XDG_RUNTIME_DIR is a directory of its own, set before dbus-run-session: gvfsd —
#   started by D-Bus activation with the bus daemon's environment — mounts there, which is
#   what the archive tests need (see driver.py). It is removed afterwards, once nothing is
#   mounted in it (runtime-dir.sh). On Ubuntu 24.04 it costs the previewer test, which
#   needs the real one; CLAUDE.md has the command for that test alone.
# - WAYLAND_DISPLAY unset, and GDK_BACKEND=x11, which the driver sets: with the variable
#   merely unset GTK still finds wayland-0 and goes to the real compositor.
# - dbus-run-session: the AT-SPI registry injects keys through XTEST on its own display.
# - openbox: without a window manager GTK never takes its window for active, and no
#   widget holds the keyboard.

set -u

. "$(dirname "$0")/runtime-dir.sh"

runtime=$(mktemp -d /tmp/grustyfm-x11-runtime-XXXXXX)
trap 'status=$?; remove_runtime_dir "$runtime"; exit $status' EXIT
# A signal that stops the run becomes an ordinary exit, and the trap above runs as on any
# exit: a shell that dies of the signal runs it from the signal's handler, where a `wait`
# spins for ever — the session's own shell, below, did so (bash 5.3).
trap 'exit 143' TERM
trap 'exit 130' INT
trap 'exit 129' HUP

export GRUSTYFM_GUI_KEYBOARD=1
unset WAYLAND_DISPLAY
# The X authority file in the runtime directory too: of its own, xvfb-run makes a folder
# for it in /tmp, which it removes on its way out — but not when a signal stops it.
touch "$runtime/Xauthority"
# A data folder of the run's own, for the bus and so for gvfsd-trash, which D-Bus starts
# with the bus's environment and which shows the wastebasket (trash:///) from the home trash
# in it: the developer's otherwise. The driver gives the application the same one
# (GRUSTYFM_TEST_DATA_HOME), emptied before each test. The trash's folders are there from
# the start: gvfsd-trash, started before the first test, never noticed them made later.
mkdir -p "$runtime/data/Trash/files" "$runtime/data/Trash/info"
disks_of_our_own "$runtime"
home_of_our_own "$runtime"
# The runtime directory for the session alone, which is how its processes are told apart
# when they are waited for (runtime-dir.sh).
XDG_RUNTIME_DIR=$runtime XDG_DATA_HOME=$runtime/data GRUSTYFM_TEST_DATA_HOME=$runtime/data \
    "${session_env[@]}" xvfb-run -a -f "$runtime/Xauthority" \
    dbus-run-session -- bash -c 'openbox --sm-disable & sleep 2; HOME=$DEVELOPERS_HOME "$@"' \
    bash "$@"
