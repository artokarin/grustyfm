# Archives, servers and the administrator

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

Places reached through gvfs: an archive as a folder, servers and Google Drive, and admin:/// — and checking a real device or online drive with gvfs_probe.

- **An archive is opened as a folder by mounting it with gvfs** ([archive.rs](../../src/archive.rs)).
  Enter on a `.zip` mounts it through the `archive://` backend and the panel walks into
  the FUSE path that comes back. That path is what the panel holds, which is the whole
  reason this was cheap: every operation takes a `PathBuf`, and `gfile` hands the FUSE path
  to `gio::File::for_path`, which turns it back into the `archive://` file — so reading a
  directory, F3, F5 and the MD5 pass work inside an archive with no change at all. A plugin system
  would not have helped; a gvfs backend *is* how GNOME extends a file manager. What it
  gives is **read-only**. Measured, not assumed:
  - **The host is escaped twice.** `archive://` + the archive's `file://` URI escaped, and
    escaped again. Escaped only once it still *mounts*, and the resulting mount is then
    unreachable — every call against it fails with "the specified location is not
    mounted". The FUSE directory carries the host in that same doubled form, so reading it
    back takes two unescapes. Both directions are unit-tested.
  - **The format list is what `gvfsd-archive` actually mounts**: zip, tar, tar.gz, tar.bz2,
    tar.xz, tar.zst, cpio. **7z and rar are refused** — libarchive reads the stream without
    seeking (`Current client reader does not support seeking a device`) — and plain `.gz`
    is not an archive. They fall through to the system application, as before.
  - **The list is of content types, not "is it a zip"**: `.docx`, `.odt`, `.jar`, `.epub`
    and `.apk` are zip containers too, and opening a document as a folder would be a poor
    answer to Enter. Each has its own type, so naming the archive formats excludes them.
  - **Being inside an archive is decided by parsing the mount directory's name**, not by
    `g_file_find_enclosing_mount()`. The tidier API is a synchronous D-Bus round trip, and
    this question is asked on every selection change. The cost is a dependency on how
    gvfsd-fuse names mounts; if that changes, ".." leads to the mount directory and the
    refusals stop firing — a poor message, not a risk to data.
  - **Nothing is unmounted.** Mounts outlive the process, unmounting is asynchronous and
    would have to race the shutdown, and Nautilus leaves them up too. Re-opening the same
    archive is then free, because gvfs answers `AlreadyMounted` — which is treated as
    success. They do not clutter the volumes dropdown either: `is_system_mount`
    ([volumes.rs](../../src/file_panel/volumes.rs)) already drops everything under `/run`.
  - **`..` at the top of an archive is overridden** (`archive::parent_of`, used by
    [directory.rs](../../src/file_panel/directory.rs)): the real parent is the gvfs mount
    directory, which lists every mount in the session and is not where the user came from.
  - **Paths are shown as folders**, through `utils::format_path_for_display` — the gvfs
    mount point is a line of percent escapes that says nothing. In messages too, the
    engine's errors among them: forty of them gave the raw path. The log alone keeps it. Such a
    path goes back in all the same: an edit of it is read against the places on the way (see
    "What is typed into the path entry" in [navigation.md](navigation.md)), and one typed afresh
    mounts the archive it runs through (`archive_on_the_way` in
    [address.rs](../../src/file_panel/address.rs)) — which is how a path copied out of the entry
    leads back.
  - **Writes are refused up front** with a message per case (`archive::WriteBlock`), rather
    than left to fail as "unsupported operation" halfway through. F6 *out of* an archive is
    refused too and names copying instead: the copy would succeed and the removal of the
    source could not.
  - **Nested archives work for free.** `g_file_get_path()`'s inverse gives an `archive://`
    URI for a file already inside a mount, so an archive within an archive mounts as
    `archive://archive%253A%252F%252Ffile%…` with no special handling.
  - **Symbolic links inside an archive are flattened** into ordinary files by the backend
    (it logs `FIXME: follow symlinks`), so `SymlinkMode` does not apply in there.
  - **An archive may list a folder named `..`**, and no listing lets it through. A zip
    holding `../evil.txt` and `dir/../../evil2.txt` is listed by `gio list` with a folder
    `..` in its root and another in `dir` (measured, gvfs 1.60; `./dot.txt` comes out as
    `dot.txt`, and the FUSE path hides both, its own `..` in front). A walk went into
    `dir.join("..")`, which GIO makes the archive's root, and that root's `..` gvfs's folder
    of every mount: F5 on `dir` walked round the session's mounts, its paths longer every
    time, for as long as memory lasted; the properties' count did the same, and with the
    hidden files shown a second ".." row led to gvfs's folder. So every listing through GIO
    goes through `gfile::listing` (or `listing_future`), which passes over any name no file
    can have — empty, `.`, `..`, or with a `/` (`gfile::can_be_a_name`) — logs it, and keeps
    it for whoever has to say so: a copy and a move name it at the end as they name a
    special file, and keep the source; the properties and the search count it with what
    could not be read; the permissions' walk lists it with its failures; the panel and the
    completion only leave it out. **`clippy.toml` refuses `enumerate_children` anywhere
    else**, so a new walk cannot forget. A local folder needs none of it: `read_dir` never
    gives `.` or `..`.
- **A server is reached the same way an archive is** ([remote.rs](../../src/remote.rs)): gvfs
  mounts `sftp://`, `smb://`, `dav://`, `ftp://` and the rest, `gvfsd-fuse` shows the
  result as a POSIX directory, and the panel holds that path. Operations on it do **not**
  go through FUSE: [gfile.rs](../../src/gfile.rs) turns the path back into the backend's own file
  (see "Every file operation goes through GIO" in [file-operations.md](file-operations.md)). Authentication is not ours: `gtk::MountOperation` is GTK's own
  `GMountOperation`, asking for the password, verifying an unknown host key and offering to
  remember the answer, and gvfsd puts what it is told into the keyring. There is no
  password anywhere in this code. Measured, not assumed:
  - **The reverse mapping is free, but only for what is really mounted.**
    `g_file_new_for_path(<FUSE path>).get_uri()` gives `sftp://example-server/mnt/storage` in
    4.4 µs (2000 calls in 8.8 ms), so *display* needs no parsing. It answers `file:///run/…`
    for a path that merely looks like a mount, so **decisions cannot use it**: is this a
    server, what does ".." do, may F8 use the wastebasket — all of those read the mount
    directory's name, the same bet [archive.rs](../../src/archive.rs) already makes, and all of
    them are plain functions with unit tests.
  - **The URI is shown unescaped**, so a folder with a Russian name reads as one, and that
    costs nothing: `g_file_new_for_uri` accepts the unescaped form and resolves it to the
    same path. What is shown can still be typed back in.
  - **The scheme tells a server from everything else.** `mount.root().uri_scheme()` gives
    `file`, `archive`, `sftp`, `dav`, `localtest`, and `is_system_mount`
    ([volumes.rs](../../src/file_panel/volumes.rs)) now decides on that instead of on the path.
    It used to drop everything under `/run` — which is where gvfs mounts — so a share the
    user was **already connected to was invisible to this application**. Archives are still
    dropped, now because they are archives. gvfs reports no pseudo-backends among its mounts
    (no trash, recent, burn or network), checked on a machine where all are installed.
    A **shadowed** mount is dropped too: a GNOME Online Accounts drive is a volume, and once
    mounted the monitor hands it a shadow mount and marks the real one shadowed. Their
    default locations differ (the share's root against "My Drive"), so the dedup on them
    listed the account twice. By `mount-added` for the shadow the real one already reports
    shadowed — measured — so the rebuild that signal triggers is right. Every GOA account
    with Files on becomes such a volume (gvfs `monitor/goa`), so this holds for all three
    providers GOA 3.50 has: Google and Microsoft 365 set a default location of their own
    ("My Drive", "My Files") and were duplicated; Nextcloud's equals its root, so the old
    dedup caught it — measured with a stand-in account, see "Checking a real device" below.
  - **A mount has two interesting places, and they are not the same on a server.** For sftp
    `root` is `sftp://example-server/` and `default_location` is the remote home,
    `/mnt/storage/home/user`; for every other backend here they are one path, which
    is why this keeps catching people out. The rule is which question is being asked:
    - **"Where does this start?"** → `default_location`, but only when the user picked a
      *server* rather than wrote an *address*. `remote::Landing` makes every call site say
      which it is: the volumes dropdown and the network menu hold servers and go where the
      server says to begin (the remote home, as `sftp://host/` does in Nautilus); the path
      entry and the connect dialog take an address and honour it to the letter,
      `sftp://host/` included. Getting this wrong in either direction was reported: first
      the menu and the dropdown landed in two different places, then the rule was applied
      to typed addresses too and the path entry stopped going where it was told.
    - **"Is this path on the mount?"** → `root`. Three places ask it, and all three were
      wrong: the prefix match that names the volume in the dropdown, and — as a real bug —
      both paths that move a panel off a mount that is going away. Asked about the remote
      home, a panel standing at `sftp://host/` or `sftp://host/home` was left sitting on a
      dead mount. `g_file_get_path` on the root still answers after the mount is gone,
      which is what makes the check possible at that moment at all.
  - **`..` at the top of a share leads nowhere**, like the root of the filesystem. The real
    parent is the gvfs directory, which lists every mount in the session under a raw name.
    `remote::parent_of` is the one place the panel asks "what is above this?" and it
    dispatches: an archive to `archive.rs`, a share to `None` at its root, anything else to
    `Path::parent`.
  - **What the backends cannot do, and what follows.** WebDAV answers `chmod`, `symlink`
    and `g_file_trash` with "operation not supported" while creating, writing, `rename`,
    `mkdir`, `unlink` and `statvfs` all work; sftp carries real modes. Two consequences,
    both real bugs before this: applying the source's mode in
    [copy_manager.rs](../../src/copy_manager.rs) was fatal, so **F5 onto WebDAV failed after the
    data was written** — it is a warning now, and locally a `chmod` of a file we have just
    created does not fail anyway. And F8 cannot use the wastebasket, so `delete_ops.rs`
    decides **by location** and says "deleted permanently" in the confirmation *before* the
    user agrees. That deletion is recursive ([deletion.rs](../../src/deletion.rs)), because
    `g_file_delete` refuses a directory that is not empty — the one case a file manager has
    to handle — and an operation in the list, as a copy is.
  - **The menu remembers servers, not devices, and not folders.** A phone (`mtp`,
    `gphoto2`, `afc`) is mounted by gvfs exactly as a share is and stays "remote" for
    everything decided by location — listed through GIO, deleted from without a wastebasket
    — but it is no server: there is no address to type and nothing to reconnect to. It
    belongs in the volumes dropdown, which is also where it is ejected. `server_of` returns
    `None` for one, and `recent_servers` filters them out, which is what clears a phone an
    earlier build remembered. One entry per share, keyed by the mount's
    own URI, written from the single navigation funnel so it fills in whichever way the
    panel got there. Ten are kept, newest first, in the `recent-servers` GSetting, and both
    panels follow the setting's `changed` signal rather than rebuilding when the menu opens
    — otherwise the other panel's menu shows yesterday's list until someone opened it.
    Each row carries a button that forgets that server; nothing else ever prunes the list.
    That button is why a row is a **box of two buttons** rather than one — a button cannot
    hold another — and it is named after the server it would drop, because one unnamed "×"
    per row tells neither a screen reader nor a test which row it belongs to.
  - **On Google Drive a file has three names, and a path's last component is none the user
    knows.** `standard::name` — what paths are made of — is the object's id
    (`1AbC-dEfGhIj…`); `standard::display-name` is the title; `standard::copy-name` is what
    a copy elsewhere should be called (`<title>.<ext>`, or `<title> - <id>.<ext>` where the
    title is not unique — always so under "Shared with me"). Measured on a GOA-mounted
    Drive. The path keeps the id: titles need not be unique in a folder. So:
    - **the panel shows the display name** (`read_remote_entries`), and the icon goes by it
      too — an id has no extension. Dialogs that name a selected file (F2, F5, F8) take the
      name from the row, `FilePanel::get_selected_entries`: there is no reading it back
      without a round trip on the main thread. F2 in particular: offered the id, the user
      would write it into the title;
    - **a copy is named by `copy_plan::arrival_name`** — the copy name where the backend
      gives one; else the display name, but only for a name that is valid UTF-8 (Drive's
      two top folders have no copy name; a non-UTF-8 name's display name is
      "bad\u{FFFD}.txt (invalid encoding)"); else the name. No branch on the backend:
      locally GIO's copy name is the name itself. The conflict check uses the same
      function, or it would look for the conflict under another name;
    - **a native move keeps the id** (`transfer_look::arrival_name`): gvfs sees the source's own
      id as the destination's last component and leaves the title alone — measured by
      `gvfs_probe`, which moves by the listed name and then looks the title up in the
      target. Anything that goes through the engine — a copy within Drive included — is
      named by the copy name, because gvfs makes the last component of a new file's path
      its title;
    - **a path with a title in it is a "volatile" symbolic link.** A write builds
      `<folder>/<name>`, so every path the engine writes to is one, and gvfs describes it
      as a link to the id path with `standard::is-volatile` set. GIO says to treat the
      target as the real location, and `gfile::query` follows such a link whatever it was
      asked. Before that, `delete_tree` deleted a folder without emptying it ("directory
      not empty"), `is_dir` denied a folder that was there, and "Replace" on a folder
      merged — the app escaped most of it only because the panel's own paths are all ids;
    - **a Google document is left out of a copy** ("Docs", "Sheets" and the rest are
      `G_FILE_TYPE_SHORTCUT` to docs.google.com with no size; reading one fails with "not a
      regular file"). `CopyPlan::skipped` holds everything of `Kind::Other` — a FIFO, which
      used to hang the copy on `open`, included — by title, and F5 ends with a toast naming
      it. A move that skipped anything keeps its source: removing it would delete the
      document, which exists nowhere else;
    - **the path entry shows titles** (`remote::learn_titles`): every listing records the
      entries whose title differs from their name, which on sftp is none, and a jump
      straight into a Drive folder asks for the missing ancestors on the worker thread
      (`complete_titles`). The text is refreshed when the read finishes, unless the user
      has typed into the entry since. Drive itself does not always take it back — it
      resolves a title in a path under "My Drive" but not under "Shared with me" — so the
      panel does it: the text is read against the places on the way, whose real paths it
      knows (`location::Context::known`). Bookmarks without a name of their own ask for the
      title asynchronously;
    - **Drive lists only eventually.** gvfs caches a folder, and when that expires (about a
      minute) it fetches it again from Google, which can leave out what was created seconds
      before: in `gvfs_probe` the replaced folder was missing from one listing and back in
      the next, contents intact. A panel refresh at that moment shows the same gap. The
      probe polls (`eventually`) rather than trusting one listing.
  - **Nothing is unmounted**, as with archives. Disconnecting is the volume dropdown's
    existing eject button, which a share reaches for free (`can_unmount` is true, there is
    no volume, and the icon is already `folder-remote-symbolic`); only the wording changes.
  - **A share is listed through gvfs, not through the FUSE mount** (`read_remote_entries`
    in [directory.rs](../../src/file_panel/directory.rs)), and this is the one place where
    "a mount is just a path" is the wrong answer. `readdir` over FUSE returns names and no
    types, so `std::fs` `lstat`s every entry in turn and each of those is a round trip;
    asking gvfs enumerates the directory in one exchange, because SFTP's own readdir
    already carries the attributes. Measured on the three directories this was reported
    for — 2060 entries: **7.4 s → 0.12 s**; 1153: **3.8 s → 0.08 s**; 2359:
    **10.8 s → 0.71 s**. End to end in the panel, `/bin` went from seven seconds to 0.35.
    Two things make it safe: **following symlinks costs nothing** (81 ms either way on a
    directory of 1150 links — the server resolves them in the same batch), so a link to a
    folder is still a folder as the FUSE path showed it; and a link that does *not* resolve
    still comes back typed `SYMBOLIC_LINK`, which is what marks it broken. That is read off
    the type and not off `standard::is-symlink`, because the sftp backend leaves that flag
    unset when it follows. Local directories keep using `std::fs` — there are no round
    trips there, and that path is the one the broken-link tests cover.
- **A panel can stand in `admin:///`, as Nautilus can** ([admin.rs](../../src/admin.rs)), and the
  mount has no path: the backend calls `g_vfs_backend_set_user_visible (backend, FALSE)`,
  and gvfsd gives a FUSE mount point to visible mounts only (gvfs 1.54.4,
  `daemon/mount.c`) — so `admin:///` used to mount and then fail for want of a FUSE path.
  Everything here holds a path, so an administrator's place is a path that stands in for
  one: `$XDG_RUNTIME_DIR/gvfs/admin:` and the local path after it (`admin::path_of`,
  `local_of`), named as gvfs names a mount directory so that `remote::scheme_under` reads
  it as the `admin` backend's. `gfile::file` turns it into the `admin://` file — every
  `gio::File::for_path` that a panel's path can reach goes through `gfile::file` for
  that — and what is built from it stays the administrator's untold: a copy's
  destinations, the journal, a search's rows. Nothing is there on disk; gvfsd-fuse
  answers a name it has no mount for with ENOENT and mounts nothing
  (`file_from_full_path`), so a `std::fs` call that slips through finds no file rather
  than acting on one as the user. That is also why a panel's paths are not `stat`ed with
  `Path::is_dir` and the like any more: F3, F4 and their buttons ask the row, F2's and
  F8's wording, the replace dialog and the into-itself check ask `gfile`. **A file GIO
  hands back is named with `gfile::path_of`, never `path()`**, which an `admin://` file
  does not have. Asked for it, every rename there reported a failure after it had
  happened — "Replace" on a folder then left the folder hidden under its aside name, and
  F2 journalled nowhere to undo from — and a completion row with no path was taken for a
  server's address, its name for the address.
  - **It is an address, not a mode**: a plain path, `~`, a bookmark or a volume leads out;
    a relative path, `..` (which stops at `admin:///`) and the history stay. Typed,
    `admin:///…` goes through `remote::open`, as every address does, which mounts and
    hands back the place. The entry shows the address, the breadcrumbs start at the
    unlocked lock (`changes-allow-symbolic`, GTK's lock button's), and both are tinted red
    (`show_whose_place`, the `admin` class on the stack), as Ptyxis tints a terminal
    under sudo. A server's place is tinted blue (`server`), as Ptyxis tints one under ssh:
    whatever gvfs mounts from a server — sftp, smb, nfs, WebDAV, an online account's drive
    (`remote::is_server`, which `server_of` asks too) — but not a phone, an archive, or a
    mount of the kernel's or of another FUSE tool. Adwaita's blue, `#3584e4`, not the
    accent, which the user may have made any colour.
  - **The password is asked twice**: pkexec for the daemon, then the backend's polkit
    check at the first operation, for this process. polkit keeps an `auth_admin_keep`
    answer for the process it was given to and for five minutes from then, use or not
    (polkit 124, `temporary_authorization_store_has_authorization`), so the next call
    after that asks again. Another application handed an `admin://` file has none of
    this: the backend is `AutoMount=false`, so F4's editor, which mounts it itself, asks
    for the password itself, while Sushi mounts nothing, gets "not mounted" and never
    shows its window (in the user journal, `Failed to query default handler for
    admin:///…`) — F3 there takes the built-in viewer, which reads through ours. So
    `admin::open` mounts *and* asks the backend something, asynchronously, wherever a
    place is entered (`remote::open`, a typed or picked path in `settle`, undoing an
    operation of the administrator's): the question then waits on the main loop rather
    than on a thread of the pool. The checks before F2, F5 and F6 were synchronous on the
    main thread and waited there when the answer had run out; they are looked at on a thread
    of their own now (see "What the questions go by" in
    [file-operations.md](file-operations.md)).
  - **What differs there**: it is `is_remote`, so listed through GIO, never watched,
    without a wastebasket (the backend has no `trash`; F8 says "for good" first) and with
    the direct-write switch greyed; it is no server (`server_of`), so the network menu
    does not keep it. A move between it and the user's places is a copy
    (`same_filesystem` says no before asking: the backend hands on the local
    `id::filesystem`), so what lands in the user's folder is the user's, and what lands in
    the administrator's is root's. The permissions editor is root there (`Me::at`). F9's
    terminal is the user's, in the folder the place stands for. An archive is not opened
    as a folder — gvfsd-archive would mount `admin:///` in a process of its own — but in
    its application. Dropped `admin://` files and `admin:` bookmarks become places
    (`gfile::path_of`), the bookmark opening through its address so that nothing is
    walked into unmounted.
  - **The ways there** ([file_panel/administrator.rs](../../src/file_panel/administrator.rs),
    [app/administrator.rs](../../src/app/administrator.rs)). Each panel has a lock button among
    its tools, GTK's lock button's icons: locked, the user's; unlocked and pressed, the
    administrator's. It holds no state of its own — `sync_admin_button` sets it from the
    path on every step, and a click asks for the other place: the same folder through
    its `admin:` address (`open_as_admin`, so through `remote::open`), or back to the
    user's own, or the nearest folder above it they may enter (`access`), the cursor on
    the way down. Hidden without the backend, greyed on a server or in an archive. The
    main menu's check item is the active panel's lock; its state is set when the menu
    opens (the window's `menu_button`), since it changes with every step and every
    switch of panel. The context menu offers one folder "Open as the administrator" and
    one file "Edit as the administrator" (F4's editor with the `admin://` address), only
    on this computer and not where it is so already. A folder that would not open for
    want of permission says so with a button that opens it so: the listing carries
    `denied` back, the panel's `report_denied` reaches the window, and the toast's
    button is `win.open-as-admin-at` with the side and the path's bytes. No GUI test
    presses any of these — pkexec would ask the developer's own desktop — so they check
    only what shows (`NEEDS_ADMIN`, `App.admin_buttons`). The entry's lock is shown and
    hidden rather than cleared: GTK keeps an icon's image once made, and an empty one
    still takes its width.

## Checking a real device

**A real device is checked with `gvfs_probe`**, an `#[ignore]`d test in
[copy_manager.rs](../../src/copy_manager.rs) that runs the engine — plan, copy, replace, rename,
move, recursive delete — against a folder on whatever is mounted, with timings. Nothing in
CI can do this, and a phone behaves like no local filesystem:

```bash
GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/mtp:host=…/Internal shared storage/Download" \
  cargo test gvfs_probe -- --ignored --nocapture
```

It writes a `grustyfm-probe` folder there and removes it at the end. It also copies a folder
tree there and back, replaces that folder, and addresses what it finds by the name the
listing gives — on Google Drive the id, as the panel does. Run against Drive with
`GRUSTYFM_GVFS_DIR="/run/user/1000/gvfs/google-drive:host=gmail.com,user=…/<My Drive's id>"`;
it takes about a minute there, every call being a round trip to Google. Note that gvfs mounts
a phone in PTP mode as `mtp:` anyway; to reach the gphoto2 backend, unmount that first and
mount `gphoto2://[usb:<bus>,<device>]/` in the same breath — the phone drops back to
charging mode if left alone in between. `listing_probe`, in
[gfile.rs](../../src/gfile.rs), is run the same way on a folder that holds something, and only
reads: whether a listing there says of each entry what a question about it does.

**A GNOME Online Accounts drive can be checked without the account** — for Nextcloud, at
least. Put an `owncloud` account in a throwaway `accounts.conf`, serve a folder with
`rclone serve webdav <dir> --addr 127.0.0.1:18081 --baseurl /remote.php/webdav`, and mount
the `dav://…/remote.php/webdav` URI GOA reports: the GOA volume then gets its shadow mount
exactly as a real one does, and `gvfs_probe` runs against it. `HOME`, the `XDG_*` dirs and
`XDG_RUNTIME_DIR` have to be set **before** `dbus-run-session` — goa-daemon is D-Bus
activated and takes the bus daemon's environment, so set inside the session it reads the
real accounts — and `GSETTINGS_BACKEND=memory`. In that session the daemons' stderr is the
terminal: the `GFileInfo created without standard::size` CRITICALs seen there come from
`gvfsd-dav` itself, not from us. Google and Microsoft 365 need a real account.
