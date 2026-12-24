# The wastebasket, the recent files and the search

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

Lists that are no plain folder: the wastebasket as a place, the recent files, and a search of the tree whose results stand in the panel.

- **The wastebasket is a place, as an archive is** ([trash.rs](../../src/trash.rs),
  [file_panel/wastebasket.rs](../../src/file_panel/wastebasket.rs),
  [app/wastebasket.rs](../../src/app/wastebasket.rs)) — **and gvfs's**, `trash:///`, as
  Nautilus's is. What it holds is gvfsd-trash's listing (`trash::list`): every trash it takes
  for one, the home one and each disk's own that passes the specification's checks — which
  are gvfs's to make, as for Nautilus. It used to be read through the specification here,
  with checks of its own (a disk's `.Trash-1000/files` a link to `/home` had the home
  emptied through it); they were made by path, and between a check and the deletion that
  followed was a window (R3 of the review), closed by not keeping a trash of our own. Each
  item of the listing gives its file (`standard::target-uri`), which is what a row holds:
  the rows are paths still, and a folder in it is walked into and looked at as before. Where
  it came from and when are read from its `.trashinfo` (`parse_info`), not taken as gvfs's
  `trash::orig-path`, a byte string — a path need not be UTF-8; a `Path=` holding a `..` is
  no place of origin. Nor does a link on a disk brought from elsewhere lead what goes back out
  of the disk's own trash off that disk (`trash::leads_off`): it stays, and is said. Its top is `$XDG_DATA_HOME/Trash/files`, the home trash's own folder
  (`trash::root`), so that going there, back and forth and refreshing are a folder's; the
  listing there is every trash's items, each by the name it had, with "Original location"
  (the folder column, retitled) and "Deleted", a column only it has. Where a path is in it is
  told by the path's shape (`trash::locate`), as an archive's is by the mount's name — **a
  disk's own trash only at the top of a mounted filesystem whose trash gvfsd-trash keeps**:
  its own rule, `ignore_trash_mount` in gvfs's `trashwatcher.c`, through the same GLib calls
  (`trash::keeps_a_trash` over `g_unix_mounts_get`): `x-gvfs-trash` takes a mount,
  `x-gvfs-notrash` leaves it out, fstab is asked for one with no options or one GLib calls
  system internal, and the rest is kept unless it is that — `/`, `/boot`, `/tmp` and
  `/run/user/…` are, here. The table is read again after two seconds: GLib's "changed since"
  answered yes at once after it was read. Told by its shape alone, a stick copied with
  `rsync -a`, its `.Trash-1000` and all, showed the real wastebasket in the copy's place, and
  its files could be neither changed nor put back; the first fix took any mount point's top,
  and `/.Trash-1000` was the wastebasket still. On a server or in an archive there is no such
  top, gvfs mounting them all under one FUSE mount point, which GLib calls system internal
  besides. The three funnels ask it first: it is shown `trash:///docs/a`, its crumbs start at the
  wastebasket's icon, ".." from an item leads to the top and from the top nowhere.
  `trash:///` typed in the path entry goes there, even before anything has gone in. It is
  no visit. A folder in it can be walked into and looked at, read-only: F2, F4, F5 and F6
  out of it, a drag out of it, links, Ctrl+F, the permissions, and F5, F6, F7 and a drop
  into it are refused, each with a sentence that says what to do instead (`trash::Block`);
  F3, Enter and the properties work. **There is no wastebasket in the wastebasket**: F8 and
  Shift+F8 on its items delete them for good, each whole through gvfs with its `.trashinfo`
  (`trash::delete`; counted by the item, not by what is in it), after `confirm_permanent` —
  the name or the number typed, as the preferences say — and inside an item nothing is
  deleted. The bar under the path (a box drawn as the path's field; `AdwBanner` takes one
  button, and this has two) says how much it holds (`trash::item-count`, asked without
  waiting) and offers "Restore" at the top and "Empty the Wastebasket…". **Putting back**
  goes where the item was, making the folders that have gone since, as Nautilus does:
  `g_file_move` from its `trash:///` file, without `OVERWRITE`, which gvfs refuses with
  `Exists` where the place is taken — a look and a move, gvfs's, where a rename of our own
  (`renameat2 NOREPLACE`) had been one step. An operation in the list, counted by the item
  and stopped there (`trash::restore_items`), journalled as `restore`, undone by trashing
  again. **The wastebasket is read once for all that is put back** (`trash::Contents`: by
  path, and by where each item came from), and gvfsd-trash told to look again once, at the
  end (`trash::Settle`): each item used to read it all again, twice. **Emptying** deletes every item gvfs lists — an
  operation in the list, "Emptying the wastebasket" — after the same question with the
  count, what is there and the names they had gathered off the main thread first. A panel
  at the top watches `trash:///`, which a disk's trash reaches too; one standing anywhere in
  it is read again after the application's own operations there (`refresh_wastebasket`),
  and one in a folder of it that went goes up to the top. **Without gvfs there is no
  wastebasket to show**, and the panel says so; F8 still trashes — `g_file_trash` is GLib's.
  **gvfsd-trash is told to look again after anything goes out through it**
  (`trash::settle`): until something lists the wastebasket, it took no notice of a new item
  of the name of one put back or deleted — a file put back and deleted again was not in it
  at all (measured with `gio` alone, gvfs 1.58). And it learns of what goes in a moment
  after, through inotify: undoing F8 asks again for a couple of seconds before it takes the
  item to be gone — once for the whole undo, and only for an F8 of a moment ago
  (`trash::restore_all`). It used to wait so for each item, whatever the F8's age: an old
  one of 500 files undone after the wastebasket was emptied waited 500 times two seconds.
- **The recent files are a list, as a search's results are** (`Run::recent` in
  [search.rs](../../src/file_panel/search.rs)): GTK's list of recently used files, read by
  `GtkRecentManager` in this process — gvfs's `recent:///` would read another's — the
  files of this machine that are still there, with a column of when each was last opened.
  **As gvfs's `recent:///` takes them**, which is what Nautilus shows (its
  `gvfsbackendrecent.c`, read): no folders — written down as one, or found to be one — and
  none an application marked private. **When is the entry's last change** (`modified`),
  not its `visited`: an application opening a file again changes the first and leaves the
  second — on the developer's list, a file opened that day was visited in March, and stayed
  down the list.
  **A recent file in a far place is never asked after** — every FUSE filesystem, the
  network's, and the runtime directory, where gvfs and the document portal are: its row is
  what GTK's list says (name, type, when), with no size, and it may have gone. Asked, a
  FUSE mount held four threads of the shared pool in `request_wait_answer` for good and the
  list never came; the reading now has a thread of its own besides, as a search does. The
  line of the results stands in the place of the path ("Recent files: 12"), ".." and
  "×" lead back, the operations are the ordinary ones, and nothing can be put into it. It
  shows that it is working as a folder does — the list's spinner, after a moment — and not
  with the line's, which is a search's: a search goes on while what it found is already in
  the list. The wastebasket's bar goes with the folder the panel left for it. It
  is read again when GTK's list changes. "Remove from Recent" takes a file off the list,
  by its path (an application writes its URI as it pleases), and leaves the file.
  **What is opened here joins it**, as in Nautilus (`open_with::remember`): Enter, F4,
  "Open with" and F3, either viewer — this machine's files, not the wastebasket's. `recent:///` typed in the path
  entry shows it (`location::is_recent`).
- **The recent files and the wastebasket's top have an order of their own**, newest first
  ([lists.rs](../../src/file_panel/lists.rs)): `use_list_order` keeps the panel's to come back
  to, a header clicked there changes it there and is not saved, and leaving the list puts
  the panel's back. `SortBy::Deleted` and `SortBy::Used` mean the name's order in a folder,
  as `SortBy::Folder` does. Beside a column of dates, the folder column has a fixed width
  there and the name takes the rest; and **a name keeps sixteen letters whatever the other
  columns take** — the list scrolls sideways instead. Before that, the name came down to
  three letters in a panel half a window wide.
- **The tree is searched from a dialog, and what is found stands in the panel**
  ([search.rs](../../src/search.rs) the query, [file_panel/search.rs](../../src/file_panel/search.rs)
  the walk and the results, [search_dialog.rs](../../src/app/search_dialog.rs) the dialog) — Total
  Commander's Alt+F7 with its "feed to listbox" as the only way out. Ctrl+F is the key that
  works on GNOME: Mutter keeps Alt+F7 for moving a window (`begin-move`, measured), so
  there it never arrives. A name is a mask with `*`, `?` or `[` — the whole name, as in a
  shell — or else a part of the name; `;` separates several; case is aside, by `name_key`,
  so in every alphabet. Text inside, the size and "modified" (not older than N, by the
  calendar; or between two days, both whole) narrow it further, and a size or a text
  leaves folders out. The size is counted as the size column writes it, by 1000 or, with
  `binary-sizes`, by 1024 and in KiB (`SizeUnit::bytes`): always by 1024, "at least 1 MB"
  passed over a file the list called 1.0 MB. What it rests on:
  - **The walk builds a row only for what answers by name.** On this machine `readdir`
    gives names and kinds, and only a match costs the `lstat` a row needs
    (`directory::read_entry`, the listing's own); on a server a folder is one enumeration,
    without following links, and a matching link is asked again, following. Links are not
    walked into; `/proc`, `/sys`, `/dev` and the runtime directory — every gvfs server is
    mounted there — are not, unless the search begins inside. A thread of its own, not the
    pool: over a server it can take minutes. Text is read in 64 KB blocks with an overlap
    the needle's length, case folded by `regex`; a NUL in the first 8 KB makes a file
    binary, skipped as `grep -I` does; UTF-8 only. **A text or a size takes regular files
    only** (`EntryData::is_file`): a FIFO was opened, and `open` waited for a writer for
    ever — Stop could not end it, and the thread stayed. What the walk found may have
    changed by the time it is read, so a file of this machine's is opened without waiting
    (`O_NONBLOCK`, `O_NOCTTY`), looked at, and read only if it is still a regular file
    (`open_regular`).
  - **The results stand where the listing stood, and `current_path` stays the folder the
    search began in** — the path entry, the breadcrumbs and F9 are about it — so what tells
    them apart is `showing_results()`. **The path is not shown over them**: a line of the
    results takes its place in the row — what was asked, in which folder, what is found,
    "Change…", "Stop", "×" — as Nautilus puts its search where the location was, the back
    and forward buttons left beside it. Over a list that is no folder's the path said where
    the panel was not. Ctrl+L, Alt+D and `/` bring the entry forward over the line, holding
    that folder; Escape puts the line back, and Enter goes to the folder (an Enter on where
    the panel stands is a refresh anywhere else). ".." and the line's "×" lead back to it,
    a "Folder" column (a template column, not one the preferences choose) says where each
    row is below it and sorts by that (`SortBy::Folder`, which in a folder's own listing is
    the name's order — every row there has one folder). Nothing can be put *into* results:
    F7, F5 and F6 from the other panel and a drop on empty space are refused with a toast,
    since what landed in the folder would not be among them; a found folder takes a drop.
    The operations on what was found are the ordinary ones, the rows holding whole paths.
  - **What is found is taken in ten times a second, 2000 rows at most**: a warm disk gives
    tens of thousands a second, and each costs the main thread ~20–50 µs (the object, the
    sort model's merge) — 20 000 at once stopped the window for half a second. Measured on
    20 000 files: ten ticks of 40–100 ms. The timer is kept by what the last take said was
    left, not by asking whether the walk is still on: a walk that ended within the first
    take left the rest untaken and the line saying it was searching.
  - **A refresh reads again the folders the rows are in**, each on its own, and merges the
    answer as the folder's watch does (`merge_entries`, the rows of other folders left out
    of it), so the marks and the cursor stay: what F8 and F6 took goes, what F2 renamed stays if it
    still answers; a file known to hold the text is not read again while it is as it was.
    **A folder that could not be read this time says nothing of its rows** (`Again::read`,
    `not_read`): they stay, and the line says how many such folders there were, as it does of
    the search's own. Ctrl+R just before the network was back emptied the list, and the search
    had to be made anew. "No such folder" takes the rows away only while the folder that was
    searched is there: a server let go of and a disk taken out say it of every folder.
    **It has a thread of its own and a cancellable of its own** (`results_refresh`), which
    the next refresh calls off, and a new search, and leaving the results; one called off
    merges nothing, since what it found is no answer for the folders it did not come to. It
    was a task of the shared pool with a cancellable nobody held: on a server that stopped
    answering, every F8 and Ctrl+R in the results held a thread of the pool for good, and a
    few left no folder in either panel to be read.
    **What the search found is kept equal to the list**, a refresh in the middle of the search
    included (`Progress::keep`): the rows as they are now, then what the list has yet to take.
    A refresh reads a folder whole, so it brings in files the walk comes to later; those are
    remembered (`ahead`) and passed over then, or they stood in the list twice. Only among
    what the refresh found not taken yet: a list built from the record again, on coming back
    to the results, begins with those very rows, and lost them.
  - **The results are a step of the panel's history** (`history::Place::Results`, beside
    `Folder`): Alt+← from a folder opened out of them shows them again as they were —
    nothing searched again — with the cursor on that folder, once the rows hold it
    (`pending_focus`, taken up as the rows stream in). The entry holds the search, so one
    still going goes on while the panel is elsewhere, and stops when its entry goes: cut off
    by a navigation from further back, pushed out past a hundred, or a new search in the
    panel, which stops every search its history holds. A navigation from the results that
    fails — the folder gone — puts them back (`read_directory_into_model`'s `results`).
  - **The dialog remembers** ([search_history.rs](../../src/search_history.rs)): the ten searches
    asked for lately, every field of them but where they ran, the latest first and a repeat
    moved up, in `$XDG_STATE_HOME/grustyfm/searches` under `save-history` like the other
    histories — erased with it, and by the history window's "clear". The button beside the
    name lists them, a box of flat buttons for AT-SPI's sake, and a pick fills the fields
    (`SearchDialog::fill`, which the dialog opens through too). It opens with the search the
    panel's results answer, or else the last one asked — this session's, kept in the window
    whatever the setting, or the history's first.
