# SPDX-License-Identifier: GPL-3.0-or-later
# shellcheck shell=bash
# Sourced by the session wrappers, wayland-session.sh and x11-session.sh: what goes into the
# runtime directory a run of the GUI tests was given (disks_of_our_own, home_of_our_own), and
# the removal of that directory (remove_runtime_dir). The wrapper hands it to the
# session's command alone, not to itself, so that what carries it is the session.
#
# Nothing in it is wanted after the run, but it goes only once the session has ended and
# nothing is mounted in it:
# - A run that is stopped stops dbus-run-session and xvfb-run at once, while pytest still
#   closes its application and the shell and the portals are on their way out; deleted
#   then, the directory and the shell's logs came back half-written. So the processes
#   that carry the directory — D-Bus starts its services with it too — are waited for, and
#   those still there after twenty seconds are stopped.
# - gvfsd-fuse mounts there and so does the document portal, and the network tests mount
#   localtest://, whose share is /tmp — the folder this directory is in: a recursive
#   delete through that mount would delete whatever it serves. A mount still there once
#   the session has ended is unmounted; one that will not go keeps the directory, which
#   is said.

# Has the bus of the session in $1 start disks.py, beside this file, where gvfs asks which
# disks there are. The real service asks the system's bus and the kernel, so the developer's own
# disks were in the volumes dropdown of the application under test, to be mounted by a key.
# The bus looks in this folder before all others, and only as it starts; it takes the folder
# only when nobody else can write there, and the file only under the service's own name.
disks_of_our_own() {
    local here
    here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
    mkdir -m 700 "$1/dbus-1" "$1/dbus-1/services"
    printf '[D-BUS Service]\nName=%s\nExec="%s" -B "%s"\n' \
        org.gtk.vfs.UDisks2VolumeMonitor "$(command -v python3)" "$here/disks.py" \
        > "$1/dbus-1/services/org.gtk.vfs.UDisks2VolumeMonitor.service"
}

# Makes a home folder in $1 and has `session_env` hold what the session's bus is started with:
# whatever D-Bus starts on demand gets the bus's environment, not the application's nor the
# shell's. With the developer's HOME a second copy of the desktop's own services worked in the
# developer's folders beside the first: the shell asks for the calendar, and evolution's
# source registry moved the calendars' caches in ~/.cache/evolution out of the way as nobody's,
# while goa-daemon took up the online accounts. The command itself, which may need what is
# installed in the developer's home (pytest, say), is given that one back: DEVELOPERS_HOME.
home_of_our_own() {
    mkdir -m 700 "$1/home"
    # shellcheck disable=SC2034 # the wrappers use it
    session_env=(env -u XDG_CONFIG_HOME -u XDG_CACHE_HOME -u XDG_STATE_HOME
                 HOME="$1/home" DEVELOPERS_HOME="$HOME")
}

# The processes of the session: whatever was started with $1 for its runtime directory.
session_processes() {
    grep -lzxF "XDG_RUNTIME_DIR=$1" /proc/[0-9]*/environ 2>/dev/null | cut -d/ -f3
}

# The mount points at or under $1, deepest first.
mounts_under() {
    awk -v dir="$1/" 'index($5 "/", dir) == 1 { print $5 }' /proc/self/mountinfo | sort -r
}

remove_runtime_dir() {
    local dir=$1 point
    for _ in $(seq 1 80); do
        [ -z "$(session_processes "$dir")" ] && break
        sleep 0.25
    done
    if [ -n "$(session_processes "$dir")" ]; then
        # shellcheck disable=SC2046 # one process id a word
        kill $(session_processes "$dir") 2>/dev/null
        sleep 2
        # shellcheck disable=SC2046
        kill -KILL $(session_processes "$dir") 2>/dev/null
        sleep 0.5
    fi
    mounts_under "$dir" | while read -r point; do
        fusermount3 -u -z "$point" 2>/dev/null || fusermount -u -z "$point" 2>/dev/null
    done
    if [ -n "$(mounts_under "$dir")" ]; then
        echo "the runtime directory stays, something is still mounted in it: $dir" >&2
        return
    fi
    # One filesystem only, should something be mounted between the look and the delete.
    rm -rf --one-file-system "$dir"
}
