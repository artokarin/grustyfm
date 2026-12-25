# Navigation

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

Where a panel stands and how it gets there: the path entry, completion, the history of places, breadcrumbs, bookmarks, the volumes dropdown, the folder watched.

- **What is typed into the path entry is read by one pure function**
  ([location.rs](../../src/location.rs), `interpret`), against a `Context` the panel fills in:
  where it stands, home, the URI schemes gvfs serves, and the *known places* — the folder
  it is in and every one above it, each with the text the entry would show for it. That
  last is what makes the entry's own text a valid input: a share is shown as its address,
  a folder inside an archive as `/home/u/backup.zip/inner`, a Drive folder by its title,
  and none of those is a path. Relative paths are relative to the panel (they used to be
  relative to the process, and went into the history so); `..` asks `remote::parent_of`,
  so it stops at the top of a share and leaves an archive for its folder, as the ".." row
  does; `~`, quotes and shell escapes from a pasted path, `[user@]host:/path` as sftp and
  `\\server\share` as smb. A scheme counts only if gvfs serves it or `://` follows —
  otherwise `example-server:/mnt` was an address with the scheme "example-server".

  **A path the program puts into a field is a known place too**, whatever is in its name:
  `a\b` typed is `ab`, and a drop on the folder `a\b` went to the one beside it. The fields of
  F5, F6 and the links' dialog are read by `interpret_in_field_of`, with the folder they were
  opened on; the entry remembers where a bookmark, the history or another program sent the
  panel (`set_address_path`), so that Enter after a failure tries the same place again.

  **Where it leads is asked off the main thread** (`settle` in
  [address.rs](../../src/file_panel/address.rs), in `gio::spawn_blocking`): a folder is walked
  into, a file is shown in its folder with the cursor on it (`pending_focus`, picked up
  when the listing lands), and a path that runs into an archive mounts it and goes on.
  **While the question waits, the list's spinner says so**, after the moment a folder's
  reading waits too; Escape, or going elsewhere, lets it go. It used to say nothing: a
  folder on an `rclone mount` took five and a half minutes to answer a `stat` (measured,
  the remote listing the folder), and Enter on it — typed or a completion's row — looked
  ignored. Each
  typed navigation and every navigation at all bumps `address_generation`, so an answer
  that took its time does not pull the panel away from where the user has gone since.
  **An archive, a server from the menu and a disk being mounted go by it too**
  (`mount_answered`, and `MountState` for the disks): an archive of 10 GB takes tens of
  seconds to open, and the panel walked into it from wherever the user had gone by then, the
  marks there lost and the next key meant for another list. What is mounted stays mounted; a
  failure is said either way. A disk picked again while it is being mounted is wanted again.
  **The keyboard is not taken from the other panel** by an arrival that took its time
  (`keyboard_in_the_other_panel`). **A
  path that leads nowhere stays in the entry**, marked with the `error` style class, and a
  toast says why; Escape puts back where the panel stands. It used to be reset at once and
  in silence, so a typo looked like Enter being ignored.

  **Completion** ([completion.rs](../../src/file_panel/completion.rs)) splits the text at its
  last slash and reads the folder part through the same `interpret`, so it completes
  whatever Enter would go to — relative, `~`, an address on a mounted share. The folder is
  listed once, with `gfile::listing_future` — GIO's `enumerate_children_future` (Gio's own
  pool locally, D-Bus on gvfs, so nothing of ours is held), names no file can have left out, and each keystroke within it only filters; a newer folder
  aborts the read's `JoinHandle`, which drops the GIO futures and cancels them. **An
  address that is not mounted is never listed** — mounting is what Enter does, not what a
  letter does. The list is a `Popover` parented to the entry by hand (unparented in the
  panel's `dispose`) with **`autohide` off and `can-focus` off**: an autohiding popover
  grabs the keyboard, and the keyboard has to stay with the entry the whole time, as it did
  with `GtkEntryCompletion`, which 4.10 deprecated. The rows are the remembered servers,
  the bookmarks, up to five places from the history (see below) and the folder's names, in
  that order; a place already on the list in another form, or where the panel stands, is
  left out.

  **The keys are Firefox's.** The arrows — and Tab, once there is nothing left to extend —
  walk the rows, and the entry shows the row they are on; typing on goes on from there.
  Past either end is back to what was typed. Enter on a row, or a click, goes there at
  once: a name or a bookmark by its path (a file is shown in its folder), a place from the
  history by its location, a server as the network menu goes to one. With no row picked,
  Enter is the entry's. The first Escape gives back what was typed and closes the list,
  the second leaves the entry. Tab still extends the name as far as every candidate
  agrees, or takes the only one.

  **The likeliest folder is written out as it is typed**, selected after the cursor, the
  way Firefox writes out an address: the child of the typed folder whose name begins so
  and under which the history's places weigh most (`Places::autofill_child`), up to its
  slash. Enter goes there, typing on replaces it, Tab, → or End take it, and Backspace takes
  it back — after which nothing is written out again until a letter is typed. That is
  told apart by `insert-text` and `delete-text` on the entry's *delegate*, the `GtkText`
  inside it, which is what emits them. Only for a folder the listing has (the history may
  remember one that has gone, and a share that is not mounted has no listing), and never
  when what is typed is a whole name already: `/data/proj` does not become
  `/data/proj-old/`. The rows stay those of what was typed, held in `Completion::typed`.

  The listing also marks the text `error` while it is typed, when the folder is not
  there or nothing in it or in the history fits what follows — and *only* then: a share
  that is not mounted says nothing about the text. Text the panel puts in itself goes
  through `set_address_text` or `put_text_quietly`, which complete nothing. What completion
  inserts is remembered with its real path (`completion_picks`), which joins the known
  places: on Drive the inserted text is titles. A row is an icon, the name with what was
  typed in bold (Pango markup; a place found by words is bold where they matched, not
  wherever the letters occur) and, dimmed after a dash, where it is. The list is as wide
  as the field and lined up under it: `compute_bounds`, because `width()` is the text area
  alone, short of the field by its padding and border. The rows need `navigation-sidebar`,
  or a picked one looks like the rest.

  **The history of visited folders** ([places.rs](../../src/places.rs)) is what the rows and the
  written-out folder come from, and what the history window lists. A place is remembered
  by `location` — what leads back to it: a local path, a share's real URI (on Drive
  made of ids), a folder inside an archive as the entry shows it — and by `title`, the
  entry's text for it, which is what is searched. A path among the locations is gone to as it
  stands (`location::remembered`), not read as a typed line, which takes a space at a name's
  end for a slip and a backslash for an escape. A visit is a navigation whose read
  *succeeded*: recorded in the read's completion when it had somewhere to revert to, so a
  path that would not open, a refresh and the first read at startup are not visits. Ranked
  by Firefox's frecency — the last ten visits weighted by age (100 within four days, down
  to 10 past ninety), scaled to the number of visits ever — so old visits fade by
  themselves and nothing ages the list; at most a thousand places are kept, and the one
  that goes is the lowest. Words typed with no slash are matched as zoxide does, in order
  along the path and the last one in the folder's own name: Firefox's "anywhere" suits
  pages, but a path holds every folder above it, and `home` would match everything. The
  file is `$XDG_STATE_HOME/grustyfm/history`, GVariant's text form (`a(ssuax)` behind a
  version), written two seconds after a change and at exit (`app.connect_shutdown`); a full
  one reads in 6 ms. A broken one is a warning and an empty history. Held in a
  `thread_local!` — everything that touches it runs on the main thread — and **read once,
  at the application's startup** (`connect_startup` in [main.rs](../../src/main.rs)), with the
  journal and the searches: they are the process's, and every window shares them. Read
  for each window, a second one put the files over what the process held — this session's
  operations, which Ctrl+Z walks back, whatever had not been written yet — and numbered
  operations afresh, so an old toast's "Undo" could undo another
  (`test_another_window_keeps_what_ctrl_z_undoes`, `App.open_another_window`). **`save-history`
  off means no history anywhere**: turning it off erases the file and the memory, a file
  found at startup with it off is erased too, and nothing is recorded until it is on.

  **The journal of file operations** ([journal.rs](../../src/journal.rs)) records what F5, F6,
  F8, F2 and F7 did, and the links made from the menu, where each already knows how it
  ended: the copy's completion, the end of the move's walk (`report_move_result`, which
  sees the whole of it), the deletion's, F2's and F7's success — their failures keep the
  dialog up to try again, so they are not operations — the links', and putting back from the
  wastebasket (`restore`). An operation keeps what was picked, the top level only: per item
  where it was and where it is (paths as bytes — they need not be UTF-8 — written as GVariant
  bytestrings, `b'…'`, which carry a NUL that reading strips), the titles as the panel
  showed them, how many were asked for against how many were done ("3 of 5"), how it ended
  and whether it was undone. A copy marks each item **`fresh`** when nothing stood at its
  destination before (`Places::made`: the engine knows how each item went), and a move marks
  one it poured into a folder that was there **`merged`**. The two share the item's one flag in the file, a copy's and a
  move's, rather than making a new version of it: a build that cannot read the file starts
  the journal afresh and loses every operation at its next write, and an installed build
  older than the one being tried reads the same file. **A copy keeps what it did**, not
  what its plan held: stopped or failed halfway, only what it came to (`Places::done` in
  [copy_manager.rs](../../src/copy_manager.rs)), a folder poured into among it once anything
  has been written there. **An operation that did nothing is not journalled at all**, of any
  kind (`Journal::record` refuses one with no items, and hands back no id): it held Ctrl+Z,
  every press, with nothing to undo, and what was done before it was out of reach. A copy
  knew that and the others did not, so a move into a folder with no right to write, after a
  rename, left the rename to the history window. So **whatever was done has to be among the
  items**: a folder deleted for good in part — stopped, or with something in it that would
  not go — is one (`Deleted::in_part`), or Ctrl+Z would go past it and undo something else.
  A `fresh` item keeps **`made`** too, what the copy was like when it ended
  ([fingerprint.rs](../../src/fingerprint.rs): one number for the whole tree — every entry's
  path, kind, a file's size and modification time, a link's target; not a folder's own
  time, which an editor's swap file changes, nor permissions), taken with no `Cancellable`,
  since a copy that was stopped still made what it made. That one did need a second version
  of the file: version 2 ends each operation and each item with a dictionary (`a{sv}`), the
  fingerprint under `made` in an item's, and a key a build does not know it leaves alone, so
  what comes next needs no version of its own. Version 1 is still read; a build from before
  version 2 cannot read the file and starts the journal afresh at its next write — install
  the new one. The last 500 are kept, in
  `$XDG_STATE_HOME/grustyfm/operations`, under the same `save-history`; the writing behind
  both files is [state_file.rs](../../src/state_file.rs). **This session's operations are kept
  for undoing whatever the setting says**: with it off, or after the history is cleared,
  they stay in memory, *hidden* — not shown, not written — and go at exit.

  **Undoing** ([undo.rs](../../src/app/undo.rs)) runs each mechanism backwards, after checking
  the disk, because an old operation may find it changed: a rename renames back unless the
  new name is gone or the old one taken — on Google Drive, where F2 changes the title and
  leaves the path of ids as it was, the title goes back, while the file still bears the one
  it was given; a new folder is deleted only while it is a folder
  and empty (`NotEmpty` is the refusal; `g_file_delete` takes a file as readily, and took
  one that had come to stand under the folder's name since, for good); a move goes back
  through the move itself (`move_each`), with its questions and its progress, each item
  into the folder it came from and under the name it had there (`arrival_back`) — a
  search's results and the recent files hold many folders, and everything used to go
  into the first one's, only what had come from there; an F6 to a new name came back under
  that name. Not on Google Drive, whose paths end in ids (`remote::names_by_id`), which are
  no name to give back. **What a move merged into a folder that was there stays**: taken
  back whole, that folder took what it held before with it — a folder merged from a stick
  into Documents went back to the stick with all of Documents. A toast says it stays, and a
  move that only merged cannot be undone, as a copy that merged cannot. A copy loses only
  its `fresh` items — into the wastebasket, or on a server for good after asking — since
  taking away a copy that
  replaced or merged into something takes that too; and **each only while it is as it was
  made**: a folder copied to a server and worked on there for a week went whole, past the
  wastebasket, when its copy was undone from the history. So every copy is looked at first,
  off the main thread (`look_at_copy`): its fingerprint again, against `made`. Changed,
  it is kept and a toast says so, and the operation is undone in part
  (`journal::undo_in_part`); gone, it is let be — a copy that is all gone counts as undone,
  and Ctrl+Z goes on past it; one with no `made` (a copy version 1 recorded) is asked
  about, in the question a server asks anyway, which then says both. **Once a question is
  answered, they are looked at once more** (`those_still_so`), by what they were like when it was
  asked: it may have stood open for an hour, and what was changed on the server meanwhile went
  for good. So where the wastebasket refused them and the question came after. A server that changes a
  file's time by itself after the write — SMB's delayed write time, Drive after processing an
  upload — makes its copy look changed: it is kept, which is the side to err on; a deletion into the wastebasket is put
  back by [trash.rs](../../src/trash.rs), which takes from gvfsd-trash's listing the latest item of
  that path deleted while the operation ran (`began`..`at`, a second either side) and moves
  it back through gvfs; a permanent
  deletion cannot be undone, and says so; a symbolic link is deleted while it is still a
  link and leads where the one made did — what it holds against what a link made to the
  same file would hold, absolute or relative: any link of the name went, one somebody had
  put in its place since with it — and a hard link only while it is still a second name of
  its file
  (`gfile::same_file`) — with the file deleted or replaced since, the link may be all that
  is left of the data, and it stays; what was put back from the wastebasket goes into it
  again (`g_file_trash`). What a copy or a move *replaced* is gone for
  good, as after Nautilus's undo. The undoing is not journalled itself: the move and the
  deletion take a `Journalled::UndoOf(id)` and mark the operation undone (in part, where
  only part could be) instead of recording a new one. **Ctrl+Z walks this session's
  operations back**, one per press, and stops at one it cannot undo rather than reaching
  past it; an operation from before is undone by its button in the history window, and a
  deletion's or a move's toast has one too (`app.undo-operation`). One undo runs at a time
  (`journal::begin_undo`), **and can be called off**: what it does is an operation in the
  list, with its count, a pause and a cancellation (`undo_items`, `AppWindow::run_operation`),
  and asked about before the window closes; the look at the copies before it, which changes nothing, has
  a toast with a "Cancel" (`AppWindow::look_aside`). A server that had stopped answering kept
  the undo for good, and every later Ctrl+Z was told that the one before it was still running.
  Called off while the copies are looked at, or before any item was done, the operation can be
  undone yet; later, it is undone in part.

  **The history window is one timeline** ([history_window.rs](../../src/app/history_window.rs)):
  every visit the history keeps (ten per folder) and every operation shown, the latest
  first, under a heading per day. **The heading is a row of its own** — not activatable,
  not selectable — and not a section header: with `GtkSortListModel`'s section sorter and a
  header factory, GTK 4.14 keeps the first *item* at the top edge, the first heading above
  it out of sight (63 px, measured), and scrolling back to 0 is undone at the next layout.
  A visit opens its folder; an operation shows where it left things, with the cursor on the
  first (`FilePanel::show_item`). Undoing from the window closes it first: a move back may
  ask questions over the main window, and a modal window would stand in their way.

  **Breadcrumbs** ([breadcrumbs.rs](../../src/file_panel/breadcrumbs.rs)) are on by default, as
  in Nautilus, and a switch in the preferences turns them off (`path-breadcrumbs`): the
  text path, which a two-panel file manager has always shown. Nothing flashes at the start
  either way: the panels are set up in `AppWindow::new`, before the window is shown. Entry and buttons are two pages of one
  `GtkStack`, the entry first so it is what shows before the setting is read; the line of a
  search's results is the third, shown over both while the list holds them
  (`show_resting_page` picks among the three). Ctrl+L,
  Alt+D, `/` or `~` in the list and a click beside the buttons bring the entry forward
  (`focus_address`); Escape, a navigation, or the focus going *elsewhere in the window* put
  the buttons back — not the window losing focus, since what was typed is still wanted.
  The places are `remote::crumbs`, a pure function with the three readings `display` has:
  a share begins at its server — the icon the volumes dropdown gives it and the name the
  network menu gives it (`example-server`, `someone@example.com`), the address being the tooltip;
  the address itself took half the row to repeat what the dropdown above it said — an
  archive is its folder then its file (standing for its top) then what is inside, a Drive
  folder is its title. Going up to a place already on
  the row keeps the ones below it, as Nautilus does; the one the panel stands at is told
  apart by its weight. **It is drawn as a line of text, in a field like the entry's**
  (`install_path_bar_css`, the `path-bar` class): the theme's buttons are bold, padded for
  a toolbar and filled when not `flat`, and with them the row fell apart — a bold "/" root
  that read as a separator, wide gaps, a grey slab for the current folder, and a bare row
  that jumped to a field on Ctrl+L. Now the field is libadwaita's own entry background,
  the root is a drive icon (still named "/" over AT-SPI), the buttons are flat, narrow and
  in the text's weight, and the current one is bold. A middle click opens a place in
  the other panel (the window wires `set_on_open_in_other_panel_callback`), a right click
  offers that and copying the path. **The row scrolls itself to the current button from a
  tick callback**, not from the adjustment's `changed`: that is emitted while the viewport
  is being allocated, before the buttons inside it are, and measured, the last folder was
  left cut off.
- **The bookmarks are GTK's file** ([bookmarks.rs](../../src/file_panel/bookmarks.rs)),
  `gtk-3.0/bookmarks` as Nautilus writes it, after the XDG folders there are — and watched
  (`GFileMonitor`), so that one added elsewhere shows at once; it was read at startup only.
  A bookmark whose address has no path, a share not mounted, is shown and mounted when
  picked, as typing the address does; it used to be left out without a word. A pick goes as
  a typed path goes (`go_to`): asked off the main thread, and one that leads nowhere says so
  in a toast — a bookmark on a folder gone did nothing at all. The path entry offers them
  by name, an address as its location (`bookmark_matches`).
- **The volumes dropdown is driven by its popup list's activation, not by its
  selection** ([volumes.rs](../../src/file_panel/volumes.rs)). A pick that lands on the row
  already selected changes no selection and emits no `notify::selected-item`, so picking
  "Home folder" did nothing from anywhere inside home: that row is selected from startup
  and the selection never follows the panel. `GtkDropDown` does not expose its list, so
  it is found by walking the widget tree — the popup is a `GtkPopover` child of the
  dropdown and the list is the only `GtkListView` under it (`gtkdropdown.ui`) — and that
  list is `single-click-activate`, so it reports every pick, the repeated one included.
  Should a future GTK build the dropdown differently, the walk finds nothing and the
  selection is listened to instead: the failure mode is the old behaviour, not none.
  The `updating_dropdown` flag guards that fallback only — activation is never emitted
  by `set_selected`.
- **The standard places are Nautilus's, in its order**: Recent, Home, Desktop, Wastebasket,
  Filesystem root (`standard_places`, pure). The desktop only where it is a folder of its
  own — with none set up, GLib names the home itself — and it is an ordinary folder; the
  recent files lead to no folder (`Standard::Recent`, `FilePanel::show_recent`); the
  wastebasket to its top, [`trash::root`](../../src/trash.rs).
- **The selection is a function of where the panel stands** (`sync_volume_selection`,
  called from every navigation and from the rebuild of the list): the volume whose root
  is the **longest** prefix of the current path, because the roots nest and the shortest
  match would name `/` for everything — except that a path in the wastebasket is the
  wastebasket whatever disk its trash is on, and the recent files are the recent files. Nothing else sets it — it used to be set by a pick
  and by nothing else, so the button named a volume the panel had long since left. Two
  details: the match is on the path as *displayed*, so inside an archive it names the
  volume the archive file lives on rather than `/` (the gvfs mount point is under `/run`
  and `is_system_mount` keeps it out of the list); and a path that matches nothing leaves
  the dropdown alone rather than blanking it — an absolute path always matches at least
  the filesystem root, so that case is the panel before it has been pointed anywhere,
  and GTK renders an empty selection as a literal "(None)". The choice itself is a pure
  function over the roots, hence unit-tested without a display.
- **The line between the standard places and the drives is a section header**, not a
  separator packed into a row: a row's background covers everything the row holds, so a
  separator inside it was highlighted along with the row — and wrapping the row in a box
  to hold one also pushed its text a couple of pixels up, because a vertical box hands a
  child its natural height and packs it at the top. Sections need a section model, which
  a `GListStore` is not, so the dropdown is handed a `GtkSortListModel` whose section
  sorter is its main sorter too (sections have to be contiguous runs; the sort is stable,
  so the order within each stays the one `collect_volumes` built). The header factory
  draws the line for every section but the first. That this reaches the popup at all
  rests on `GtkFilterListModel` and `GtkSingleSelection` — what `GtkDropDown` wraps a
  model in — both implementing `GtkSectionModel`, checked in GTK's sources. Positions
  handed to `set_selected` index that sectioned model, which is why `dropdown_items()`
  reads it and not the store. One of the **four CSS providers in the application** belongs
  to this (`install_dropdown_css`, matched by the `volumes-dropdown` style class the markup puts on
  the widget), and both rules in it are the same lesson — the theme sizes a widget for
  what it usually holds, and these hold something smaller. The header is sized for text
  (a letter above a group of names), so its `min-height` and padding showed as a gap above
  the first row and a hole under the last standard place; the spacing around the line is
  the separator's own margins instead. The eject button is sized as a button, taller than
  a row of an icon and a label, so a row grew by ~8px the moment its volume was mounted
  and the button appeared; its height is now its icon's. Measured: `min-height: 20px`
  still stretched the row, 24px more so. Width costs no height, so the button is kept
  wide enough to hit.
- **The panel's folder is watched** ([watch.rs](../../src/file_panel/watch.rs)), so that what
  other programs do there shows: a download arriving, files another manager moved away
  (dragged out of this one, say). A `GFileMonitor` is set once a folder has been read, and
  a change reads it again 300 ms later, at most once a second while events keep coming.
  That reading is **merged, not applied**: applying replaces every row, and the selection,
  the cursor and the scroll went with them — a download would have taken them once a
  second. `changes` (a pure function) keeps every row whose entry is equal in every detail
  as the very object it was, so GTK has nothing to move; only rows gone or changed are
  taken out, in runs, and the new ones appended (the sort model puts them in place).
  Measured: a file arriving above the cursor, far down a long list, moved neither it nor
  the scroll. A *changed* row is a new object, and GTK moves the cursor to a neighbour
  when its row goes — so a replaced row gets its mark back and the cursor too, by path
  (`keep_place`, `restore_place` in [marks.rs](../../src/file_panel/marks.rs)); the keyboard
  with it only if the list had it before the rows went, the row that had it being gone by
  then. A cursor whose row stayed is left alone: putting it back would scroll the list.
  The reading neither bumps
  the generation — it would call off a navigation under way — nor runs while one is in
  flight, and shows no spinner. A folder gone from under the panel leads it up to the
  nearest one still there, with a toast — gone by an answer (`no_longer_there`), asked by the
  worker that could not read it: a mount that has stopped answering says nothing, and the
  panel stays where it is. Refreshes after the application's own operations
  still replace the list, keeping the marks and the cursor by path — the cursor's row
  compared as the *object* (`restore_place`): with every row replaced, GTK keeps the
  selection's position and sends the focus to the first row, "..", so a row of the same
  path at the same place looked put back while the arrows went on from "..". Found by the
  refresh button's test; every refresh of a focused list did it. **The keyboard is put on
  the row by a scroll and a grab** (`put_keyboard`): the scroll alone moves it only in an
  active window, so a list that changed behind another one — the history window, or F8's
  question not yet closed while its deletion was already read — got it back on the volumes
  dropdown, and no arrow moved the cursor. Found by a CI run, slower than any of ours, and
  repeated on X11 with the window manager held still as the question was answered. **Nothing
  under gvfs is watched**: there, making a monitor is a synchronous
  D-Bus call to the backend — a hung server would hold the main thread — and
  `gio::FileMonitor` is not `Send`, so it cannot be made on a worker and handed over without
  `unsafe`. A folder of a server the system mounted, NFS say, is watched, for the changes made
  from this machine, and its monitor is made on the main thread as any other: only after a
  reading the server has just answered, a home there included. A worker would be no safer: GLib
  has one lock for all of its inotify watches, and a call hung with it would hold the main
  thread at the next folder watched.
