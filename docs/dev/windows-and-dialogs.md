# Windows, dialogs and keys

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

The widgets and how they are built and taken down, the two kinds of dialog, the window kept as it was closed, the shortcuts window, and which key controller takes which key.

- **Widgets**: `AppWindow` and `FilePanel` are GObject subclasses of
  `Gtk.ApplicationWindow` and `Gtk.Box`; their trees live in
  [app_window.blp](../../src/app/app_window.blp) and
  [file_panel.blp](../../src/file_panel/file_panel.blp) and reach the code as
  `#[template_child]` fields on the `imp` struct. The window's template embeds the
  panels as `$GrustyFmFilePanel`, so `FilePanel::ensure_type()` must run in
  `class_init` before the template is parsed. Handlers capture the widget with
  `glib::clone!(#[weak] …)` — a strong capture would close a cycle through widgets
  the object itself owns. The state several handlers of one dialog share is an `Rc`
  (`Dialog` in [transfer_dialog.rs](../../src/app/transfer_dialog.rs)): one of them holds it,
  the others weakly, and it dies with the dialog — the handler of the dialog's answer, not of
  a field the state holds itself.
- **The application's actions (`app.…`) are installed once, at its startup**
  (`AppWindow::install_actions`), and look for the window as they are activated, the one last
  used (`AppWindow::last_used`). Each window used to install its own over the last one's: with
  the second window closed, "Preferences", "History", "About" and a toast's "Undo" did nothing
  in the first. What is one window's own is a `win.` action.
- **What asks is libadwaita's `AlertDialog`, and what shows is a window of its own.** Asking
  are the errors (`ui::error_dialog`), the confirmations, the conflict, and those with
  something to fill in: F2, F7, Num+, F5, F6, the links' and the connection to a server, their
  fields the question's extra child. Showing are the history, the viewer, the properties, the
  search, the checksums, an operation's window. F5, F6, the conflict and the connection were
  windows built by hand, with a title bar and small buttons in a corner, and looked like
  another program's beside F2 and F8; GTK's `AlertDialog` was one more kind, and went before
  them.

  **A question closes as it is answered; a form stays up while its answer is carried out**
  (`ui::form`): F5 has a server to mount and a folder to make before it knows whether it can
  start, and what was typed has to be there still when it cannot. libadwaita has `can-close`
  for it, alike in 1.5.0 and 1.9.1, by their sources: with it off a button gives its response
  and the dialog stays, to be taken down by `force_close` (`ui::close_form`). Escape and the
  window manager's X then only emit `close-attempt` — and so does a button, just before its
  response — so an attempt no response has followed by the time the main loop is idle is
  answered with the close response. Whatever holds paths is made 440 pixels wide
  (`ui::widen`): by itself a question is as wide as its buttons.

  What was met on the way. **An `AdwComboRow` given its list before `use-subtitle` shows no
  choice** until another is made: the preferences and F5's options had an empty line there.
  And 1.5 gives the keyboard to the first label that can be selected, a path in the conflict,
  not to a button, so the conflict names the button itself. **What is to have the keyboard is
  named before the dialog is shown** (`set_focus`): after, 1.5.0 asks after a widget which a
  dialog in a window of its own does not have, and every F2 on Ubuntu 24.04 wrote a
  `Gtk-CRITICAL` nobody saw until the GUI tests looked for one. So did every Tab past F5's
  folded options: a `GtkExpander` asks its child for the focus with the child in no window, so
  that one may take it only while unfolded.
- **Escape closes every window but the main one.** A question does it by itself, and so do
  GTK's and libadwaita's own windows — the shortcuts, the preferences, "About"; ours ask for
  it, `ui::close_on_escape`. Those that did not looked as if they had hung. The controller is
  on the window, in the bubble phase, so what has the keyboard comes first: a menu open there
  closes before the window. A `GtkSearchEntry` keeps Escape for its `stop-search`, which the
  history window connects to closing as well.
- **A dialog whose callback carries an operation must answer when it is closed.** It is
  dismissed by its buttons, by Escape *and* by the window manager's X. Where the callback is
  the only thing that continues the work, losing it loses the work in silence: closing the
  conflict dialog used to abandon the whole copy — nothing copied, no toast, not a line in the
  log.

  **libadwaita's question does not do it by itself.** Shown over a window that is no
  `AdwWindow` — the main one — it stands in a window of its own, and until 1.6.6 one closed
  there by Escape or by the window manager emitted neither `closed` nor `response` (Ubuntu
  24.04 has 1.5.0). Escape at "Undo the copy?" left the undo unfinished, and Ctrl+Z was
  refused until the application was started anew; a deletion past the wastebasket declined
  so never wrote to the journal what had gone into the wastebasket before it was asked. So
  every question is made by `ui::question`, which gives the close response itself when the
  dialog is gone with no answer, and `clippy.toml` refuses an `AlertDialog` made elsewhere.
  Nothing here listens to `closed`, and `force_close` is called only on one still shown:
  1.5.0 keeps a pointer to the window it had.

  **A modal dialog closes before its answer runs.** The answer may open the progress
  window, and a completed copy closes that at once. Shown while the previous modal was
  still up and closed before the compositor had mapped it, it left Mutter (GNOME,
  Wayland) dimming the main window for good with nothing on top — reproduced on a live
  session, and cured by the order alone. A question's button does so by itself; F5's form is
  closed before it starts the copy (`Dialog::start`). Xvfb and openbox do not show this.

  An operation's window asks what its X means while the operation goes on: stop it, go on
  in the background, or neither (`ask_before_closing` in
  [progress_dialog.rs](../../src/progress_dialog.rs)); it used to *be* the operation, its X a
  Cancel. The main window asks before it closes while operations are unfinished (see
  "File operations run in the background") — but for those begun less than half a second ago,
  which nothing shows yet: it waits for them, then closes, or asks when they take longer
  (`closing` in [operations_view.rs](../../src/app/operations_view.rs)). Closed right after F8, it
  asked about a deletion that was over the next moment, and stayed. What an operation ends in
  may be a question or a message of its own — no wastebasket here, not everything copied — and
  the window waits for its answer as well (`ui::modal_up`), then closes: it used to go together
  with the question, the file still there and nobody told. And the callback of a mount begun
  in the connect dialog captures the panel **strongly** (`connect_from` in
  [connect.rs](../../src/file_panel/connect.rs)): with `#[weak]`, closing the dialog mid-mount
  made every upgrade fail and `glib::clone!` skipped the body, navigation included, so the
  share mounted and the panel never went there.
- **GTK does not always move the focus off a widget that is removed.** It does, a frame
  later, where there is another to take it; in an open popover left with nothing focusable
  it stays on the button that is gone, and every key goes nowhere, Escape included. With
  4.14 it stayed so after the popover closed, too. The list of the operations was such a
  one: emptied, it closes (`View::rebuild` in
  [operations_view.rs](../../src/app/operations_view.rs)), and a focus on a widget that is
  not mapped counts as lost.
- **A menu closed gives the keyboard back to the list** (`ui::keyboard_back`): GTK leaves it
  on the button the menu hangs from, and the arrows went from button to button. The main
  menu's (F10, `primary` in the markup) and the operations' go to the active panel, a
  panel's own — servers, bookmarks, history, breadcrumbs — to that panel. A window or a dialog
  opened from the menu keeps what it has taken.
- **Signals in markup**: toolbar clicks are declared in `app_window.blp` as
  `clicked => $handle_copy() swapped` and resolved through
  `#[gtk::template_callbacks]` on the `AppWindow` wrapper, bound by
  `klass.bind_template_instance_callbacks()`. `swapped` is what makes `&self` the
  first argument; the macro takes only as many signal arguments as the method
  declares. A name that matches nothing is **fatal at startup** — GTK refuses to
  build the template (`No function named ...`), so every GUI test catches it. A name
  that matches the *wrong* handler is silent, which is why
  `test_toolbar_buttons_are_wired` clicks the buttons for real.
- **The window comes back as it was closed** ([window_state.rs](../../src/app/window_state.rs)),
  as the gtk-rs book does it: the close request writes `default_size()` — which GTK keeps
  as the size of the window *not* maximized, so a maximized one is restored to it — and
  `is_maximized()` into `window-width`, `window-height` and `window-maximized`, before the
  question about unfinished operations (a close that question holds off has saved for
  nothing, harmlessly); `AppWindow::new` sets them back before the window is shown, and
  the template sets no size. The shutdown calls `gio::Settings::sync`, or the write could
  still be on its way to dconf as the process ends. **The window cannot be narrower than
  its toolbar**, about 1142 pixels: a smaller width asked for comes out at that — measured,
  which is why the GUI tests use 1250, narrower than the X11 run's 1280-pixel screen, which
  openbox does not let a window pass. The **divider** is `panel-split`, the share of the
  width the left panel takes, so a window of another size divides in the same proportion;
  it can only be placed once the panes have a width, so a handler on `notify::max-position`
  — GtkPaned works that out at its first allocation — places it and disconnects, and from
  then on GTK keeps the proportion, both panels being resizable. With
  `remember-panel-split` off ("Display" in the preferences) the panels start even, and
  turning it off evens them at once; the share is written either way, so turning it on
  again brings back the last. Driven in the tests through the display
  (`App.resize_window`, `window_size`) and the title bar's "Развернуть" — **and waited for
  in the application too** (`app_window_size`, over AT-SPI): the display can know the new
  size first, and a close in between wrote the old one, one full X11 run in five or so.
- **Construction order**: `constructed()` only wires signals; anything needing
  `Application` or GSettings happens in `AppWindow::new` afterwards. Focus is grabbed
  **after** the panels are pointed at a directory — `grab_focus` on an empty list
  model leaves no focused row, which the arrow-key GUI test catches.
- **Disposal differs between the window and the panel.** `FilePanel` (a `GtkBox`) just
  calls `dispose_template()`. `AppWindow` must **unset `child` and `titlebar` first**:
  `gtk_widget_dispose_template()` unparents the template's widgets directly, but
  `GtkWindow` also keeps those two in private fields that `gtk_widget_unparent()` does
  not clear. Unparenting the child dropped its last reference, and the `GtkWindow`
  dispose that glib chains up to afterwards freed it a second time —
  `Gtk-CRITICAL: gtk_widget_unparent: assertion 'GTK_IS_WIDGET (widget)' failed` on
  every quit. Going through `set_child(None)`/`set_titlebar(None)` clears the private
  fields too. Reproduce with a real `WM_DELETE_WINDOW`: SIGTERM never runs dispose, so
  the GUI tests cannot see this class of bug at all.
- **The shortcuts window is GTK's, built when asked for and destroyed when closed**
  ([shortcuts.rs](../../src/app/shortcuts.rs)), behind an action of our own named as GTK's
  help overlay's is, `win.show-help-overlay`; while it is open, the action brings it
  forward. The accelerator (`<Control>question`) is set on the application, as GNOME
  applications do. It used to *be* the help overlay
  (`gtk_application_window_set_help_overlay()`), which keeps the window hidden between
  openings — and **no window may be kept hidden here**, because of a GTK 4.14 bug that
  crashes the application under any AT-SPI client, a screen reader as much as the GUI
  tests. The root's `GetChildAtIndex`, asked for an index past the windows shown, answers
  with the *last* window in GTK's list, shown or not, and a hidden one has no object path:
  SIGSEGV in `handle_accessible_method` (gtkatspiroot.c:316, `g_variant_new ("((so))",
  name, NULL)`). A client that counts two windows and asks for the second as the progress
  window closes itself does exactly that — after every copy. Found by three GUI tests
  failing on every run (a commit that had passed them failed them too), caught under gdb
  with Ubuntu's debuginfod, and confirmed by destroying the overlay: five crashes in five
  runs before, none after. GTK's `main` answers with an error instead; Ubuntu 24.04 has
  4.14.5. The "flaky" progress-window test was this all along.

  There used to be ~160 lines of hand-built boxes, frames and monospace labels here;
  `GtkShortcutsWindow` lays the groups out in columns, renders the accelerators through
  `GtkShortcutLabel` — `<Alt>Left` becomes "Alt + ←", with the key names in GTK's own
  translation — and brings its own search.
  Two things this depends on:
  - **GTK 4.14, hence the `v4_14` feature.** `gtk_shortcuts_window_add_section()` and
    its two companions did not exist before it; the only documented way to fill the
    window in was a `GtkBuilder` file, which no binding could do from code. Building
    the sections in Rust keeps the strings next to the `tr!` calls that already hold
    the same wording for the toolbar.
  - **`add_section`, never `set_child`.** The window keeps its pages in a stack of its
    own; `set_child` would replace the lot.
  - **One page, eighteen lines a column** (`max_height`; GTK's default is fifteen, and a
    group's title counts as a line). A group that does not fit starts the next column, and
    a third column is a second page. The groups are thirty-five lines: the file operations
    and the marks seventeen, the rest eighteen. At fifteen the general group already had a
    second page to itself, and with the marks' group GTK filled two pages in an order of
    its own, the navigation off the first; twenty made the window a thousand pixels high.
    So keys that belong together share a line: Ctrl+A and Ctrl+Shift+A, Num+, Num− and
    Num*, the sorting's two by two — with the marks' fourth line the sorting went to a
    second page — and Alt+← and Alt+→, which made room for Ctrl+R, and F10 with Ctrl+?.
    Num* on Ctrl+A's line widened the column of keys for both groups in it.
- **Five key controllers, not one**: the window's ([mod.rs](../../src/app/mod.rs), phase
  `Capture`, so it runs first) takes F2–F9, `Shift+F5`, `Shift+F6`, `Shift+F8` and
  `Ctrl+F3`–`Ctrl+F6` (sorting — matched ahead of the F-keys, which ignore modifiers, or
  Ctrl+F5 would copy), Delete and Shift+Delete (let through while typing: a text field's
  own), `Ctrl+H`,
  `Ctrl+L`/`Alt+D`, `Ctrl+Z`, `Ctrl+Shift+C` (let through while typing, like Ctrl+Z),
  `Alt+Enter`/`Ctrl+I`, `Ctrl+F`/`Alt+F7` (ahead of F7), Num+, Num− and Num* (let through
  while typing: the keypad's plus is a plus in a text field; the same keys elsewhere on
  the keyboard are the quick search's) and `Tab`; the quick search's
  ([quick_search.rs](../../src/file_panel/quick_search.rs), `Capture` on the list — the list
  view takes the arrows and Enter in the bubble phase, before a controller on the column
  view would see them) takes a character typed in the list, and while a search is on
  Backspace, ↑, ↓ and Escape; the marks' ([marks.rs](../../src/file_panel/marks.rs), `Capture`
  on the list too) takes Insert and Space (Space only while no name is being typed),
  Shift with the keys that move, Ctrl+A and Ctrl+Shift+A, and Ctrl with the keys that move
  — GTK's would move its focus without the cursor — and in Nautilus's way Insert alone; the
  panel's ([handlers.rs](../../src/file_panel/handlers.rs)) takes `Alt+←`/`Alt+→` for history,
  `/` or `~` typed in the list, which start a path (the quick search lets `/` through, and
  `~` too unless a name is under way), Escape that stops a search of the tree (after the
  quick search's, which ends the typing first), and the Menu key and Shift+F10 —
  there and not in the window's, since in the path entry Shift+F10 is the entry's own
  menu; the path entry's
  ([address.rs](../../src/file_panel/address.rs), `Capture` on the entry) takes Escape, and
  Tab, the arrows and Enter for the completion's list. The window's `match` ends in
  `Propagation::Proceed`, which is what lets the others' keys through it — and **Tab is
  let through while either path entry has the keyboard**: it completes there, and never
  switches panels from the middle of a path. A new hotkey goes into whichever owns the
  state it acts on.

  **A chord is matched with `ui::is_chord`, not by its keyval.** The keyval a controller
  hands over belongs to the layout in use, so with a Russian one active Ctrl+L arrives as
  Ctrl+Д and `gdk::Key::l` matches nothing. `gdk_key_event_matches` checks the physical key
  against every layout, as GTK's own shortcuts do. F-keys and Tab are the same on every
  layout and need none of this. `Ctrl+Shift+H` is in none of the three: it is the
  application's accelerator for `app.history`, which is also what puts it next to the item
  in the menu, and `is_chord(h, CONTROL)` lets it through, the match being exact —
  `test_ctrl_shift_h_opens_the_history_and_leaves_the_hidden_files_alone` holds it to that.

  **`Ctrl+Z` is *not* an accelerator, for the opposite reason**: it has to lose to a text
  field. An application accelerator is matched before the focused widget sees the key —
  measured: with `app.undo` bound to `<Control>z`, Ctrl+Z typed in the path entry undid the
  last file operation instead of the typing. So the window's controller takes it and lets
  it through while an `Editable` has the keyboard (`AppWindow::typing`), and the menu item
  only *shows* it, through the `accel` attribute in the markup.
