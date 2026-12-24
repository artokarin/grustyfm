# The desktop around it

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

What goes to and comes from the rest of the desktop: the previewer, the terminal, activation tokens, being the file manager, the properties and permissions windows.

- **F3's external previewer is GNOME Sushi, over D-Bus**
  ([previewer.rs](../../src/previewer.rs)), behind the `use-external-previewer` setting, which
  defaults to on. A plugin system was considered for this and is the wrong shape: Sushi
  is a D-Bus service, which is how GNOME extends a file manager, so the integration is
  one module with no state of its own. Five things it depends on:
  - **The interface is `org.gnome.NautilusPreviewer2`**, not the one the shipped `sushi`
    command-line tool calls. Sushi 46 exports both on `/org/gnome/NautilusPreviewer` and
    its README says applications are to use the second. The first takes an X11 window id
    as an `i` and formats `"x11:%d"` from it internally — meaningless under Wayland.
    Sushi 50 exports only the second.
  - **`ShowFile` is `(ssbs)` from Sushi 50 on, `(ssb)` before**, and GDBus refuses the
    other form with `InvalidArgs` — after the upgrade to Ubuntu 26.04 every F3 fell back
    to the built-in viewer that way. The call goes in the new form and, on that error
    alone, again in the old one. The fourth argument is an activation token, which Sushi
    puts on its window (`set_startup_id`) so that Wayland lets it come up in front; it is
    asked for as Nautilus 50 does, `startup_notify_id` of the display's launch context
    with no application and no files. Under X11 GTK gives none, and an empty string is
    what Sushi takes for "no token".
  - **Nothing is filtered by type on the way out.** Working out what it can render is
    Sushi's job; the built-in viewer's test of the bytes is the built-in path's only.
  - **The window handle is empty.** Sushi wants `"x11:<xid>"` or `"wayland:<token>"`, and
    GTK4 hands out neither from safe Rust — the first needs `gdk4-x11`, the second an
    asynchronous handle export. Sushi logs `Unhandled parent window type` and shows an
    unparented window. Its own launcher passes a window id of 0, i.e. the same nonsense.
  - **Availability is `ListActivatableNames`, not `ListNames`.** Sushi is started on
    demand and is normally not running; asking for activatable names sees the installed
    service (the Flatpak build included) without starting it, which matters because the
    preferences dialog asks on every opening. Failure at F3 time is different and needs
    no pre-check: the call is simply tried, and its error callback raises a toast and
    falls back to the built-in viewer.

  The built-in viewer ([file_view_edit.rs](../../src/app/file_view_edit.rs)) reads a megabyte
  at most (`read_beginning`), off the main thread: its window comes up at once saying it is
  reading, and closing it cancels the read — on a server the window used to stand still
  until the last block. **A larger file shows its beginning**, in whole lines, under a
  banner that says how much of how much; it used to be refused. What the bytes are is
  [decoding.rs](../../src/decoding.rs), pure but for iconv: the first 64 KB are read first, and
  a NUL in the first 8 KB (but for UTF-16 with its byte order mark) or control characters
  in more than one byte in a hundred make it **no text** — named with GIO's description of
  its type, and nothing more read, so a video of gigabytes costs 64 KB. The list of
  extensions it used to go by is gone: a PDF named otherwise was shown as text. **Text is
  UTF-8 if it is**, a character cut by the end of the reading aside, UTF-16 by its mark, and
  otherwise in the encoding this language's old files were written in by Windows
  (`legacy_encoding`: Windows-1251 for Russian, 1252 by default), said under the title.
  **UTF-8 with a stray byte is UTF-8** while its characters of more than one byte outnumber
  the sequences that are none (`Utf8Read`): each such sequence is "�", and the line under
  the title says the bytes were replaced. One byte of Windows-1251 — a "©" in a header —
  read a Russian text in UTF-8 whole as Windows-1251; a text in a legacy encoding makes a
  valid sequence of UTF-8 by chance alone, and ASCII with one byte of Windows has none, so
  the byte is its character. No detector, a dependency of its own: KOI8-R and CP866 come
  out wrong.
- **A terminal is handed the folder as its working directory, and nothing else**
  ([terminal.rs](../../src/terminal.rs)). Every terminal starts its shell where it was started,
  while each spells "start in this folder" its own way (`--working-directory`, `--workdir`,
  `-d`, `start --cwd`) — and a launcher may pass no arguments on at all: Debian's
  `x-terminal-emulator` can be a wrapper script, and on the machine this was written on it
  runs a Flatpak with a fixed command line. So the `terminal` setting is a command line run
  as it is, in the folder (`glib::shell_parse_argv`, then `GSubprocessLauncher::set_cwd`),
  and an empty one means the first found of `xdg-terminal-exec` (the freedesktop proposal),
  `x-terminal-emulator` (Debian's alternative — a choice someone made) and the terminals
  themselves, GNOME's first; the preferences say which. A folder on a server opens through
  its gvfs mount, the path the panel holds: a shell on this machine, not an ssh session.
  F9 is the folder the panel stands in; a folder's menu has its own item for that folder.
  **A folder that is far away is asked after first**, off the main thread, with a toast and a
  "Cancel" (`open_terminal_in`): `set_cwd` is a `chdir` in the child, and the parent waits in
  `spawn` until it is done — with a server that had stopped answering, for good.
- **What other programs hand over goes to the panels there are**
  ([opening.rs](../../src/app/opening.rs)): `grustyfm <path>` — which is what "Open with" on a
  folder and the default application for folders run, `%U` in the desktop file, which
  declares `inode/directory` — reaches the running application (`HANDLES_OPEN`: a second
  process hands its files to the first over D-Bus and exits), and the main window used last
  takes them; with none, a new one. The first place goes to the active panel, a second to
  the other, the rest nowhere: a two-panel file manager is one window whose panels are
  pointed where the work is, not a window a folder. Each goes as a path typed into the
  entry goes (`FilePanel::open_handed_over`, `go_to`): a folder walked into, a file shown in
  its folder with the cursor on it, an address not mounted yet mounted. **The second keeps
  the keyboard where it is** (`keyboard_stays`, `pending_keyboard_stays`): an arrival takes
  it, and so does the cursor put on a file once its listing lands — the second panel's
  arrived last and took the keyboard from the first, as the test of two caught.
- **It is the desktop's file manager when the user makes it so**
  ([file_manager.rs](../../src/file_manager.rs)): a switch on the preferences' first page, which is
  no setting of ours — it reads the default application for folders (`mimeapps.list`), and
  every start brings the rest in step with that, whoever changed it since. On, it is three
  things: the default for `inode/directory` (`set_as_default_for_type`); the name
  `org.freedesktop.FileManager1` held while it runs, asked for with `RequestName` (allow
  replacement, replace) — what a browser's "Show in folder" calls (`ShowItems`: the folder in
  the active panel, the cursor on the first, the others there marked through
  `pending_marks`; `ShowFolders` as `grustyfm <path>`; `ShowItemProperties` the properties
  window); and a service file in the user's `$XDG_DATA_HOME/dbus-1/services`, so that the bus
  starts it, `--gapplication-service`, when it does not run — the bus looks there before the
  system's directories, where Nautilus's file for the same name is (measured on a bus of its
  own, as was the whole start: the activated process waits ten seconds for the call, holding
  no window). The file names the binary running, rewritten at every start, and carries a
  first line that marks it ours: off, the default goes back to the system's choice
  (`reset_type_associations`, which drops every choice made for folders), our file is
  removed and the name released. **One there without that line is the user's own or another
  program's, and stays**: the switch says so, and what a "Show in folder" starts is then up to
  that file. The switch is greyed where the desktop file is not
  installed — nothing can be anybody's default without one. **The name is asked of the bus
  directly**, not through `g_bus_own_name`: gio-rs's handler for a name lost takes the
  connection as never missing, GLib hands it over missing as the bus goes away, and the
  application aborted at the end of every session. The tests run it in the temporary home
  (`App(file_manager="installed" | "default")`), whose service file the tests' bus never
  reads; the start by the bus is checked by hand, on a bus of its own under Xvfb.
- **What is started from here is handed an activation token**, or on Wayland its window may
  open behind ours: Enter, F4, "Open with", F9 — every launch goes with the display's
  launch context (`ui::launch_context`). Where GIO launches from a desktop file it asks for
  the token itself, as for Nautilus's launches, and only for one that says
  `StartupNotify=true`; a program started by its name through `GSubprocess` — an editor off
  the list, the terminal — is given one by `open_with::InFront`, in `XDG_ACTIVATION_TOKEN`
  and `DESKTOP_STARTUP_ID`, and never this process's own. That one is asked for with no
  application named, as the previewer's is: Wayland gives a token, X11's GDK none (measured
  — the test asks for it on Wayland only, `tokens_without_a_desktop_file`), which is as
  well, since a startup sequence a program does not answer keeps a busy cursor for half a
  minute. **GLib before 2.82 refuses the question with no application** — Ubuntu 24.04 has
  2.80 — with a `CRITICAL` and no token, so `open_with::activation_token` names one there, on
  Wayland alone, where GDK looks at none of it. The launches used to go with no context at
  all; the test applications write down the token they got (`App.activation_tokens`), the fake
  terminal too.
- **The properties window asks the disk for almost nothing**
  ([properties.rs](../../src/app/properties.rs)). What it shows of a row is what the listing
  already read (`EntryData`, with the type learnt from the contents), so it comes up at
  once; only the folder the panel stands in has no row, and its entry is read with
  `file_panel::entry_of` in `gio::spawn_blocking` first. Three things are asked after it
  is up: where a link points, the disk's free space, and how much is under a folder. That
  last is [folder_size.rs](../../src/folder_size.rs): one GIO enumeration per folder (so on a
  server one exchange, not an `lstat` per file over FUSE), links not followed — a link to
  `/` would count the disk — a file with several hard links counted once (`id::file`, kept
  only for those with `unix::nlink` > 1, so memory does not grow with the tree), folders
  that cannot be read reported. It runs on a thread of its own with a `Cancellable` the
  window's close request cancels, and the window reads its atomics every 100 ms, as the
  progress window does. Hidden files count: they take space. Not modal, as in Nautilus;
  Escape closes it. The rows carry libadwaita's `property` class (the value in front, its
  name small above it), and the name in the header is not selectable: a selectable label
  took the window's first focus and came up with all its text selected.
- **Permissions, owner and group change in the properties window, and at once**
  ([permissions.rs](../../src/app/permissions.rs)), as in Nautilus: a check box is a `chmod`, a
  pick in a list a `chown`. Everything is a GIO attribute — `unix::mode`, `unix::uid`,
  `unix::gid` — set with `set_attributes_future`, so no thread of ours waits and no
  `chmod` binary runs. While a change is under way the controls are greyed, so quick
  clicks queue up in the user's hand rather than race on the disk; afterwards the files
  are read again and the controls show what the disk says — a refused change springs back,
  with a toast in the window. Several files change together: a box sets or clears its bit
  in each and leaves the rest of each file's permissions alone, and a bit they differ in
  is shown half-set. Links are left out (`chmod` on a link changes its target), and a link
  alone keeps the read-only rows. The lists of owners and groups are every user and group
  NSS knows (`modes::all_users`, `all_groups`), read off the main thread — **under one
  lock** (`NSS_WALK`): `getpwent` and `getgrent` keep their place in the database for the
  whole process and hand back entries in a buffer their next call may move, and two
  properties windows opened together read them on two of Gio's threads at once.

  "To the contents…" walks a folder on a thread of its own (`modes::apply_to_contents`),
  the folders inside and the files each asked their own (`ForContents`, a `Bits` of what
  to set and what to clear apiece): **every box starts with a dash, which leaves each
  one's bit as it was**, and a click sets it, the next clears it, the one after brings the
  dash back (`three_way` — GTK turns `active` over at a click whatever is shown, and
  leaves the dash to us); "Apply" is greyed while every box has its dash. It used to give
  every folder one mode and every file another, starting from the folder's without `x`,
  which took running away from every program inside. A folder is changed before it is
  entered when its new permissions let its owner in, after when they do not; only what
  changes is counted. **The walk is never the administrator's**:
  through `admin://` it could go by nothing but paths, so whoever may write into a folder
  inside could put a link in a subfolder's place between two calls and have root change
  whatever it leads to — `/etc/shadow` as soon as anything. `chmod -R` walks by
  descriptors, and so does this one on what the system has mounted
  ([within.rs](../../src/within.rs)), but gvfs has none to give. So there is no "Retry as the administrator" any
  more, and an administrator's place does not offer "To the contents…"; a file's own
  permissions still change there, in the properties.

  **What this process may not do goes through `admin://`** ([admin.rs](../../src/admin.rs)),
  decided per file by `modes::needs_admin`: only the owner may change permissions or give a
  file to one of their own groups, only root may give it away. `gvfsd-admin` (gvfs-backends)
  serves the local filesystem as root; mounting `admin:///` starts it through pkexec, so
  polkit asks for the password then; each process gets an instance of its own
  (`MountPerClient=true`); and every operation is checked with polkit again for the
  process asking, under `auth_admin_keep`. It implements `g_file_set_attribute` (checked
  against the installed daemon's symbols), so the change is the same GIO call on the
  file's `admin://` twin, escaped as its `file://` URI is. Only this machine's files can go
  that way — a server's or a phone's are their backends' — and what a backend refuses
  outright (`query_settable_attributes`: WebDAV keeps no modes, an archive is read-only)
  is greyed with a word on why. Over `admin://` a call may wait on the polkit dialog for as
  long as the user likes, and nothing of ours waits with it: the changes are asynchronous
  (`set_attributes_future`). Nothing of this is in the journal: Ctrl+Z does not undo it. The
  admin path cannot be tested here — under `dbus-run-session` pkexec would still ask the
  developer's own desktop — and has to be checked by hand, on a live session.
