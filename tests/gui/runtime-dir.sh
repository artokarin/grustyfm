# SPDX-License-Identifier: GPL-3.0-or-later
# shellcheck shell=bash
# Sourced by the session wrappers, wayland-session.sh and x11-session.sh: the removal of
# the runtime directory a run of the GUI tests was given. The wrapper hands it to the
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
