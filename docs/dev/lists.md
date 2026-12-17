# The wastebasket, the recent files and the search

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

Lists that are no plain folder: the wastebasket as a place, the recent files, and a search of the tree whose results stand in the panel.

- **The wastebasket is a place, as an archive is** ([trash.rs](../../src/trash.rs),
  [file_panel/wastebasket.rs](../../src/file_panel/wastebasket.rs),
  [app/wastebasket.rs](../../src/app/wastebasket.rs)) — read through the freedesktop.org
  specification directly, never through gvfs's `trash:///` (see [the GUI tests' notes](../../tests/gui/CLAUDE.md): under the tests
  `gvfsd-trash` watches the developer's trash). Its top is `$XDG_DATA_HOME/Trash/files`, the
  home trash's own folder, so that going there, back and forth, refreshing and watching
  are a folder's; what the listing puts there is every trash's items (`trash::all`: the
  home one and each near filesystem's `.Trash/$uid` and `.Trash-$uid`, far mounts not
  asked, a filesystem bound twice counted once — **and a filesystem's own trash only once it
  passes the specification's checks**, `trash::usable`, as GLib's `g_file_trash` makes them:
  it, its `files` and its `info` no links (`symlink_metadata`), the user's own, the
  administrator's `.Trash` sticky. A disk is anyone's to write: a stick made elsewhere with
  `.Trash-1000/files` a link to `/home`, or another user's `/dev/shm/.Trash-1000`, had the
  home folders listed as deleted items and emptied through the link; a refused trash is
  said in the log once a run. A `.trashinfo` whose `Path=` holds a `..` is no place of
  origin), each by the name it had (`.trashinfo`),
  with "Original location" (the folder column, retitled) and "Deleted", a column only it
  has. Where a path is in it is told by the path's shape (`trash::locate`), as an archive's
  is by the mount's name, and the three funnels ask it first: it is shown `trash:///docs/a`,
  its crumbs start at the wastebasket's icon, ".." from an item leads to the top and from
  the top nowhere. `trash:///` typed in the path entry goes there, even before anything has
  gone in (the folder is not there yet, and the listing does not need it). It is no visit.
  A folder in it can be walked into and looked at, read-only: F2, F4, F5 and F6 out of it,
  a drag out of it, links, Ctrl+F, the permissions, and F5, F6, F7 and a drop into it are
  refused, each with a sentence that says what to do instead (`trash::Block`); F3, Enter
  and the properties work. **There is no wastebasket in the wastebasket**: F8 and Shift+F8
  on its items delete them for good, with the `.trashinfo` (`trash::forget`), after
  `confirm_permanent` — the name or the number typed, as the preferences say — and inside
  an item nothing is deleted. The bar under the path (a box drawn as the path's field;
  `AdwBanner` takes one button, and this has two) says how much it holds, counted afresh,
  and offers "Restore" at the top and "Empty the Wastebasket…". **Putting back** goes where
  the item was, making the folders that have gone since, as Nautilus does, and refuses a
  place taken — refused by the rename itself (`renameat2` with `RENAME_NOREPLACE`; a look
  and then `rename(2)` replaced what was saved there in between, an empty folder too) — on a thread of its own, journalled as `restore`, undone by trashing again.
  **Emptying** deletes every trash's items — an operation in the list, "Emptying the
  wastebasket" — after the same question with the count, and the infos no
  item answers any more — what is there and the names they had gathered off the main
  thread first, a `.trashinfo` read and a look apiece, which in a wastebasket long
  unemptied stood the window still before the question came up. A panel standing in the wastebasket is read again when anything
  goes in, comes out or is deleted there (`refresh_wastebasket`), and one in a folder of it
  that went goes up to the top: only the home trash is watched.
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
  what GTK's list says (name, type, when), with no size, and it may have gone. Asked, an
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
  leaves folders out. What it rests on:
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
