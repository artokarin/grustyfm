# Threads and I/O

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

What runs where: the shared pool and threads of their own, asynchronous reads, D-Bus on the main loop, the spinner, and how results come back to the main thread.

- **Nothing blocking goes in the thread pool.** It is GLib's `GThreadPool`
  ([thread_pool.rs](../../src/thread_pool.rs); the `threadpool` crate before it had not changed
  since 2020), one of ours, sized to `available_parallelism()` and shared by directory
  reads and the other short tasks — so one task that waits
  without bound starves all of them, silently: no error, just listings that never
  start. Two used to. Launching a file parked a worker on `child.wait()` for the whole
  life of the editor ([open_with.rs](../../src/open_with.rs) now uses
  `gio::AppInfo::launch_default_for_uri_async` and `gio::Subprocess`, both reaped by
  GLib); and a listing over gvfs passed `Cancellable::NONE`, so a dead server held a
  thread for ever (the panel now keeps the read's `Cancellable` and cancels it when a
  newer read starts, which is also what makes the generation counter honest). The
  cancellable reaches **each entry's read**, through `gfile::listing`, and not only the
  first answer: gio-rs's own iterator over an enumerator asks `next_file` with none, and a
  folder of tens of thousands of entries left behind was read to its end. Where a
  synchronous call genuinely has no async form — `find_enclosing_mount` — it goes to
  `gio::spawn_blocking`, which is Gio's own pool and not ours.

  **So no operation is in it at all**: a copy, a move, the MD5 pass and a deletion past the
  wastebasket each have a thread of their own (`thread_pool::spawn_own`), and so do the walks
  of unknown size outside the queue — a folder counted for its properties, what is put back
  from the wastebasket, an undo item by item, the reading again of a search's results, the
  links made from the menu, the look at the items before F5 and F6: each is a call to its
  backend, and a server
  that stops answering held a thread of the pool for as long as it liked. A permanent
  deletion used to be a walk on the pool, with nothing on screen and no way to stop it. A
  paused operation parks its thread
  on a `Condvar` (`PauseGate` in [progress_dialog.rs](../../src/progress_dialog.rs)) for as long
  as the user likes, and several can be paused at once — on the pool that was safe only
  while the progress window was modal and one operation ran at a time. The worker parks
  only at `reporter.checkpoint()`, which every loop that used to ask `is_cancelled` now asks
  instead (between 1 MB blocks, between files, between checksums); it looks at the
  cancellation flag every 100 ms while parked, so Cancel still stops a paused copy at once.
- **Every call to GIO on a worker carries a cancellable**, the one that whoever waits for
  the answer cancels: the panel's read, the operation's, the dialog's. Three ways round it
  were in this code, each found after it held a thread or a Cancel for as long as a server
  liked:
  - **gio-rs's iterator over a `FileEnumerator`**, which asks `next_file` with none: a
    folder left was read to its end. Every listing goes through `gfile::listing`, and
    `clippy.toml` refuses `enumerate_children` anywhere else.
  - **`None` in an operation's reads**: the MD5 pass after a copy read both copies with
    none and looked at Cancel only between files, so Cancel waited for the end of a file of
    60 GB, and on an sftp that went quiet for ever. An operation's every call takes its
    `progress.cancellable`, and a loop over blocks asks `checkpoint` after each.
  - **A task without one in the shared pool**: the links made from the menu (now on a
    thread of their own) and the wastebasket's listing, which held a thread of the pool for
    every visit while gvfsd-trash did not answer (now with the panel's read's).

  Tests ask each with a cancellable cancelled before the call, which GIO answers at once,
  with gvfs or without it: `a_listing_through_gio_reads_the_folder_unless_called_off` and
  `a_wastebasket_called_off_comes_back_with_nothing` in
  [directory.rs](../../src/file_panel/directory.rs), `a_file_is_verified_unless_the_pass_is_called_off`
  in [checksum.rs](../../src/app/checksum.rs).
- **A directory that cannot be read says so.** `DirectoryListing::error` travels back with
  the entries and the panel raises a toast. An unreadable directory used to come back
  empty, which is exactly what an empty directory looks like. **One read only in part is
  one that could not be read**: a listing on a server that fails halfway — the connection
  lost — is an error, "Could not read the whole folder", and nothing it read is shown
  (`remote_entries` in [directory.rs](../../src/file_panel/directory.rs)). The error was
  passed over, and half the folder showed as the whole of it. An errored listing is also
  not applied, so the rows already on screen stay: `navigate_to` no longer gates on
  `exists()` and `is_dir()` — two `stat` calls that block the main loop on a hung mount,
  the very freeze the asynchronous read exists to avoid — and instead lets the read
  answer and puts the panel back where it was if the answer is no — **and the history of
  back and forward with it** (`Revert` in [mod.rs](../../src/file_panel/mod.rs)): a navigation
  keeps the history as it was, and a folder that would not open is left out of it, wherever
  it is. It used to stay, and the first Alt+← led to where the panel already stood; a
  folder gone that back or forward led to stayed a step there for ever.
- **F7 and F2 are asynchronous** (`make_directory_future`, `set_display_name_future` in
  [create_rename.rs](../../src/app/create_rename.rs)). They used to be `std::fs` calls on the UI
  thread, which on a server froze the window for a round trip. **The line under the name
  says why the answer is grey** as it is typed: no name, a slash, or a name the folder has
  (asked off the main thread 150 ms after the typing rests; on a disk blind to case, F2's
  "Report" for "report" finds the file itself and is no clash). That look is no promise:
  the backend's `Exists` decides, and since a question closes as it is answered, a refusal
  puts it up again with the text and the reason under it. F2 left as it came — compared
  before trimming — renames nothing; edited, the name is trimmed, as Nautilus trims it.
- **These D-Bus calls are the one kind of I/O that does not go to the thread pool.**
  `g_dbus_connection_call` is already asynchronous and driven by the main loop, so its
  callback is `FnOnce` without `Send` and arrives on the main thread — which is what lets
  it touch widgets directly, with no `ThreadGuard`.
- **UI state**: `RefCell`/`Cell` fields on the `imp` struct
- **Thread safety**: `Arc<AtomicU64>`, `Arc<AtomicBool>` for copy progress across threads
- **File operations**: a copy, a move, the MD5 pass and a deletion past the wastebasket on a thread of their own (`thread_pool::spawn_own`); the short ones — a listing, the wastebasket's included, with the read's cancellable — in the shared pool (`thread_pool::spawn`). Results come back through `glib::idle_add_once()` — i.e. completion callbacks run on the main thread
- **Panel refresh**: happens in those completion callbacks, when the folder's watch
  reports a change (see "The panel's folder is watched" in [navigation.md](navigation.md)), and by hand — never on a timer. By hand is each panel's
  button between the history's and the path, and Ctrl+R (Total Commander's, Double
  Commander's and Nautilus's: F5 is copying), as well as Enter on the path the panel
  stands at and a click on its own crumb; all of them are `FilePanel::refresh`, which over
  a search's results reads again the folders of what was found. On a server it is the only
  way to see what others changed: nothing there is watched. The button takes no focus, so
  the keyboard stays in the list. A refresh while a navigation is still being read — a slow
  server — calls that read off and takes over where it would go back to should the folder
  not open (`reading_reverts_to`); it used to leave the panel standing on a path that was
  not there. Callbacks must be `Send`, so non-`Send` state (`FilePanel`, `gtk::Window`) is passed through `glib::thread_guard::ThreadGuard` — which also **panics if dropped on another thread**, so every path that takes one must reach the main thread
- **Sequencing**: a move asks all its questions first, on the main thread, and then carries out the whole list on its operation's thread (`ask_about_moves`, `carry_out_moves` in `move_ops.rs`); there is no chain of completion callbacks any more
- **The panel says when it is working, after a delay** (`set_loading` and
  `show_loading_after_a_moment` in [mod.rs](../../src/file_panel/mod.rs)). A `GtkSpinner` sits in
  a `GtkOverlay` over the file list, so the old contents stay put underneath rather than
  being blanked — what was there is still true until the new listing arrives, and a panel
  that empties itself on every step flickers through a directory tree. The delay is the
  point: nearly every read is over in a millisecond, and a spinner that flashes for one
  frame is worse than none, so it only comes up if the read is still going after 200 ms.
  Two details that follow from where the time goes: mounting a server shows it **at once**,
  with no delay, because that is the case known to take seconds and nothing else is on
  screen to explain the wait; and the spinner covers the **worker** half only — the model
  is built on the main thread, which is blocked and cannot repaint, so there is nothing to
  animate there. A read that is overtaken hides nothing, since the spinner belongs to the
  newer one; `finished_generation` next to `listing_generation` is what tells "still
  running" from "done".
- **Directory reads are asynchronous** ([directory.rs](../../src/file_panel/directory.rs)),
  except the very first one: `AppWindow::new` grabs focus straight after it, and
  `grab_focus` on an empty list model leaves no focused row. `FileEntry` is a GObject
  and not `Send`, so the worker returns plain `EntryData` and the objects are built on
  the main thread. Reads finish in whatever order the disk gives them back, so each
  carries a generation number and a stale one is discarded — otherwise walking quickly
  through directories could leave the panel showing one the user had already left.
