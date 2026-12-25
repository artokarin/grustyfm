# The file list

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

What a panel shows and what is done in it: columns, sorting, the cursor and the marks, groups, the context menu, the quick search, drag and drop.

- **The columns after the name are a table** ([columns.rs](../../src/file_panel/columns.rs)):
  Nautilus's set less "Recency" (it comes from the recently-used list and is empty outside
  its "Recent" view), with type, size, modified and permissions shown by default.
  `column-order` and `visible-columns`, shared by both panels, decide the rest; the view is
  `reorderable: false`, so dragging a header cannot make it disagree with them. **A new
  order takes them out of the view and puts them back in it** (`apply_column_layout`):
  moved with `insert_column`, GTK 4.22 put the headers in order and the rows' cells not —
  the name came last of three over AT-SPI — once three hidden columns stood before them
  (the search's folder, the wastebasket's and the recent files' dates). What each
  cell shows is read with the entry, on the worker ([`Details`](../../src/file_entry.rs)), and
  costs no extra round trip: locally from the one `lstat` the type already needed — a
  listing of 10 000 files went from ~2.4 ms of `readdir` to ~15 ms, owners' names looked
  up once per id — and on gvfs from the same enumeration, each attribute asked after with
  `has_attribute` first, since GLib ≥ 2.76 complains about a getter for one the info does
  not hold and backends differ (WebDAV keeps no modes). The type is **guessed from the
  name first**, and from the contents only where the name says nothing — a regular,
  non-empty file, on a disk of this machine (`gfile::is_far` says no: not an archive, gvfs,
  rclone or sshfs, and not NFS or SMB, where an open is a round trip). That
  is a **second pass**, after the listing has landed (`sniff_types_async`): the time goes
  not into reading 4 KB (~3.5 µs a file, `O_NOATIME` so the "Accessed" column stays put)
  but into GIO matching the bytes against every type's magic, ~40–170 µs a file, and
  `/usr/bin` — 3500 files with no extension — took 0.6 s in one pass and now shows in
  0.23 s with the types filling in. A `FileEntry` keeps the learnt type beside its
  immutable data (`learn_type`); the columns and the sort read either through
  `file_entry::Row`, and a list sorted by type is sorted again when they arrive. The next
  read cancels the pass, through the read's own `Cancellable`. For the name alone,
  `g_content_type_guess` is given **no data** (`None`), not an empty buffer: `&[]` is a
  file of no bytes, and GIO answers `application/x-zerosize` for every name — which is
  why it used to be called through the FFI, before gio 0.22 took an `Option`. GIO's
  "uncertain" flag is **not** "unknown":
  it is set whenever two types claim the name — `*.json`, `*.png`, `*.crt` — and the type
  given is still the likeliest; only `application/octet-stream`, the fallback, means the
  name says nothing. Each column has a **fixed width**, measured from a wide
  sample of its kind and its title with the sort arrow — left to GTK, a column takes the
  width of the cells realized so far and changes as rows scroll in. The secondary columns
  are `dim-label`, so the name is what the eye finds first; permissions are in the text
  font, since `monospace` spread `rwx` out until it read as letters with gaps. Dates are
  relative by default, as in Nautilus, or in full with `full-dates`; every format is
  translatable, as the order of day and month is the language's. Permissions are `ls`'s
  `-rw-r--r--`, or `chmod`'s `644` with `numeric-permissions` (four digits where a set-id
  or the sticky bit is set). **Sizes are GLib's** (`glib::format_size`, Nautilus's): by 1000
  as GNOME counts, "1,5 КБ" — or by 1024 with `binary-sizes`, "1,5 КиБ" — the units from
  GLib's catalogue and the decimal comma from the locale; they used to be divided by 1024
  and called "kB", with a point in every language. The list, the properties ("1,5 КБ
  (1 536 байт)", GLib's long format), the progress, the operations and the checksums all
  write sizes so, through `utils::format_file_size`, which reads the setting from an
  atomic the application keeps (`follow_size_units`, connected at startup before any
  panel's handler) rather than having it handed down to each.

  **The preferences page writes the settings and nothing else**
  ([column_chooser.rs](../../src/app/column_chooser.rs)); the panels follow them through
  `changed::`, whoever wrote them. It is Nautilus's "Visible Columns": a switch per column,
  the order changed by dragging a row (`DragSource`/`DropTarget` carrying the column's id)
  or from the row's "⋮", and the rows built afresh whenever the order changes. The "⋮" is
  a box of flat buttons rather than a `GtkPopoverMenu`, whose items have no accessible
  name, and its button is named after its column — the network menu's two lessons. The
  page's handlers on the shared `gio::Settings` are disconnected when the window is
  destroyed, or each opening would leave a set behind.
- **Each panel has an order of its own** ([sorting.rs](../../src/file_panel/sorting.rs)), kept in
  `sort-left`/`sort-right` as `(column id, descending)`, and **positions in the list are
  positions in the sorted model, never in the store**: the view shows a
  `GtkSortListModel` over the `gio::ListStore`, so activation, the cursor, the marks and
  `focus_row_of` all go through `selection_model()`. The model's
  sorter reads the panel's `SortOrder` (an `Rc<Cell<…>>`, not a weak reference to the
  panel upgraded in every comparison); ".." first, then folders, then the rest, in either
  direction; values compare with names as the tie-break, always A to Z, and an entry with
  no value goes last either way round; names compare in the order of the user's language
  — "ё" between "е" and "ж", not after "я", where code points put it — case-blind, with
  numbers by value (`file2` before `file10`). That is GLib's key for file names
  (`glib::FilenameCollationKey`, Nautilus's), made on the worker once per entry
  (`SortKey`, ~0.8 µs) **from the name lowered**: from the name as it is, a capital
  outweighed a number in GLib's key, and `File3` came after `file10` (measured in ru_RU).
  A search's results compare their folders the same way, the folders' keys kept, since a
  path's takes ~3 µs to make. The order of a language is the locale's, so the unit tests,
  in C, hold what every locale shares, and a GUI test the "é". The worker sorts the
  listing by the same function first, so the model's TimSort finds it in order —
  measured on 10 000 files, the listing lands in
  ~90 ms instead of ~180 ms; re-sorting them takes ~11 ms. GTK keeps the cursor on its
  item through a re-sort (measured), and a mark is the item's own, so nothing restores
  them.
  **The column view's sorter is only a mirror and an input.** Every column has a sorter
  that compares nothing, because without one a header is neither clickable nor shows an
  arrow; a click changes the view's sorter, and the panel takes the change — or, with
  `sort-needs-ctrl` and no Ctrl held, puts the arrow back, nothing re-sorted. Whether Ctrl
  was down is caught by a capture-phase `GestureClick` on the view that claims nothing,
  so resizing a column and picking a row are untouched. Ctrl+F3–F6 start a column the way
  Total Commander does (names and types A to Z, dates and sizes newest and largest first)
  and turn the one already in use round; a header click is GTK's, ascending first. All of
  this was checked with real XTEST clicks on the headers, which AT-SPI cannot reach.
- **The cursor and the marks are two things, as in Total Commander and Midnight Commander**
  ([marks.rs](../../src/file_panel/marks.rs)): the operations take what is marked, or, with
  nothing marked, the row under the cursor (`FilePanel::targets`, a pure `subject` behind
  it); F3, F4 and F2 take the row under the cursor whatever is marked. The **cursor is
  GTK's selection** — the view's model is a `GtkSingleSelection` (autoselect, never empty)
  — so the bar a click or an arrow moves is GTK's to draw and move, and a double click and
  a drag start from it as before. The **marks are the rows'** (`FileEntry::marked`, a
  property with an explicit notify), shown by every cell through a `PropertyExpression`
  `ListItem.item → FileEntry.marked` bound to `css-classes` when the cell is set up — GTK
  follows both the row bound and its mark, so `bind`/`unbind` hold nothing. A mark is bold
  in the accent colour (`install_marks_css` in [mark_color.rs](../../src/file_panel/mark_color.rs),
  the fourth provider), the secondary columns
  undimmed; on the cursor's row, which is accent-tinted, it still reads (checked in both
  themes). The keys: Insert and Space mark and go down a row (Space only while no name is
  being typed); Shift with the arrows, Page Up/Down, Home and End **turns over** the rows
  it passes, as Midnight Commander's Shift does — marks the unmarked, unmarks the marked —
  with no memory of what came before (`turned_over`, pure). The cursor counts as standing
  at the top edge of its row: going down it passes over its own row and those below up to
  the one it lands on, going up over the rows above up to and with the one it lands on, so
  a step up takes back exactly what the step down before it did, Shift let go in between or
  not. Two earlier ways were reported, with a screen recording: one marked the row left
  whichever way, so Up after three Downs marked a fourth row; one remembered a run while
  Shift was held and shrank it on the way back, so letting go of Shift between the presses
  made Up mark again. Ctrl+A and Ctrl+Shift+A mark and unmark everything. ".." is never marked (`set_marked` refuses).
  The mouse: Ctrl+click marks a row or unmarks it, Shift+click marks from where the
  cursor was at the press to the row — or unmarks, begun on a marked row, as Shift with the
  keys does — the middle button marks (claimed on the press — the
  row's own gesture takes any button); a plain click moves the cursor and leaves the marks,
  as in Midnight Commander, or with `click-clears-marks` takes them off, as in Total
  Commander's Windows mode. The left button's gesture acts on the release and claims
  nothing, so a press that becomes a drag never reaches it. The colour is `mark-color` —
  `accent`, or `#rrggbb`: the preferences offer the accent — a button filled with it — and
  GNOME's nine accent colours as swatches, in libadwaita 1.6's values, and "+" opens GTK's
  colour chooser for any other. A colour is a
  swatch's, a background; text in it as it is would not read on both a white list and a
  dark one, so a mark takes its *standalone* version by libadwaita 1.6's own rule for the
  accent — in OKLab, lightness at most 0.5 on a light style and at least 0.85 on a dark
  one, hue and chroma kept (`standalone`, pure, the nine checked against libadwaita's own
  values). libadwaita 1.5 has neither the accent colours nor the CSS to do this, so the
  provider is kept and loaded again on `changed::mark-color` and on the style manager's
  `notify::dark`. The accent stays `@accent_color`, which each style defines for itself.
  **Nautilus's way stays a setting** (`selection-style` = `selection`): the view is handed
  a `GtkMultiSelection` over the same sorted store instead, both built in `sorting.rs`,
  and `selection_model()` answers whichever is in use; everything behaves as it did before
  the marks — the arrows select, the operations take the selection, a right click or a
  drag on a row not selected selects it alone, the other panel's selection goes when a
  panel becomes active and Tab selects the first row — with two additions: Insert adds the
  row the keyboard is on to the selection and goes down (adds, not toggles: an arrow has
  just selected the row it arrived on), and the middle button toggles a row. Switching
  drops whatever either way had picked.
  What lives how long: going to another folder drops the marks with the rows; a refresh of
  the same folder (a read with nowhere to revert to), the hidden files switch and a change
  made elsewhere keep them and the cursor by path; Tab keeps both panels' as they are; a
  completed copy takes the marks off what it copied (`AppWindow::unmark`), a cancelled or
  failed one leaves them for another go; what a move or a deletion took away has gone with
  its row. **The active panel is the one the keyboard arrives in** (an
  `EventControllerFocus` on the list), not the one whose selection changed: a cursor moves
  in the other panel too, when its folder is read again. The other panel's cursor is drawn
  as a frame (`inactive`, set by the window), as in Total Commander.
- **A group is marked by its names** ([mark_group.rs](../../src/app/mark_group.rs)), as Total
  Commander's Num+ and Num− do it: a small dialog takes masks, the search's own
  (`search::parse_masks`, `*.txt; *.md`, without a wildcard a part of the name), or with
  its switch a regular expression — the `regex` crate, found anywhere in the name — and
  marks what fits, or takes the marks off it; the other rows keep theirs, and the cursor
  stays. Num* turns every mark over at once. What a pattern means is
  [name_pattern.rs](../../src/name_pattern.rs), a pure function; the panel's `count_group`,
  `mark_group` and `invert_marks` walk the rows ([marks.rs](../../src/file_panel/marks.rs)).
  - **The line under the field counts as it is typed**, from the rows in memory — no disk,
    and a list of ten thousand is a millisecond — or says in red what is wrong with the
    expression, in the crate's English: it has no translation. The button is greyed while
    it would do nothing.
  - **The switches are remembered**, bound to `mark-pattern-regex`,
    `mark-pattern-case-sensitive` and `mark-pattern-files-only`; the last pattern only for
    the session, selected, so typing replaces it. "Files only" holds for Num* too: the
    folders' marks are left as they are. ".." is never marked, and a hidden file not shown
    is not in the list to be marked.
  - **In Nautilus's way it is the selection** that the group joins or leaves, changed in
    one `set_selection` with a `GtkBitset` rather than a row at a time.
  - **It is offered in the main menu and in the folder's menu.** The keys are shown there,
    not bound (GTK writes them "KP +"): they are the window's key controller's. From the
    keyboard the folder's menu is ".."'s while nothing is marked — with marks the Menu key
    opens theirs — so the main menu is where they always are.
- **The context menu is split where the knowledge is.** The panel
  ([file_panel/context_menu.rs](../../src/file_panel/context_menu.rs)) works out what a right
  click, the Menu key or Shift+F10 is about and shows the menu; the window
  ([app/context_menu.rs](../../src/app/context_menu.rs)) decides what it offers, through a
  callback like "open in the other panel". Its items are `win.*` actions that act on the
  active panel's targets as the F-keys do — the panel the menu came from has just been
  made active — so the toolbar, the keys and the menu share one path. What it holds is
  `sections`, a pure function of what it is about (files, folders, inside an archive), so
  every case is a unit test; inside an archive the writing items are greyed, not hidden.
  "Open" asks first when it is about more than five files (`OPENED_AT_ONCE`): picked by a
  slip with three hundred pictures marked, it opened three hundred windows.
  A right click puts the cursor on its row: a marked row's menu is about all the marks, a
  row not marked is about itself alone and the marks stay for the next F5, empty space and
  ".." get the folder's menu. The Menu key and Shift+F10 open the menu of what F5 would
  take. What the menu is about is **pinned** in the panel while it is up (`menu_subject`,
  which `targets` answers first) and let go in an idle after the popover's `closed` — an
  item's action has run by then, the menu closing on its way. Four things here were
  measured, not assumed:
  - **The row under the pointer is found by its widgets**, since `GtkColumnView` has no
    "row at this point": up from the picked widget to the child of the `GtkListView` inside
    the view, which is the row, then across its cells to the name cell's widget, which the
    factory's `setup` tagged with its `ListItem` (`set_data`, under a private key). A click
    on a cell's padding finds the row too, and no private GTK type is named; a tree
    arranged otherwise reads as empty space — the folder's menu, not a wrong row.
  - **The menu opens on the release, not the press.** It takes the pointer as soon as it
    is up, so the release went to it and the row stayed `:active` — grey until clicked
    again (read back from its state flags). The click is claimed in the capture phase —
    on the release, so that the row's own gesture, which takes any button, is called off.
    It used to be claimed on the press, which left no press for a drag with the right
    button; moved past the threshold, the click now gives up by itself and the drag has
    it. A right click then a left click elsewhere leaves no row grey (checked on screen),
    and `test_a_right_click_with_the_mouse_opens_the_menu` clicks for real.
  - **One popover per panel, for the panel's life, with a new model each time.** One made
    per menu and unparented on close crashed GTK 4.14 with SIGSEGV in
    `gdk_surface_request_motion`: it opens under the pointer, the pointer was on its
    surface when that was destroyed, and the next frame asked the dead surface for motion
    (right click, Escape, Shift+Down). The breadcrumb and history menus open beside the
    pointer, and the same sequence leaves them alone.
  - **It hangs from the panel, not from the column view.** Parented to the column view it
    came out a section short, the last one cut off whatever it held; parented to the panel
    — a plain box — it is whole.

  "Open with" lists the desktop's default for the type first, then the rest that handle
  every selected type; its last item is the desktop's own chooser (`gtk::FileLauncher`
  with `always_ask`, i.e. the portal). The type is the one the column shows, a type learnt
  from the contents included, and a folder's is `inode/directory`.
- **A name is found by typing it in the list** ([quick_search.rs](../../src/file_panel/quick_search.rs)),
  as Total Commander's quick search does it: `GtkColumnView` has no type-ahead of its own,
  `GtkTreeView`'s interactive search having stayed behind with it. The first row whose name
  begins with what was typed, case aside — compared by `sort_key.folded`, the lower case
  of the *shown* name, so a title on Drive — then ↓ and ↑ to the next and the previous
  match, not wrapping round; Escape ends the search, Enter ends it and opens the row, any
  other key ends it and does what it does, and so do a click, the focus leaving the list
  and a navigation. Which row comes is `find`, a pure function. Four things decided:
  - **The row found gets the cursor**, so "type the name, press F5" copies it when nothing
    is marked. It used to be selected as well, when the operations took only the
    selection.
  - **What was typed shows in a field *under* the list** — a `GtkEntry` that takes neither
    the focus nor a click, red (`error`, and `INVALID` for AT-SPI) while nothing matches,
    the cursor staying put. Over the list it would cover the bottom row, which is exactly
    where a row scrolled to from below lands.
  - **The keyboard never leaves the list**, or the row found would lose its focus ring. The
    cost is that no input method takes part: a character is its key's own, as for `/` and
    `~`, so dead keys and IMEs compose nothing here. A key that only modifies — Shift on
    the way to a capital, a switch of layout halfway through a name — passes without ending
    the search: `gdk::KeyEvent::is_modifier`, and the ISO group keys by name, since how a
    backend flags those varies.
  - **The row the search is on is held as its `FileEntry`, not its position**: a list
    sorted by type is sorted again when the types learnt from the contents arrive, and
    that can happen mid-search.
- **Drag and drop is split as the context menu is**: the panel
  ([file_panel/dnd.rs](../../src/file_panel/dnd.rs)) decides where a drop goes and which action
  it takes, the window ([app/dnd.rs](../../src/app/dnd.rs)) carries it out — through
  `check_file_conflicts_and_copy` and `move_files_multiple` (or first the F5 dialog, with
  `drop-asks`, and the F6 one, with `drop-move-asks`), so a drop asks about conflicts,
  shows progress, is journalled and is undone by Ctrl+Z like F5 and F6. What it rests on:
  - **A `GdkFileList` of files that exist**, out and in. GTK offers it as `text/uri-list`
    and through the document portal; the receiver reads the files itself. File Roller gave
    drag-out up because a file to be extracted does not exist until the drop lands, and
    only X11's XDS told a source where that was — every row here is a file already, an
    archive's by its FUSE path. Out of an archive only a copy is offered. A file on a server
    goes as its `sftp://` file, as Nautilus hands it over: GIO applications read it, a
    browser does not.
  - **The action is the source's and the compositor's to narrow down**: Ctrl leaves only
    copying, Shift only moving — GTK does it on X11, Mutter on Wayland. With both left,
    `drop-action` decides: `copy` (Total Commander's) or `by-location` (Nautilus's: move
    within a disk). "Within a disk" asks no server (`same_place`): a gvfs mount goes by its
    directory (every gvfs mount shares one `st_dev`), a network or FUSE filesystem the system
    mounted by its mount point (`mounts::far_point`), and only two places on this machine's
    disks by their device — the folder's where a link to it leads, since that is where the
    files go. `drop_action` is pure.
  - **On Wayland a hover does not go by what the drop says is offered** (`offered_to_a_hover`).
    There that is all the source offers only until the first answer, and from then on what the
    compositor made of the answer, one action (`wl_data_offer.action`, seen with `WAYLAND_DEBUG`):
    the first place's action stayed for the rest of the drag. With `by-location`, a file led over
    its own disk and let go on another was moved there, and another program's was never moved, a
    copy being the answer while its drag is still being read. So a hover chooses from all the
    source has shown to offer, and the keys are left to the compositor, which puts them before the
    answer; the drop goes by what it came to. The answer is given again as soon as what the drag
    carries has been read: the pointer may be standing still by then. On X11 the source itself
    says what the keys leave, at every move, and that is what a hover goes by. The
    compositor's word is one round trip old: a file let go in the very moment of crossing onto
    another disk goes as it would have a moment before.
  - **Another program is told that its files were copied, whatever is done with them**
    (`answer_a_copy`). Told of a move, a source deletes what it gave — GTK's contract
    (`drag-end` with `delete_data`): whoever took the files has them by then. Here the move is
    only begun by then, and may wait for the F6 dialog's answer. Tried with a source that keeps
    to the contract, the file was gone from both places, and on X11 with the dialog up it went
    before anybody had said "Move". The files are moved by us, and nothing is left for the source to
    delete. It is said twice, since a source goes by the one or by the other (read in GTK 4.14.2
    and 4.20.1, tried on both displays): on Wayland by the answer, which GTK gives as the drop's
    handler returns — what the target's actions and the drag's have in common, so the target is
    left with the copy alone for that one drop; on X11 by the last status said while the drag was
    under way, and the answer is ignored. Our own drags delete nothing as they end, and are told
    what was done.
  - **Where**: a folder's row is that folder, ".." the parent, anything else the panel's
    folder — and a breadcrumb is its own folder (`crumb_drop_target`, the same decision and
    the same mark; checked on screen, as a breadcrumb's place cannot be measured as a
    row's). The target preloads the list, so a place it may not go — into itself, where the
    files already are, into an archive (`transfer_block_reason`s) — is refused while the
    drag hovers, with the no-drop cursor and no mark. **What the disk has to say of a place
    is asked once a drag, not at every move of the pointer** (`hover_facts`, kept for the
    drag by its `gdk::Drop`): whether it is where the files are or inside one of them
    takes round trips on a server, and the drag stood still — so it is asked off the main
    thread, the place taken for open until it answers; whether
    the place is on the files' disk is two `stat`s whatever their number, none of them of a
    far away place, and asked at once. Not later: the action a hover shows is the drop's — on
    Wayland the compositor settles it while the pointer moves — and a hover that showed a copy
    while the disk answered made a quick `by-location` drop copy what it should have moved. A
    drop let go
    before the answer goes on as if the place were open, and whoever carries it out looks at
    that off the main thread (`transfer_look` with `check_blocks`, or the dialog as it judges
    its path). It used to ask then and there, and a quick drop onto a server that had stopped
    answering froze the window. **What a drop and the F5 and F6 dialogs say of a file is its
    row's word** (`file_entry::Named`: the name, and whether it is a folder), with no question
    to the disk; of a file another program dropped it is not known, and the dialog says
    `Copy "…" to:` with neither "file" nor "folder".
  - **The marks are classes of our own** (`install_drop_css`): libadwaita draws nothing for
    `:drop(active)` on a list or a row, and GTK sets that flag on the column view itself.
    The list is outlined in its scrolled window, so the mark stays on screen; a folder's row
    and a breadcrumb are tinted and outlined. Outlines, because they are drawn over the contents.
  - **A drag starting on a marked row takes all the marks; on a row not marked, that row
    alone**, the marks left as they are — as its menu would be about. The cursor goes to
    the row, as the press would have put it. GTK scrolls the list itself while a drag is
    held at its edge (measured).
  - The dragged rows' names travel in a `thread_local!` from the drag's start to its end, so
    a copy dialog names them as the rows did (titles on Drive).
  - **The right button drags too, and the drop asks**: "Copy here", "Move here", "Cancel",
    the panel's context popover with a model of its own and a `dnd` action group, the move
    greyed out of an archive. Whether to ask is decided by the drag being *ours* and the
    right button's (`ASKING`), not by the actions the drop reports: over X11's XDND a source
    sends one suggested action at a time — a copy, with no key held — and asking never
    comes through (measured: the right-button drag simply copied). Another application's
    drag asks only when asking is all it offers.
