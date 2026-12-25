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

  **A server's folder is read on a thread of its own** (`thread_pool::spawn_for`, which asks
  `gfile::is_far`), and not on the pool with its Cancellable, as it was. The Cancellable helps
  only when somebody cancels: a panel that stood waiting for a silent share kept a thread of the
  pool for as long as it stood there, and one whose window was closed kept it for good — the
  reading held the panel, and the panel, never disposed of, called nothing off. With one processor
  there is one thread, and in the other window no folder was read any more, near or far. A thread
  begun for a listing opens a connection of its own to gvfs: 3.9 ms a listing against 2.6 on
  `localtest://`, which has no network behind it.

  **A window that closes calls off all that its panels wait for** (`FilePanel::let_go`, from the
  application's `window-removed`): the folder being read, the results of a search read again, the
  search itself, what a typed path is, the folder being completed. Not left to `dispose`, which
  does it too: a future that waits for a typed path or a mount holds the panel, and it is not
  disposed of while the wait lasts. **And a thread holds the panel weakly** (`SendWeakRef`).

  **So no operation is in it at all** — neither a copy, nor F8, nor an undo: each has a thread
  of its own (`thread_pool::spawn_own`), and so do the walks of unknown size outside the
  queue — a folder counted for its properties, the reading again of a search's results, the
  look at the items before F5 and F6, at the copies before they are undone: each is a call to
  its backend, and a server that stops answering held a thread of the pool for as long as it
  liked. A permanent
  deletion used to be a walk on the pool, with nothing on screen and no way to stop it. A
  paused operation parks its thread
  on a `Condvar` (`PauseGate` in [progress_dialog.rs](../../src/progress_dialog.rs)) for as long
  as the user likes, and several can be paused at once — on the pool that was safe only
  while the progress window was modal and one operation ran at a time. The worker parks
  only at `reporter.checkpoint()`, which every loop that used to ask `is_cancelled` now asks
  instead (between 1 MB blocks, between files, between checksums); it looks at the
  cancellation flag every 100 ms while parked, so Cancel still stops a paused copy at once.
- **A call that may never be answered can be let go** ([aside.rs](../../src/aside.rs)). Every
  function of [gfile.rs](../../src/gfile.rs) takes a `&Cancellable` — not an `Option`, so that
  leaving it out does not compile; a test that has no use for one has `gfile::never()`. It is
  the one that whoever waits for the answer cancels: the panel's read, the operation's, the
  dialog's (`Latest`, where every letter typed makes the last question of no use). With an
  `Option` there was always one more `None`: the MD5 pass, the links made from the menu, the
  fingerprint after a copy, each found after it held a thread or a Cancel for as long as a
  server liked.

  **And a `Cancellable` is not enough**, which the notes here used to say it was. Of gvfs's
  calls it ends those made over D-Bus — a query, a deletion, a rename. Cancelled in the middle
  of a read, a write or a close, the client asks the server to cancel and then waits for *that*
  answer with none; `next_file` never looks at the one it is given; and a system call on a
  folder the system mounted (NFS, sshfs, rclone) is ended by nothing. Measured with the
  daemon stopped by a signal: the read, the write and the close were waiting still two seconds
  after the cancellation. So where the path is far away (`gfile::is_far`: gvfs, a FUSE or a
  network filesystem by `/proc/self/mounts`) the call is made by a helper thread, one for each
  thread that calls (gvfs keeps a connection for each thread, and would open one a call), and
  let go a tenth of a second after the cancellation: the helper stays in the call, the next one
  gets a new helper. A local path is called directly. What it costs: some ten microseconds a
  call, against half a millisecond for the quickest of gvfs's; over a copy of small files, a
  tenth to three tenths of a millisecond a file. On this machine's own servers that is seen —
  3000 files of 2 KB onto `localtest://` took 2.5 s where they had taken 2.2, and back 3.4 s
  against 2.8 (a debug build, before and after) — and behind a network it is not.

  Rules that follow. **"No" is not "no answer"**: a query cancelled fails, and `gfile::exists`
  says no. What deletes by the answer, or reports by it, asks `gfile::absent` or looks at the
  error's kind — a move whose server had gone silent counted its source as deleted. **What
  comes out of a call that was let go is dealt with where it comes** (`aside::call_or`): a
  stream dropped by whoever is about would be closed there, waiting. **Whether a place is far is
  asked of no server** (`mounts::is_far`): the way is gone down from the root, a link on it
  followed, up to the first far mount point, so the main thread may ask; `statfs`, which it
  replaced, froze the window. `silent_server_probe` in
  [copy_manager.rs](../../src/copy_manager.rs) stops a real daemon in the middle of each kind of
  operation; `mounts::pretended` has a folder of this machine's taken for a far one in a unit
  test.
- **A server mounted inside an ordinary folder holds nothing up** ([in_turn.rs](../../src/in_turn.rs)).
  `~/work` through sshfs is an entry of the home folder, which is near, and was asked about as
  its neighbours are; so was what a link in it leads to. With the server gone that `stat` never
  came back: measured with an `rclone mount` stopped by a signal, there was no window in
  16 s, the first reading being the main thread's, and later each visit and each change in the
  folder kept a thread of the pool. Such entries are told by the mount table
  (`mounts::far_in`, and `far_point` for a link), and asked on a thread of their place's own,
  one a place, a question at a time; the panel waits 0.3 s, the search 2 s, and past that shows
  them by name, a link as a folder: Enter goes there, and that can be called off. What comes
  later goes into the rows (`FilePanel::take_answers`); read again meanwhile, a silent place is
  not waited for again, its rows stay as they last were (`keep_known`), and questions nobody
  wants any more are not put. A walk — a copy, a deletion, a folder counted — cannot go on
  without the answer, so `gfile::listing` makes that one call aside, until it is cancelled.
  The contents of a server's file are not read for its type through a link either, and completing
  a path asks nothing of a server at all (`names_in`): GIO's listing looked at every entry, on
  one of the ten threads it has for everything. To try it, serve a folder with rclone inside
  `unshare --user --map-root-user --mount`, where nobody else's session sees it, and stop it.
- **A directory that cannot be read says so.** `DirectoryListing::error` travels back with
  the entries and the panel raises a toast. An unreadable directory used to come back
  empty, which is exactly what an empty directory looks like. **One read only in part is
  one that could not be read**: a listing that fails halfway — the connection lost, a disk
  failing — is an error, "Could not read the whole folder", and nothing it read is shown
  (`remote_entries` and `read_local_entries` in
  [directory.rs](../../src/file_panel/directory.rs)). The error was
  passed over, and half the folder showed as the whole of it. What cannot be asked about
  though its name is known — a folder that may be listed and not entered, `r--` — is a row
  by its name and kind, its columns empty. An errored listing is also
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
  "Report" for "report" finds the file itself and is no clash — `gfile::one_entry`). There
  GLib refuses it as taken, and `rename(2)` answers that it is done and does nothing
  (measured on a tmpfs with `casefold`), so the file goes by way of another name
  (`gfile::respell`), back by Ctrl+Z too. That look is no promise:
  the backend's `Exists` decides, and since a question closes as it is answered, a refusal
  puts it up again with the text and the reason under it. F2 left as it came — compared
  before trimming — renames nothing; edited, the name is trimmed, as Nautilus trims it.
- **These D-Bus calls are the one kind of I/O that does not go to the thread pool.**
  `g_dbus_connection_call` is already asynchronous and driven by the main loop, so its
  callback is `FnOnce` without `Send` and arrives on the main thread — which is what lets
  it touch widgets directly, with no guard.
- **UI state**: `RefCell`/`Cell` fields on the `imp` struct
- **Thread safety**: `Arc<AtomicU64>`, `Arc<AtomicBool>` for copy progress across threads
- **File operations**: whatever is in the operations' list on a thread of its own (`thread_pool::spawn_own`); the short ones — a listing of a folder on this machine's disks, with the read's cancellable — in the shared pool (`thread_pool::spawn`). Results come back through `glib::idle_add_once()` — i.e. completion callbacks run on the main thread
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
  not there. So does another navigation (`Revert::of`): the panel goes back to the folder it
  last read, not to the one it had only set out for, whose path then stood over the old rows.
- **What only the main thread may touch goes through a thread as `thread_pool::Carried`.**
  Callbacks must be `Send`, and `gtk::Window` is not, nor is `FilePanel` — which goes as a weak
  reference where a server may keep the thread waiting, see above. glib's own `ThreadGuard`
  does it too, but **panics when it is dropped on another thread**, and two of them dropped
  together end the process, a panic within a panic: the thread that read a search's results
  again returned early once it was called off, and leaving the results at that moment took the
  application down. `Carried` goes home by itself when it is let go of, and `clippy.toml`
  refuses the bare guard.
- **A flag that says a thread is over is raised by `thread_pool::Over`**, as it is dropped: the
  last line of the work does not run after a panic, and the window that watched the flag waited
  for good.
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
  screen to explain the wait — an archive after the 200 ms, a small one being open in ten;
  a folder read again meanwhile leaves that spinner be (`is_waiting_for_mount`); and the spinner covers the **worker** half only — the model
  is built on the main thread, which is blocked and cannot repaint, so there is nothing to
  animate there. A read that is overtaken hides nothing, since the spinner belongs to the
  newer one; `finished_generation` next to `listing_generation` is what tells "still
  running" from "done".
- **Directory reads are asynchronous** ([directory.rs](../../src/file_panel/directory.rs)),
  except the very first one, and that only of a folder on this machine's disks:
  `AppWindow::new` grabs focus straight after it, and `grab_focus` on an empty list model
  leaves no focused row. **A home on a server is read as any other folder is**
  (`FilePanel::initialize`): it held the window up for as long as the server took, and with
  one that had gone silent none ever came. The window is up without a row, then, and what the
  first reading gives is given with it when it lands: the keyboard to the active panel's list,
  unless it is in a field or a menu by then (`take_keyboard_for_the_first_rows`), and ".."
  even if the reading failed. Until one has succeeded (`nothing_read`) a navigation that comes
  to nothing goes back to a folder with no rows to show, so that folder is read again. It is
  no cure for a home that says nothing at all: GTK reads its own settings there before any of
  this code runs. In the tests the server is a folder taken for one
  (`GRUSTYFM_TEST_SERVER`, a debug build's, `App(silent_home=True)`). `FileEntry` is a GObject
  and not `Send`, so the worker returns plain `EntryData` and the objects are built on
  the main thread. Reads finish in whatever order the disk gives them back, so each
  carries a generation number and a stale one is discarded — otherwise walking quickly
  through directories could leave the panel showing one the user had already left.
