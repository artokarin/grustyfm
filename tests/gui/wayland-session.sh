#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Runs a command — the GUI tests — inside a Wayland session of its own: a headless GNOME
# Shell on a bus of its own, as on a GNOME 50 desktop, with nothing of the developer's
# own session reachable from it.
#
#   tests/gui/wayland-session.sh pytest tests/gui/ -v
#
# Every part was measured:
#
# - XDG_RUNTIME_DIR is a directory of its own, set before dbus-run-session: the shell puts
#   its socket there, and gvfsd — started by D-Bus activation with the bus daemon's
#   environment — mounts there, which is what the archive tests need (see driver.py).
#   It is removed afterwards, once nothing is mounted in it (runtime-dir.sh).
# - The socket is named wayland-0, the name GTK looks for when WAYLAND_DISPLAY is unset:
#   whatever D-Bus starts on demand — Sushi for F3 — has no WAYLAND_DISPLAY, the bus
#   daemon having been started before the shell, and finds this shell by that name.
# - PipeWire and WirePlumber: absolute pointer positions are given relative to a screen
#   cast, and Mutter starts none without PipeWire. No frame of it is read. WirePlumber runs
#   with its "policy" profile, which touches no hardware, and both with the shell's HOME:
#   with the usual one every run opened the machine's own sound card and signed up with its
#   bluetoothd, and three runs at once brought the kernel down — a NULL pointer in the
#   sound driver, `sof_ipc4_widget_setup`, under this very wireplumber (7.0.0-48).
# - The shell gets a HOME of its own, with settings in a keyfile there: an extension that
#   turns unsafe mode on (Eval, which the driver asks where a window is and closes it
#   with, answers nothing without it), no welcome dialog, no hot corner, no banners over
#   the windows, no screen lock, and Alt+F7 left to the application. The bus has one too
#   (home_of_our_own in runtime-dir.sh), for what it starts. The tests themselves run with
#   the real HOME, as on X11; the application gets a temporary one from the driver.
# - The command starts only once unsafe mode is on, about a second after the shell.

set -u

. "$(dirname "$0")/runtime-dir.sh"

runtime=$(mktemp -d /tmp/grustyfm-wayland-runtime-XXXXXX)
work=$(mktemp -d /tmp/grustyfm-wayland-XXXXXX)
chmod 700 "$runtime"
# The logs of the shell, PipeWire and WirePlumber are kept when the command fails — not
# when the run was stopped.
stopped=
trap 'status=$?; remove_runtime_dir "$runtime"
      if [ $status -eq 0 ] || [ -n "$stopped" ]; then rm -rf "$work"
      else echo "the session'"'"'s logs: $work" >&2; fi
      exit $status' EXIT
# A signal that stops the run becomes an ordinary exit, and the trap above runs as on any
# exit: a shell that dies of the signal runs it from the signal's handler, where a `wait`
# spins for ever — the session's own shell, below, did so (bash 5.3).
trap 'stopped=1; exit 143' TERM
trap 'stopped=1; exit 130' INT
trap 'stopped=1; exit 129' HUP

shell_home=$work/home
extension=$shell_home/.local/share/gnome-shell/extensions/grustyfm-tests@grustyfm
mkdir -p "$extension"
cat > "$extension/metadata.json" <<'EOF'
{
  "uuid": "grustyfm-tests@grustyfm",
  "name": "grustyfm tests",
  "description": "Unsafe mode, for grustyfm's GUI tests",
  "shell-version": ["50"]
}
EOF
# Unsafe mode is put back whenever something takes it away: once, a full run found it off
# from its eighth test on, every Eval answered nothing and most tests failed, while another
# run kept it throughout. The shell offers to take it away itself — its notification of
# unsafe mode has an "Undo" — and it disables extensions when it locks. Neither is wanted
# in a shell that exists for the tests, so disabling leaves it on too.
# And the overview is closed once the shell has started: GNOME Shell starts in it, and while
# it is up it has the keyboard — on a CI machine, where nothing else ever closed it, no
# window got the keyboard at all (`Main.overview.visible`, `Main.modalCount` 1).
cat > "$extension/extension.js" <<'EOF'
import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';

export default class GrustyfmTests extends Extension {
    enable() {
        global.context.unsafe_mode = true;
        this._keeping = global.context.connect('notify::unsafe-mode', () => {
            if (!global.context.unsafe_mode)
                global.context.unsafe_mode = true;
        });
        if (Main.layoutManager._startingUp) {
            this._started = Main.layoutManager.connect('startup-complete', () => {
                Main.overview.hide();
            });
        } else {
            Main.overview.hide();
        }
    }

    disable() {
        global.context.disconnect(this._keeping);
        if (this._started)
            Main.layoutManager.disconnect(this._started);
    }
}
EOF

shell_env=(env HOME="$shell_home" XDG_CONFIG_HOME="$shell_home/.config"
           XDG_DATA_HOME="$shell_home/.local/share" GSETTINGS_BACKEND=keyfile)
seed() { "${shell_env[@]}" gsettings set "$@"; }
seed org.gnome.shell enabled-extensions "['grustyfm-tests@grustyfm']"
seed org.gnome.shell disable-user-extensions false
seed org.gnome.shell welcome-dialog-last-shown-version "'999'"
seed org.gnome.desktop.interface enable-hot-corners false
seed org.gnome.desktop.notifications show-banners false
# Alt+F7 is the shell's, to move a window from the keyboard: it never reached the
# application, and the move it started took the keys after it too.
seed org.gnome.desktop.wm.keybindings begin-move "[]"
# The shell never locks. It takes the logind session of whoever started it — the
# developer's own desktop session — and locks on that session's Lock signal and on the
# system going to sleep: a press of the power key on the desktop locked this shell too
# (50 ms after logind saw the key), no window got the keyboard until the desktop was
# unlocked, and 47 tests of one full run failed in those five minutes. Locked, it also
# sets LockedHint on that session, and one that quits locked leaves the desktop marked
# as locked while it is not.
seed org.gnome.desktop.lockdown disable-lock-screen true

export WORK=$work
export SHELL_ENV="${shell_env[*]}"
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
    "${session_env[@]}" dbus-run-session -- bash -c '
    $SHELL_ENV pipewire > "$WORK/pipewire.log" 2>&1 &
    pipewire=$!
    $SHELL_ENV wireplumber --profile=policy > "$WORK/wireplumber.log" 2>&1 &
    wireplumber=$!
    $SHELL_ENV gnome-shell --headless --wayland --no-x11 --virtual-monitor 1920x1080 \
        --wayland-display wayland-0 > "$WORK/shell.log" 2>&1 &
    shell=$!
    trap "kill \$shell \$wireplumber \$pipewire 2>/dev/null; wait" EXIT
    # Exits, not deaths by the signal: see the traps at the top.
    trap "exit 143" TERM
    trap "exit 130" INT
    trap "exit 129" HUP

    ready=
    for _ in $(seq 1 120); do
        if gdbus call --session --dest org.gnome.Shell --object-path /org/gnome/Shell \
               --method org.gnome.Shell.Eval "global.context.unsafe_mode" 2>/dev/null \
               | grep -q true; then
            ready=1
            break
        fi
        sleep 0.25
    done
    if [ -z "$ready" ]; then
        echo "the headless shell never came up; its log:" >&2
        tail -n 30 "$WORK/shell.log" >&2
        exit 1
    fi

    export WAYLAND_DISPLAY=wayland-0 GRUSTYFM_GUI_DISPLAY=wayland GRUSTYFM_GUI_KEYBOARD=1
    HOME=$DEVELOPERS_HOME "$@"
' bash "$@"
