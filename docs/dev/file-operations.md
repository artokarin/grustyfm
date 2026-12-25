# File operations

*Part of the notes for working on GrustyFM; the index is in [CLAUDE.md](../../CLAUDE.md). Measured, not assumed, as everywhere there.*

Copying, moving, deleting, links and checksums: the plan, GIO underneath, how a file is written, replacing and merging, the operations in the background, F5 and F6.

- **Copy buffer**: 1 MB
- **One plan, one walk**: [copy_plan.rs](../../src/copy_plan.rs) walks the source tree once
  and produces a `CopyPlan` — directories (empty ones included), symbolic links and
  files, parents before their contents. That single list feeds the progress dialog, the
  executor and the MD5 pass. There used to be three walks with three different ideas of
  what counts, and the one that drove the copy held *files only*: empty directories and
  links were silently dropped while the operation reported success. Anything that needs
  to know what a copy will do asks the plan.
- **What an entry is, its folder's listing says** (`gfile::list_children`, each `Child` with
  its `Info`), and no walk asks about it again: on a server a question apiece was a round trip
  a file, where the listing is one for all of them. So the plan, the deletions, the count of
  what a move left; and files picked by the dozen in one far away folder are looked at in that
  folder's listing too (`gfile::Picked`, for the plan, a deletion and the look before a
  transfer). Measured on WebDAV 20 ms away, 150 files: the plan of a folder **3.4 s → 0.06 s**,
  of the files picked **6.7 s → 0.03 s**, a deletion **9.8 s → 6.5 s** — the rest of it is the
  deletions themselves. An entry the listing does not say enough of (`gfile::told`) is asked
  about by itself. **Still asked about one by one**, each for a reason: a source right before a
  move deletes it, and a file right before it is read; a folder right before a deletion walks
  into it, since a link put in its place would lead out of the tree; and whether a name is taken
  at the destination, which a listing cannot say — `Readme.txt` and `README.TXT` are one name on
  FAT and SMB, and on Google Drive a listing holds ids. **The two have to agree to the
  nanosecond**: a move deletes the original only while its size and date are the plan's.
  `listing_probe` in gfile.rs compares them field by field on whatever is mounted: the same on
  sftp, SMB, FTP, WebDAV, an archive, an rclone mount and here (gvfs 1.60). For a phone, a camera
  and Google Drive only gvfs's source was read: one function fills in both.
- **A folder with a path in the system is listed by its names** (`Named` in
  [gfile.rs](../../src/gfile.rs)): `readdir`, a thousand names at a time in the order of their
  inodes, and each asked about — what GIO's local enumerator does, except that it takes an error
  of `readdir` for the end of the folder, `g_dir_read_name` having no way to tell of one. On a
  failing disk, or with an NFS server gone meanwhile, a folder of twenty files was one of four,
  with no error: the copy ended well, and "Replace" deleted the old folder for it. 5 µs an entry
  where GIO's own takes 2.5. What gvfs has goes through its own enumerator, whose errors do
  arrive. **And what may not be looked at is an error** (`gfile::refused`): in a folder that may
  be listed and not entered (`r--`) GIO answers with a name of no kind, which a copy took for a
  Google document and left out, and the count of a folder and the change of permissions passed
  over in silence.
- **No walk over a tree is a call for each folder**: the plan's (`add_to_plan`), the one
  deletions share (`gfile::contents_first`, behind `delete_tree` and Shift+F8), the folder's
  size, the permissions given to contents and the count of what a move left are loops over
  a stack of their own, in the order the recursion had. A tree some thousands of folders
  deep overflowed the thread's stack, which aborts the application. The tests walk fifteen
  hundred levels on a thread of 256 KB (`utils::deep`), deleting among them. Not through
  `g_file_delete`: gvfs's metadata module, which GIO calls on every deletion, recurses over the
  path's parts itself (some 200 bytes a part, more than 256 KB there) and answers over the
  bus — sixteen seconds for those fifteen hundred.
- **Every file operation goes through GIO** ([gfile.rs](../../src/gfile.rs)): the plan's walk,
  copying, moving, F2, F7, F8, F3 and the MD5 pass. Paths stay `PathBuf`s, and
  `gio::File::for_path` decides where each call goes — a `GLocalFile` for a local path, a
  `GDaemonFile` (`sftp://…`, `mtp://…`) for one under `$XDG_RUNTIME_DIR/gvfs`, which talks to
  the backend directly. So there is **one** code path and no "local or remote" branch above
  that module. (Listing a directory is the exception on purpose: gvfs is listed through
  GIO already, and local listing stays on `std::fs`, see below.)

  Going through the FUSE mount instead was wrong per backend, measured on a phone with gvfs
  1.54.4 — and read in its sources:
  - **mtp**: a FUSE `rename` is `g_file_move` in gvfsd-fuse, which libmtp refuses within one
    folder ("could not move object", EIO), so every copy that wrote aside and renamed into
    place failed. `g_file_set_display_name` renames the same file in 0.08 s.
  - **gphoto2**: a FUSE `write` only `memcpy`s into the daemon's memory (the whole file);
    the upload happened in the `rename`, which then downloaded the file and uploaded it
    again — 1.4 s for 20 MB against 0.66 s for `g_file_copy`.
  - gvfsd-fuse implements neither `fsync` nor `flush`, and a file reaches its backend's
    `close` only on FUSE `RELEASE`, which the kernel sends after `close(2)` has returned.
  - `st_dev` is one number for every gvfs mount (they share a FUSE filesystem), so a share
    and a phone looked like one volume. `gfile::same_filesystem` compares `id::filesystem`
    instead: `l<dev>` locally, the mount (`sftp:host=…`) on gvfs.

  What the engine does on that phone now, 8 MB through `execute_copy_plan` and the rest of
  `gfile` (`gvfs_probe`, see "Checking a real device" in [remote-and-archives.md](remote-and-archives.md)): **mtp** — copy 2.9 s cold and 0.32 s warm, rename
  0.06 s, move into a subfolder 0.23 s natively, recursive delete 0.21 s. **gphoto2** —
  copy 0.48 s, rename 0.32 s (the backend downloads and re-uploads, its own doing), delete
  0.52 s, and a move into a subfolder answered `NotSupported`, which is exactly what
  `falls_back_to_copying` is for.

  Rules that follow. **A rename within a folder is `set_display_name`** (`gfile::rename_to`
  for our own aside names, F2, `Displaced`), never a move. **A cancellation reaches
  GIO**: the reporter carries a `gio::Cancellable`, cancelled by Cancel and by the window's
  X, so a call stuck in a backend is interrupted too — or let go, where the backend does not
  listen (see "A call that may never be answered" in [Threads and I/O](threads-and-io.md));
  `FmError::io` turns GIO's `Cancelled`
  into `FmError::Cancelled`. It does, and not `io_ctx` alone: a copy stopped in the very call
  that makes a file, whose error is looked at before it is wrapped, said that it had failed. `gfile::to_io` must **not** map it to `ErrorKind::Interrupted` —
  `read_full` retries that as EINTR, and a cancelled copy then never stopped (it hung a unit
  test before it could hang the app). Unit tests run with no session bus (`env -u
  DBUS_SESSION_BUS_ADDRESS cargo test`): GIO needs none for local files.
- **Every entry is classified without following links**, top-level selections included
  (`gfile::query(path, false, …)`). `is_dir()`/`is_file()` resolve the link, which is why a
  link the user picked directly ignored the chosen `SymlinkMode` and was copied as a plain
  file.
- **What replaces a file is written beside it**, under a name of its own, and goes to its place
  once it is whole (`Destination` and `put_in_place` in
  [copy_manager.rs](../../src/copy_manager.rs)): a cancelled or failed copy leaves the previous
  version as it was, and a link there is replaced rather than written through. **Right before
  that the place is looked at again**, by the answer (`Info::still`): the copy of a big file takes
  minutes, and what was saved to the old one meanwhile stays, and is said. On this machine the
  last step is a sync and one `rename(2)`; so it is in an administrator's place, where a file of
  the system's is not to be missing for a moment. On a server the old one is renamed aside, the
  new one to its name, and the old one deleted — renames within one folder, which every backend
  does.
  `g_file_replace` was the way of it on this machine, and would not do: it puts the new file over
  whatever is there as it is closed, with no question and no word (measured), and refuses a file
  that may not itself be written to — read-only, somebody else's, a program that is running —
  though a name is its folder's to give. Nothing was lost with it: with `REPLACE_DESTINATION`,
  which a link in the place needs, it keeps neither the group nor the attributes of the old file
  (measured, GLib 2.88).
  **On a server there is no giving a file up**: gvfsd takes the client's going for the end of
  the file and completes the replacement with what had come, whatever was done about the stream
  (`g_vfs_channel_connection_closed` in `gvfschannel.c`; measured on `localtest://`, and every
  backend's `close_write` is alike). "Replace" there, stopped halfway, left a piece of the new
  file and nothing of the old one.
  A **new** file is written under its own name from the first byte, so `Destination`'s `Drop`
  deletes it on every way out but success — **and only a file made with `g_file_create` counts as
  new**. It used to be `!exists()`, and a look that failed — a server timing out, a `stat`
  refused — made the file there "new": written over, then deleted when the copy failed. Which of
  the two a file is written with is the answer's to say, not a look's: see "Nothing is written
  over unless the user answered about it" below.
  **Google Drive and OneDrive are the exception**
  (`remote::keeps_versions`): a file put in another's place there is another file, and the links
  people have to it go nowhere; so it is written over, and a copy that stops says that the
  version before is in the drive's own history. A stream given up on a server is closed
  *normally*, and the file deleted after: a camera and WebDAV take the whole file up on `close`,
  and a deletion sent before that would come first. The file is 0600
  until complete; its permissions are set after `close`, not fatally. Directory modes come
  last, deepest first: a `0555` directory applied on the way down would refuse its own
  contents. Every file once went through a temporary one of our own and a `rename` into place,
  over FUSE, which is a *move* there — the mtp failure above.

  **The permissions are `cp`'s for a copy and `mv`'s for a move** (`modes::carried`, told
  which by `Carry`). A copy — F5, Shift+F5, a drop — takes the source's reading, writing
  and running less the umask, and never set-user-id, set-group-id or sticky: they were
  carried over, so a program of the user's copied into an administrator's place ran as
  root, and a user whose umask keeps their files to themselves got copies anyone could
  read (`gio copy` keeps all of it — measured, 4755 stays 4755 — `cp` gives 755). A move
  that copies (`execute_copy_part`) keeps the permissions as they were, the special bits
  only while the copy has the source's owner and group — asked of the copy only where a
  source has them; `mv` and `cp -p` drop them where they cannot keep the owner, and a copy
  here is the owner's who makes it, root's in an administrator's place. A source whose
  place keeps no permissions (a phone, WebDAV) gives a new file's and a new folder's,
  `0666` and `0777` less the umask; such a copy used to stay at its 0600. **Only a folder
  the copy made is given permissions** (`make_directory` says whether it made it): one
  merged into keeps its own, as `cp` and Nautilus leave it — a folder of 0700 merged with
  one of 0755 used to be opened to everyone. And a folder a copy makes keeps the
  set-group-id bit the kernel gave it inside a folder that has one, so that a group's
  shared folder stays one; a `chmod` to the source's permissions took it away. The umask is
  read once from `/proc/self/status` (`modes::umask`): `umask(2)` tells it only by setting
  it, under every other thread's feet.
- **A copy has its source's extended attributes, and a move its access lists too**
  ([attributes.rs](../../src/attributes.rs)): `user.*` — where a download came from, tags — as
  Nautilus's copy has them, and `system.posix_acl_*` as `mv` keeps them; a copy's permissions are
  its maker's own, and a list is a part of them. A move to another disk used to lose both for
  good. By the system's calls, `getxattr` and the like: GIO gives no lists. Given before the
  permissions — an attribute of a file closed to writing is refused — and the lists after the
  rest for the same reason. A folder's with its permissions. A disk that keeps none (FAT) is no
  error, and only the log says of it, as of permissions.
- **A copy has its source's date** (`Dates` in [copy_manager.rs](../../src/copy_manager.rs)):
  files, folders and links, F5's as F6's, as `mv` and Nautilus leave them. It had the day
  of the copy, and two things went wrong. A folder a week old, copied to a stick today, was
  newer than yesterday's work, and merged into it with "Replace older" it replaced that with
  the contents of a week ago; and a move to another disk, which deletes the originals, lost
  the dates for good.
  - A file's is looked at **before it is read**: written to while it is copied, it leaves a
    copy of the earlier date, which does not pass for the later contents.
  - A folder's is given with its permissions, once everything is in it, deepest first
    (`finish_directories`), and only to folders the copy made: one merged into was changed
    now.
  - **A link's goes past GIO**, through `utimensat` (`gfile::set_link_modified`): GIO sets the
    time of the file the link points at, `NOFOLLOW_SYMLINKS` or not (measured, GLib 2.88).
    So links on a server keep the day of the copy.
  - **A move over a file dates the copy last**, once `remove_moved_items` has seen the source
    unchanged and before it deletes it (`Places::undated`). One file open by two ways, a share
    under `/mnt` and through gvfs, is not known for one by `same_file`; moved onto itself, it
    is told only by its own date, which writing the copy changed. Dated at once, it would
    look untouched, and be deleted. A file made where nothing was cannot be its source.
  - Not everywhere: sftp keeps whole seconds, which is why a merge compares no more than
    those; **WebDAV through gvfs sets none** (both measured with `gvfs_probe` against
    `rclone serve`). What is copied there has the day of the copy, and merged back with
    "Replace older" goes over later work still. FAT keeps every second second: a folder
    merged into its copy there again may find some files a second newer.
- **The window names the call the copy is stuck in** (`Wait` in
  [progress_dialog.rs](../../src/progress_dialog.rs)). `copy_file_buffered` announces each
  `read`, `write` and `close` — and, written past the cache, the `fsync` before the
  `close` — and the speed line shows "Writing cached data to the disk... 0:12" once one has
  blocked for over a second. A `write` that blocks mid-copy is the kernel throttling once
  its dirty-page limit is reached; `close` is announced because on gphoto2 it is the whole
  upload.

  **Through the cache a copy waits for no disk**, as `cp` and Nautilus wait for none: it is
  done once the kernel holds its data, and ejecting a stick waits for the rest. There used
  to be an `fsync` at the end of every file, and a thousand small files onto a stick took
  many times as long as `cp`'s (on this machine's NVMe, a thousand files of 4 KB: 0.01 s
  without, 1.19 s with — on a stick each one writes the FAT besides). A file replaced is safe
  all the same: what was written beside it is synced before it takes the old one's place
  (`Destination::close`), and a move across disks removes its source as `mv` does. **Done
  meaning on the disk is the copy dialog's "Write directly to the disk"**, below, which keeps
  the `fsync` at the end of every file
  (`Destination::waits_for_the_disk`).
- **"Write directly to the disk" in the copy dialog is `O_DIRECT`** (`WriteMode` in
  [copy_manager.rs](../../src/copy_manager.rs)), not a periodic `fsync`: the cache is left alone
  rather than flushed on a timer. It is set with `fcntl` on the descriptor under the GIO
  stream (`FileDescriptorBased`), so it applies to **local** destinations only — a gvfs
  stream has no descriptor. The buffer is aligned to 4096 (`AlignedBuffer`) and every block
  is read in full (`read_full`), because an unaligned write under `O_DIRECT` is refused with
  `EINVAL` and a network source returns short reads mid-file; the last, short block of a
  file is written after `fcntl` clears the flag. Where the filesystem refuses it (tmpfs
  before Linux 6.6) each block is followed by an `fdatasync` — `O_DSYNC` cannot be turned
  on through `fcntl`. Slower, still honest (exFAT stick, measured: 44.8 MB/s direct,
  30.6 MB/s dsync). That fallback is **not** exercised by anything here: ext4, exFAT and a
  7.0 kernel's tmpfs all accept `O_DIRECT`. A move that copies writes as the F6 dialog
  says (`start_moving`'s `write_mode`); one that asks nothing, through the cache.

  **On FUSE tools other than gvfs the switch reaches only as far as the daemon**, measured
  on a local-backend `rclone mount` with the user's own flags
  (`--vfs-cache-mode=full --write-back-cache`): cached writes pile up in the kernel, and the
  copy is done before they have reached rclone; direct writes skip that and run at the speed
  of rclone's cache directory (2.6 GB/s on the test machine). Either way the copy ends with the
  data in rclone's local VFS cache, and the upload starts only after close,
  `--vfs-write-back` (5 s) later. Nothing in a `write`/`fsync` can see it. For GIO an rclone
  mount is an ordinary local path.

  **On gvfs the switch is greyed out** (`remote::writes_bypass_the_cache_anyway`) — servers,
  and mtp, afc and gphoto2 devices: there is no page cache between us and the backend, and
  no descriptor to set a flag on. What the backend does with the data is its own affair:
  sftp, mtp and afc write through per call, gphoto2 buffers the whole file and uploads it on
  `close`.
- **Replacing a folder moves it aside, it does not delete it** (`Displaced`). The
  copy that follows can still be cancelled, and deleting first would leave neither the
  old folder nor a complete new one. `Drop` puts it back; only success removes it. Both
  renames stay in the folder (`gfile::rename_to`), which is what makes this work on a phone.
  A rename aside that says it failed is believed only once the disk agrees: a folder gone
  from its place and found under the aside name is put back, and with the
  folder still in its place nothing is touched (`Displaced::take_with`).

  **One at a time, each when its turn comes** (`Execution::one_of_the_top`): moved aside, the
  new one copied and given its permissions and dates, the old one deleted, and on to the
  next. A copy stopped on the third of five leaves two new ones, puts the third back and has
  not touched the rest. All of them used to go aside at the start and all come back at a stop,
  and whatever had come to their places by then — for as long as the whole copy ran — was
  deleted as an unfinished copy. A folder put back is no part of what the copy did
  (`Places::done`), or Ctrl+Z would stop on it.

  **Putting back is two renames before any deletion**: what the stopped copy made goes out of
  the way under a name of ours, the old folder back, and only then is the unfinished copy
  deleted — deleted first, as it used to be, it held the old folder hidden for as long as that
  took. **And it deletes only what the copy made** (`delete_made`, by the list of it): another
  program's file in the unfinished folder stays, beside the old folder under that name, and is
  said. What stands in the place and was not made by the copy at all is left where it is, with
  the old folder beside it — and so after a move, always: a move on one
  filesystem goes whole or not at all (`NO_FALLBACK_FOR_MOVE`), so what is there is somebody
  else's, or the source itself. It used to be deleted as an
  unfinished copy. **A move that says it failed is believed only once the disk agrees**
  (`rename_over`): with the source gone and something in a place that was empty before —
  free, or its folder taken aside — the move happened, and is done with as one, journal
  and all; a backend that moved and answered with an error had the moved folder deleted
  and the old one put back over it, and the source was gone. A file over a file is not
  judged so: the file there before is no sign.
  **Clearing up goes on for as long as it is answered, and no longer** (`Cleanup`,
  `aside::Patience`). It comes after the cancellation, so it cannot go by the operation's
  `Cancellable`; it went by none, and a server gone silent kept a cancelled operation for ever,
  with its disks, the machine awake and the window open. On a far away place it is given up when
  nothing has answered for ten seconds; every answer counts them anew, so a long clearing up on
  a slow stick is never cut short, and a disk of this machine is waited for as it always was.
  **After that nothing more is touched there**, the server answering again or not: an hour later
  the file of that name may be another copy, made anew. The unfinished file, the folder still
  aside, the source of a move are said by name, "the server or the disk does not answer". A
  request the server has already is its own: waking up, it may still carry it out.
  What could not be put back or deleted goes into `left_aside` (`CopyOutcome`, `MoveRun`)
  and is said, with the name it is under: a toast after an operation that went through, and
  otherwise the operation fails with it for its reason. It used to go to the log alone.
  "Merge" and "Replace" are separate answers in the conflict dialog, and **both are
  offered for a move as well as for a copy**. How one move is carried out is a pure
  function over a snapshot of the disk (`choose_move_mechanism` in
  [move_ops.rs](../../src/app/move_ops.rs)), so the whole table is a unit test:
  - nothing at the destination, or a file over a file, on one filesystem → a native move
    (`gfile::move_to`, `g_file_move` with `NO_FALLBACK_FOR_MOVE`);
  - **replacing** a folder on one filesystem → `copy_manager::rename_over`, which
    displaces the old one first, because a move refuses a destination directory that
    is not empty. That refusal used to surface as "Nothing was moved" and no reason;
  - **merging**, anywhere, and anything across filesystems → the copy engine, then
    `remove_moved_items`.

  A native move the backend refuses falls back to the copy engine
  (`falls_back_to_copying`): on `NotSupported` anywhere, and on a plain `Failed` off the
  local disk — that is how libmtp says it cannot move an object. `rename_over` has put back
  whatever it displaced by then, so the copy starts from the state the move found — and
  where it could not, the old folder left beside what stands in its place, there is no copy:
  it would replace that, and delete it after.

  So merging a folder on one filesystem is **not instant**: a move can replace a
  directory but it cannot pour into one. It costs a full read and write, shows a progress
  dialog, and loses what a move keeps for free — ownership is not carried over, hard links
  become separate files, sparse files are filled in, and the operation can fail or be
  cancelled halfway. Replacing stays instant and keeps all of it. Avoiding this
  would take a recursive per-entry move walk, which is a second engine with its own
  conflict policy, progress and undo.

  Mismatched kinds — a folder onto a file or a link, a file onto a folder — are refused
  before the question is asked, **for a copy as for a move** (`KindClash` in
  [copy_ops.rs](../../src/app/copy_ops.rs)), with a sentence that names a way out, all of them
  in one window when the walk is over. A move answers ENOTDIR and EISDIR there, and
  neither answer in the dialog describes anything that could happen; a copy did worse: its
  dialog called the folder a file, and "Replace" moved the whole folder aside and deleted
  it once the one file had arrived. The engine holds to it too: only a folder that the plan
  puts a folder in place of is ever displaced (`Places::way`). **"Replace all" answers for
  one kind**, the one it was pressed on — "Replace all files", "Replace all folders"
  (`ReplaceAll`): pressed on a file, it used to take later folders away with no question.
  **A folder that holds what is to take its place is not offered for replacing**
  (`Looked::holds_a_source`), nor swept up by "Replace all": `project/project` going a level up
  would be moved aside with the outer one, and it always ended in "No such file or
  directory". The dialog says why, and "Merge" is there.
- **A move never rolls back the copy.** If the source cannot be removed after a
  successful copy, the copy stays and the user is told. Deleting a tree is not atomic —
  it can empty a directory and still fail to unlink it — so deleting the destination on
  that path destroyed the last surviving copy of the data. The decision is a free
  function (`remove_moved_items`) precisely so the awkward cases are unit tests. **It
  takes away only what the copy took**: each file and link of the plan while it is still
  what the plan found (size and time; a link leading where it did), then each folder of the plan,
  deepest first, once empty — and while it is a folder: a file put in the place of an empty one
  went for it. It used to delete the whole source tree — with it what a
  merge kept, what changed or turned up while the copy ran, and the special files and
  online documents the plan leaves out, none of which existed anywhere else. What stays is
  counted and said in a toast; the move counts as done.
  - **And only while the copy of it is there as the copy left it** (`Copies`, below). By the end of
    a big folder its first files may be hours old, and one deleted at the destination since, or
    written over, went from the source too and was nowhere. Such an original stays, with a folder's
    all that is under it, and is named (`Clash::Gone`).
  - **What is said is what is so** (`Removal`, `LeftBehind`). "Both copies are still on disk" was
    said of a source that had been emptied, its folder alone refusing to go. There are three
    messages: nothing went; a part did, and that is only in the copy; the files all did, and a
    folder is left. Where anything went, it is a move in the journal, with an undo that moves back;
    where nothing did, it is a copy (`MoveOutcome::Copied`), undone as one.
- **What a copy made is known by how it was left, not by its path** ([traces.rs](../../src/traces.rs)).
  By the path alone, whatever stood there by then was taken for the copy's own, in three places: a
  file put under the name of a half-written one was deleted for it when the copy was stopped; what
  another program had put into the new folder went with it at Ctrl+Z; and F6 took an original away
  though its copy was gone.
  - **On this machine's disks** each thing is looked at once it is done with (`Trace::Seen`): one
    `statx`, a tenth of what `g_file_query_info` takes. The file being written is held on to by an
    `O_PATH` descriptor (`Data`), so its number is nobody else's meanwhile, and it does not count as
    open, which would put off what is done on closing.
  - **On a server** a look at each would be a round trip more a file, so a file is known by how
    much of it was sent, and a folder by being one. Not by its date: an rclone mount says that it
    has set one and shows another later, and every copy there would pass for somebody else's. So F6
    to a server does not notice a copy replaced meanwhile by a file of the same size. Its copies are
    asked about a folder at a time, by listings, as a deletion does it.
  - **The print undoing goes by is of the copy's own things alone** (`fingerprint::of_left`). It was
    taken of all that was in the folder as the copy ended, so what others had put there by then
    counted as unchanged, and was deleted. Without it the folder is another from the start, and
    undoing leaves it and says so.
  - Whole, and not at its place any more: the bytes are taken back from the counters, and the end
    names it.
- **A copy loses its undoing to what a later operation puts in its place** (`Item::taken_by` in
  [journal.rs](../../src/journal.rs)), above it or in it. F5, then F6 of the same folder over the
  copy, gives a tree the same to the last date, print and all: Ctrl+Z on the F5 deleted the only one
  there was. The numbers of such operations are kept with the item, in the file too, and go once
  that one is undone, all of it. A new folder and a link take no place: neither is ever all there is
  of anything. So with what was put back from the wastebasket.
- **What a move stopped or broken off halfway has copied stays, and is said**
  (`MoveTally::parts`, `report_copies`): the source is whole, since nothing goes from it before
  its copy is, and gigabytes of a folder may be at the destination. It used to stay in
  silence, and Ctrl+Z went on to the operation before. The part is journalled as a copy of its
  own, after the move's entry, with the likeness undoing goes by: a toast offers "Undo", and
  Ctrl+Z takes the part away first and moves the rest back after. A folder that was being
  replaced is put back and leaves no part. An item copied whole is journalled so only while
  nothing of its source has gone: otherwise the copy is all there is of that.
- **Nothing inside a tree is deleted through a link** ([within.rs](../../src/within.rs)). A
  deletion walks the tree first and then goes down the list, by path, and minutes may pass
  between the two: whoever may write into a folder of it could put a link in the place of a
  folder inside meanwhile, and what the link leads to was deleted — in an administrator's place
  by root. On what the system has mounted the way down now goes by open folders (`openat` with
  `O_NOFOLLOW`, `unlinkat`), as `rm -rf` goes: at most 32 open at once, whatever the depth. The
  folder the tree is in is open from before the walk; with items in several, as a search finds
  them, one is open at a time and the others are known again by their inodes. (Not all by the
  inodes: FAT gives a folder a new one once the kernel has let go of it.) So do deleting for
  good, clearing away a replaced folder and an unfinished copy, taking the source away after a
  move, and the permissions given to a folder's contents (`fchmodat`). **gvfs has no open folder
  to give**: on a server and in `admin://` every folder on the way is asked whether it is one
  before what is in it goes — in `admin://` before each entry, on a server once a second. What
  is left there is the moment between the answer and the call; closing that takes the backend.
  It is faster too, 20 000 files on a tmpfs in 0.3 s for 8 s: `g_file_delete` has gvfs look for
  its metadata of every file, and here it is told once, of the whole tree.
- **What is deleted is the thing that was asked about, and not what is at its path by then**
  (`deletion::Asked`, `Within::delete`). A question may stand open for an hour, and a folder that
  had come in the place of the file it was about went whole for that file. The things are looked at
  as the question comes up, beside it (`Looking` in
  [delete_ops.rs](../../src/app/delete_ops.rs)): the question waits for no server, and only an
  answer that comes before the server's does. That goes with the answer; the walk begins only at it,
  and each entry of a tree goes only while it is what the walk saw, looked at in its open folder
  right before.
  - **By when it was made** (`Info::is`, `time::created`): ext4 gives a new file the number of the
    one just deleted, so the number would not do. Written to since, a thing is still the same — a
    log grows while its deletion is asked about — and so is a folder filled or emptied. What is to be
    unchanged too, to be replaced or taken away by F6, goes by `Info::still`.
  - **Most servers do not say when a thing was made.** There a file is the same if it is no shorter
    and no older than it was, a link if nothing about it is different, and a folder if it is a
    folder. So a longer and newer file saved in the place of another on a server is taken for it.
  - On a server a folder is listed anew once the deletion comes to it, instead of asking about each
    file (`Within::by_listings`): a round trip a folder. In `admin://` each entry is asked about. In
    both the moment between the answer and the call is left, as for a link above.
  - A copy that an undo takes away was looked at to its last file, and is looked at so again after
    the walk: of it only what nobody has written to goes (`Info::is_unchanged`).
  - Undoing a hard link asks the count of the file's names as well: a link to it in the place of the
    original read as the original, and the last name of the data went.
- **What is mounted inside a folder stays when the folder is deleted, or moved by copying**
  (`mounts::inside`). A server mounted in a project's folder was emptied with it; and F8 took such a
  folder to the wastebasket disk and all, which emptying the wastebasket would then have gone into.
  Now the question names the disk and says that it stays, and its answer is "Delete everything but
  the disk": the folder goes in pieces, all there is in it but the disk and the folders on the way to
  it (`deletion::in_pieces`). F6 onto another disk, or merging, asks the same first; within a disk a
  folder takes along what is mounted in it, and nothing is asked. A thing that is a mount point
  itself is not deleted nor moved at all.
  - One mounted since the question is known to nobody, and the item is left as it was. Below that
    stands the kernel: each folder on the way down is to be on the mount the tree is on, by
    `STATX_MNT_ID` — `st_dev` would not do, a folder mounted a second time (`mount --bind`) having the
    same one. A kernel before 5.8 does not say, and gvfs has none to ask; there the table is all.
  - An item of the wastebasket with a disk in it stays there and is named, since gvfs deletes its
    items whole; so does a folder that "Replace" would have moved aside and deleted.
  - Unit tests pretend a mount (`mounts::pretended`), the GUI tests too (`App(disk=…)`,
    `GRUSTYFM_TEST_DISK`). On real ones, in a namespace of its own that needs no root and that
    nothing outside sees: `real_disks_probe` in [deletion.rs](../../src/deletion.rs), whose comment
    has the command.
- **What cannot be read is asked about as it is met: skip it, skip whatever else cannot be
  read, or stop** ([unreadable.rs](../../src/unreadable.rs)). One file nobody may read stopped a
  copy of ten thousand at the hundredth. Only reading the source is asked about, and that is told
  from the rest by the error's kind (`FmError::Unreadable`, made by `read_ctx`): a full disk, a
  destination gone or closed to writing would stop the next file too, and end the operation as
  before. The walk asks as well as the copy — a folder that may not be listed is left out whole,
  since a part of it would pass for all of it.
  - The operation's thread leaves the question among its counters (`Questions`) and waits as on a
    pause; a cancellation ends the waiting, and "Stop" is one. An answer names the question it is
    to. Where nobody listens — the engine under a unit test — the error is the operation's.
  - What was skipped is out of the plan (`Places::left_out`), so a move leaves it in the source, the
    checksum pass does not look for it, and its folder stays marked. The bar and the time left go by
    the rest (`pass_over`). At the end a window lists it with the reasons. In a move an item that
    was all of it is counted by itself: neither moved nor failed.
  - **A folder with something skipped replaces nothing**: with the old one deleted, what was only in
    the skipped file would be nowhere. Seen by the walk, nothing of it is copied; seen by the copy,
    the old one is put back at once. The question says so beforehand.
  - The question ([skip_question.rs](../../src/app/skip_question.rs)) comes up by itself, minutes
    after F5: one at a time; never while another dialog is open, whose typing would answer it — the
    list says "Waiting for your answer" meanwhile, and a notification does where no window is in
    front; and over an operation's own window where one is up, for that is modal. For the same
    reason such a window waits for the question to be answered (`present_in_front`).
  - The look before a merge says nothing of what it cannot read (`Unreadable::LeftOut`).
- **A merge asks once about what is there already**
  ([merge_question.rs](../../src/app/merge_question.rs), [merge.rs](../../src/merge.rs)). "Merge" used
  to overwrite every file of the same name inside the folder, in silence — an older copy of
  a project merged in from a stick took the newer edits away. Once the conflict dialog has
  its answers, the folders merged into are looked at off the main thread (`merge::look`:
  one query per item of the plan inside them, no link followed), a toast with "Cancel"
  saying so after half a second; with nothing there already nothing is asked. Otherwise
  one `AdwAlertDialog` lists the files (the shared `ui::short_list`, each row saying which
  of the two is newer) and takes "Keep" (the default), "Replace older", "Replace all" or
  "Cancel" — the last, and closing it, calls the whole operation off. The answer
  (`merge::Answer`: what to do, and the files it was about as they were then) is applied on
  the operation's thread as it starts (`merge::settle`), to those files and no others: what it
  keeps leaves the plan, and so the bar, the journal and the MD5 pass; a folder of the merge
  where a file or a link is, and a file where a folder is, leave it with everything under
  them, and are named at the end in one window. **A link in the way is never walked into** — a
  folder merged onto a link to a folder used to pour into wherever it led — and the engine
  holds to that whatever settled the plan (`make_directory`: a folder poured into is
  a real one).
- **Nothing is written over unless the user answered about it, and only while it is still
  what they were shown.** The rule is the engine's (`Places` in
  [copy_manager.rs](../../src/copy_manager.rs)), and it is this way round on purpose: it knows
  what it *may* write over, and makes everything else only as new. It used to know the few
  places it had to leave alone, and each review found one more that was not among them. Data
  was lost for good by all of these: two files of one name out of a search's results moved
  into one folder; two camera cards moved onto one stick, one waiting for the other; `IMG_1.jpg`
  and `img_1.JPG` in one folder, which are one name on FAT, exFAT and a Windows share;
  "Replace" answered twice in the queue about one file, the second going over the first's
  photo; "Replace all" given to ten files and taken by an eleventh.
  - **The answers carry what was shown** (`Answers`): `Standing::Replace(Info)` or
    `Standing::Merge` for an item at the top, `merge::Answer` for the files inside a merge. An
    item with nothing in its place has no answer. `Info::still` tells whether what is there
    now is that: kind, date, size, where a link points; of a folder, the kind and the date
    alone. **Not the inode**: FAT and exFAT keep none, and the kernel makes a new one up when
    it reads the entry again.
  - **With an answer**, the place is looked at once, just before: still that → written over;
    nothing there → made as new; anything else → left out. **Without one**, there is no look:
    a file goes by `g_file_create` with no `replace` after it (`Destination::open_new`), a
    folder by `g_file_make_directory`, a link by `g_file_make_symbolic_link`, a move by
    `g_file_move` without `OVERWRITE` (`gfile::move_new`), and the disk itself refuses. A
    folder is poured into only if it is the one answered "Merge", or one that the merge found
    inside it.
  - **What is left out goes with everything under it**, is named at the end (`Clash`, in the
    window "Not everything was copied"), and leaves the plan, so that a move keeps its original
    and a checksum pass does not compare it. By its number in the plan (`Places::left_out`), not
    by its place: of two items with one place, the first was copied.
  - **Two names, one place** (`twins`): the names of a plan that differ only in the case of the
    letters or in how an accent is written are found beforehand, with GLib's `casefold` and
    `normalize`, and the later one is asked about, with every one before it (`taken_by`): is
    there one file for both (`one_place`: `id::file`, or where there is none, whether the two
    look the same)? Then it is left out, folder or file, whatever was answered, and named with
    the earlier. The look at `Info::still` cannot tell this alone: the earlier may have been
    replaced by a copy of the same size and date. Two files on Google Drive with one title are
    the same case.
    `casefold_probe` runs all this on a real disk of that kind: a tmpfs with `casefold`, in a
    namespace of one's own.
  - **One name, one item**, before anything starts: the questions keep the places taken
    (`ConflictResolution::taken`, `Decisions::claimed`), and a later item going to one is
    left out, said with the other refusals once the questions are over, once for each name
    (`duplicate_message`). Only what was taken claims a place: an item skipped leaves it to
    the next of its name, which is asked about what is in the folder as the first was.
  - **What this program has put somewhere since the look is not what was looked at**
    ([placed.rs](../../src/placed.rs)). Two folders moved to the place of a third on a server, each
    answered "Replace" about that third: the second replaced the first, whose original was gone. A
    server does not say when a folder was made, and a move keeps the date it has. So the program
    numbers what it puts anywhere, a look notes the latest number for the place and the folders
    above it (`Info::placed`), and a later number is another thing. A deletion waiting in the queue
    goes by it too. Two different places are compared without it (`Info::is_like`).
  - What it does not see: a folder to be replaced is compared by itself, so a file added only
    in a folder below it since the question goes with the rest. And between the look and the
    write there is the time of one call. A backend that cannot `create` is given `replace`
    where a look finds nothing.
- **An operation is told how it ended** (`OperationOutcome`, `operations::end`), rather
  than inferring it from `copied >= total`. That guess left a cancelled or failed
  operation with a window that never closed and a timer that ran for the life of the
  process. A completed one leaves the list, and its detailed window closes itself; a
  failed one stays in the list with its reason, and its window turns its button into
  "Close". The window has no fixed height: it takes the height of its contents.
- **The detailed window holds no file list at all.** It shows overall progress, the file
  in flight with its own bar, and "File N of M". There used to be a row per file — three
  widgets — built into a plain `GtkBox`, which virtualizes nothing, and walked in full by
  the 100 ms refresh: ten thousand files meant thirty thousand widgets built on the main
  thread and then touched ten times a second, freezing the window at exactly the moment
  the tree walk had been moved off the main thread to keep it responsive.

  What the worker publishes through the reporter is the byte total, the file count, the
  current file and its size — all plain `Arc<Atomic*>`. Two consequences worth knowing:
  `get_reporter()` has **no ordering constraint** any more (it used to snapshot the rows'
  counters, so it had to be called after they existed), and `copy_async` is therefore two
  hops rather than three — the middle one existed only to build those rows on the main
  thread. The tree walk is still off the main thread, because `copy_async` builds the plan
  on the operation's thread.
- **File operations run in the background** ([operations.rs](../../src/operations.rs),
  [operations_view.rs](../../src/app/operations_view.rs)): a copy, a move, the MD5 pass after
  a copy, a deletion into the wastebasket or past it, putting back from it, the links made
  from the menu, and whatever an undo does — go into a queue, one for the application
  (a `thread_local!`: `activate` may build a second window), and a button in the header
  bar shows them: a ring of how far they are together, opening a list with a row per
  operation — its bar, what it is doing, Pause, Cancel, "Details" (which brings it back in
  front, in its window) and, while it waits, "Start now". Nautilus's operations button,
  with a queue and a pause. What it rests on:
  - **The background is a choice, and not the default.** `copy-in-background` and
    `move-in-background` (off; "Copying and moving" in the preferences) are what F5's and
    F6's dialogs start their switch from — folded with the other options, and for that
    one transfer only — and what a transfer without the dialog takes (Shift+F5, a drop,
    an undo; `AppWindow::transfer_options`). Not in the background, an operation still
    runs on its thread and in the queue; its window comes up in front, modal, as the
    progress window always did (`present_in_front`) — half a second in, so that a rename
    flashes nothing — with "Copy in the Background" to send it there and "Start now"
    while it waits for its disk. **An operation is in the background with no window, or
    in front with this one, and nothing in between**: "Details" brings it back to the very
    same window, modal, with the button and the question on its X. It used to open a view
    instead — not modal, with neither — and the one operation's window behaved two ways
    (reported, with the two side by side).
  - **What carries no data is a row and nothing more** (`Kind::carries_data` tells it from a
    copy and a move): always in the background, with no window and so no "Details" — no
    file is in flight worth one — writing nothing and taking no turn (`Footprint::NoData`).
    It is counted by the entry, not the byte, since a file of gigabytes goes as fast as one
    of a few bytes (`Operation::units`), paused and stopped between two of them (`Steps` in
    [progress_dialog.rs](../../src/progress_dialog.rs)); the ring and the dock go by bytes
    while anything is copied or moved, and by entries otherwise (`combined`).
    `AppWindow::run_operation` runs all of them. They are:
    - **a deletion past the wastebasket** (`Kind::Delete`,
      [deletion.rs](../../src/deletion.rs)): it walks first ("Preparing..."), then "Deleted
      1200 of 3401 · About 0:12 left". An item whose walk fails is left whole and named,
      rather than deleted as far as it could be read; stopped, it says in a toast how far
      it got — what went is gone;
    - **F8** (`Kind::Trash`, `deletion::to_wastebasket`), by the item: one call moves a whole
      folder. Stopped, what went stays in the wastebasket and in the journal, and the toast
      that says how much has an "Undo". It used to be no operation: the window closed in
      the middle of a thousand files without a word, and what had gone by then was noted
      nowhere, so that neither Ctrl+Z nor the history knew of it;
    - **putting back from the wastebasket** (`Kind::Restore`, `trash::restore_items`): the
      wastebasket read once ("Preparing..."), then "Restored 12 of 5000". It used to run
      with nothing on screen, reading the whole wastebasket again for each item it put
      back, and once more after it;
    - **the links** (`Kind::Link`), and stopped, the same toast with an "Undo";
    - **what an undo does** — a restoring, a deletion, a renaming back (`Kind::Rename`, one
      item and no count) — named by what it does and not "Undoing" (`listed_title` in
      [undo.rs](../../src/app/undo.rs)); the undo of a move is a move, as it was.
  - **What failed stays in the list until it is dismissed**, for a copy's error is said in a
    toast that goes. A failure said in a dialog leaves the list once the dialog is read
    (`say_operation_failed`): the warning stayed in the header bar for what had been read.
  - **The queue goes by disks.** Two copies onto one stick or one spinning disk take
    longer side by side than one after the other. An operation names the disks it reads
    and writes (`Footprint`), worked out off the main thread, and starts once none is
    busy — or wanted by one queued before it, or a later one would overtake it
    (`startable`, pure). A disk is the whole device behind a filesystem (`disk_of`: sysfs
    leads a partition to its disk, a dm-crypt or LVM volume on one device to what is under
    it), or the filesystem itself where there is no device — a gvfs mount, tmpfs. A move
    that only renames writes no data and takes no turn. **The disks are asked once a
    folder of sources** (`standing_for`), and of a source itself only where it may be a
    filesystem of its own — a mount point, or at the top of one, as each server is in gvfs's
    FUSE mount: 5000 files from a server were 5000 questions, and as many again for a
    move, the plan asking them all once more after. Until the disks are known the operation
    says "Preparing..." (`waiting_line`); it said its disk was busy, with nothing on it.
  - **The questions come first.** A copy always asked about names taken before it began; a
    move used to ask item by item as it went, which in the background would have put a
    question up in the middle of whatever the user had gone on to do. Now it asks them all,
    then plans what it copies — one bar for the whole move — then moves on its thread.
  - **What the questions go by is looked at first, off the main thread**
    ([transfer_look.rs](../../src/transfer_look.rs)): for each item what is at the source,
    the name it arrives under, what stands in its place and — for a move — whether it stays
    on one filesystem, two calls an item and one a folder gone to, on a thread of its own
    (`AppWindow::look_aside`, a toast with "Cancel" after half a second, as the merge's look
    has). The questions then walk that answer (`Looked`) and ask the disk nothing; the
    conflict window shows its sizes and dates. They used to ask as they went, on the main
    thread — four calls an item for a copy, up to nine for a move, two more for the
    window — and 2000 photographs on a phone held the window for minutes, a server that
    stopped answering for good. A copy or a move with no dialog to have judged where it goes
    (Shift+F5, Shift+F6, a drop) sees in the same pass whether that is where the items are
    already, or into one of them (`check_blocks`). **That is asked of the folders the items are
    in, not of each item** (`utils::Whereabouts`): marked files are in one folder, as a rule.
    Asked of each — whether its folder is the target, whether it is a folder itself — the dialog
    of F5 on 2000 photographs made four thousand requests as it opened, as many after every
    edit of the path, and as many again for the button; now it is four, whatever the number, and
    whether an item is a folder is its row's word (`Named::folder`). The archive's and the wastebasket's
    refusals go by the paths alone and stay before it. An answer may be out of date by the
    time the user's is given: that is the case "Nothing is written over unless the user
    answered about it" covers. F2 asks nothing first: whether it is a folder comes from the row.
  - **The button never opens by itself**, and comes up only once something has been going
    for half a second — an instant rename does not flash it; it shows a tick for three
    seconds after the last, and a warning while a failure is in the list. Closed, the list
    gives the keyboard back to the panel, not to its button: found by a GUI test, which
    pressed Escape and then had nowhere to type. A failure also says so in a toast whose
    button opens the list. The rows are built again only when the operations or the
    buttons a row needs change (`row_kind`); an operation merely starting changes neither,
    and rows rebuilt under an open list took the keyboard out of it.
  - **The last window asks before it closes** while anything is unfinished: "Stop and
    Close" cancels everything and closes once each has cleaned up what it was writing —
    a tick at a time, decided by `stopping` in
    [operations_view.rs](../../src/app/operations_view.rs). Still stopping after five seconds, it
    asks: "Wait" (the default) or "Close Anyway". A copy waiting on a flush to a stick, or
    on a server, cannot be interrupted, and the window used to close after five seconds
    whatever was left — a folder being replaced hidden under a name of ours. One that
    failed on the way (a folder it could not put back) keeps the window open on the list,
    which says why. The window is never hidden instead (see the shortcuts window: a
    hidden window crashes GTK 4.14 under AT-SPI). Another window of the application keeps
    the operations going, and an operation that began in a window since closed reports to
    another (`reporting_window`).
  - **Sleep and logging out are held off** while anything is unfinished
    (`Application::inhibit`), as Nautilus does. Under the tests' own bus there is no
    session manager, and the portal's fallback says "Inhibiting other than idle not
    supported" in the log: harmless.
  - **A notification** when an operation ends and no window of the application is active;
    its click is `app.show-operations`, which brings the window back with the list open —
    plain activation would build a second window. **The dock** shows the progress through
    Unity's `com.canonical.Unity.LauncherEntry.Update` signal, which Ubuntu Dock and Dash to
    Dock listen for from anyone on the session bus, no more than twice a second. Both find
    the application by the desktop file named after its id, which `make install` puts in
    place with the icon — GNOME Shell matches a window to it by the id, so after an install
    the debug binary has them too. The signal is `(sa{sv})`, its tuple built element by
    element (`launcher_entry_update`): a Rust tuple of a `String` and a `Variant` boxes the
    dictionary into a `v`, which the dock reads with GJS's `deep_unpack` — that leaves a
    `v` closed, and the dock threw `TypeError` in the shell's journal and showed nothing.
    PyGObject's `unpack` opens it, so the GUI test passed all the same; it checks the
    signature now. The notification and the inhibition are checked by hand.
  - The MD5 pass is the copy's last part, on the same counters: all matching is a toast
    whose button shows the results, anything else the results window at once — no longer
    modal. **The copy is read back from the disk, not the page cache**
    (`checksum::of_file_from_disk`): `O_DIRECT` on the descriptor under the GIO stream, so
    the kernel writes out what is not on the disk yet and reads the rest from it; where the
    filesystem refuses the flag, `fdatasync` and `POSIX_FADV_DONTNEED` first. Through the
    cache the pass read back the pages the copy had just written — it checked the copying,
    not the disk. A gvfs backend reads as it reads; the disk's own cache may still answer.
    On a stick the pass now goes at the stick's pace, the writing out included. **It is
    paused and stopped inside a file**: each read is handed the operation's cancellable,
    and after every block it asks `checkpoint` (`checksum::Stop`), which parks a pause and
    takes a cancellation; the file it was in is said as stopped in the results window
    (`ChecksumResult::interrupted`). **It is counted by what it reads of both copies**
    (`checksum_done`, `checksum_total`: twice the plan's files): the bar, the ring and the
    dock go again from nothing, the line says "Verifying checksums: 1.2 GB of 120 GB ·
    About 6 minutes left", and the speed is measured afresh as it begins. It looked only
    between files, with no cancellable, and its bar stood at the end: a 60 GB image read
    twice over held "Cancelling..." for tens of minutes, and a server that stopped
    answering for ever.
- **Checksums have a window of their own** ([checksum_window.rs](../../src/app/checksum_window.rs)),
  opened by "Checksum…" in the menu of files — any number, no folders — with the digests
  computed by [checksum.rs](../../src/checksum.rs) through `GChecksum`: MD5, SHA-1, SHA-256 and
  SHA-512 with no crate of hashes (the copy's MD5 pass uses it as well, and the `md5` crate
  went). The algorithm is a row of linked toggles in the header — libadwaita 1.5 has no
  toggle group — the last one picked kept in `checksum-algorithm`. The reading is **a
  thread of its own**, not the shared pool: the window is not modal, several can be open,
  and an image on a server takes minutes; its `Cancellable` is cancelled by the window
  going and by another algorithm, and what it finds is drained from a `Mutex` ten times a
  second, kept by file and algorithm so that going back to one is instant. Every file is
  asked about first (`gfile::query`, links followed): a folder, a link that leads nowhere
  and whatever is not a regular file get a word instead of a read — a FIFO would hold the
  reading for ever. Measured, not assumed:
  - **The rows are a `GtkListView`** of snapshots (`RowView`) replaced where they change,
    for Ctrl+A over thousands of files. **Its height is a row measured beforehand**
    (`fit_list`, up to six rows, then it scrolls): a list view's natural height is a guess
    made before any row exists, and the window took its size from it — a row's worth of
    blank under one file, the fourth of four cut off. libadwaita styles `boxed-list` on a
    `GtkListBox` only, so the list is a `card` with the view's own separators.
  - **A digest is 64 characters wide, at least and at most**, so a SHA-256 takes a line and
    a SHA-512 two whatever else is in the row: a mark appearing beside one wrapped it past
    the bottom of its row. Pango's hyphen at a break between characters is turned off
    (`insert_hyphens`) — it read as a character of the digest.
  - **"Compare with"** has the keyboard from the start, for Ctrl+V. What is pasted is read
    by `expected_from` — bare, a line of a list in either form, `sha256:…` — and a digest of
    another length switches the toggle. Of several files only the one it matches is marked.
  - **"Save…"** asks where with `gtk::FileDialog` (beside the files; out of an archive, by
    the archive), offers `<file>.sha256` or `<folder>.sha256`, and writes coreutils' own
    form, its escapes included — a unit test runs `sha256sum` on such names and compares. A
    link of that name is replaced, not written through (`gfile::write_whole`).
    Greyed while a file has no digest: a list without it would pass a check.
  - **"Verify the checksums"** is offered for one file named as a list is
    (`is_list_name`: `SHA256SUMS`, `*.sha256`, Fedora's `*-CHECKSUM`, …). GNU's form and
    BSD's, each line in its own algorithm, names relative to the list's folder as
    `sha256sum -c` takes them, a clearsigned list's armour skipped; non-UTF-8 names survive,
    the list being read as bytes; and one ended by zeros, as `sha256sum --zero` writes it. The same window, with the list's algorithm under its
    title, and below the rows a line per kind of outcome, each in its colour — all of it red
    made "1 file matches" read as trouble.
- **Deleting past the wastebasket** ([delete_ops.rs](../../src/app/delete_ops.rs)) is Shift+F8,
  Shift+Delete, a Shift+click on the F8 button and the menu's "Delete permanently"; and
  F8 itself wherever there is no wastebasket — a server, an administrator's place — or the
  wastebasket refuses one. Delete is F8. It always asks, with libadwaita's `AlertDialog`
  (1.5): a widget fits under its text and its answer is drawn destructive. **Enter cancels**,
  as in Nautilus — Shift+F8 and an Enter in passing took files for good — but with the
  typing below, where what is typed is the confirmation and Enter in the field deletes once
  it is right; undoing a copy where there is no wastebasket asks the same way, the list and the
  typing included. Several files
  are listed there, a `GtkListView` measured on a row beforehand as the checksum window's,
  so that Ctrl+A over thousands builds a screenful. It is `ui::short_list`, which the F5 and
  F6 dialogs and the merge's question list their files in too, and **one stop of Tab**
  (`GtkListTabBehavior::Item`; the arrows go over the rows): by default every row is a stop,
  and the buttons were as many presses away as there were files. With `confirm-permanent-deletion` (off
  by default, "Deletion" in the preferences) the answer is greyed until what is typed
  matches: one file's or folder's name to the letter, or the number of several — it
  changes from one deletion to the next, so no habit types it unseen, and it is what tells
  marks scrolled out of sight from the row the user had in mind. The name is shown
  selectable, since a name not in UTF-8 shows a character no keyboard has. The deletion
  itself is an operation in the list, with its count, Pause and Cancel (see "File
  operations run in the background"). Measured, not assumed:
  - **Shift swaps the menu's item, and the menu has to be told.** "Delete" and "Delete
    permanently" are both in the menu, each `hidden-when` its action is disabled, and
    Shift decides which action is enabled (`sync_delete_items`): `GtkPopoverMenu` takes the
    change while it is open, on both displays. While it is up the menu has the keyboard,
    so a key controller on the panel's popover passes Shift on. A right click starts from
    the click's own state; the Menu key and Shift+F10 start unshifted — Shift+F10's Shift
    is the key's, and taken for the deletion's it would offer "permanently" until let go.
    In an archive both items are greyed, and so both shown: hidden while disabled, neither
    would be.
  - **Shift is told by its key, not by the state the event carries**: a modifier's own
    event carries the state from before it.
  - **On Wayland the main window stops being active while its own context menu is up.**
    Forgetting Shift when the window went inactive forgot the Shift held for that menu; so
    nothing is forgotten on the way out, and on the way back the keyboard is asked what is
    held (`gdk::Device::modifier_state`) — a Shift let go in another window never reaches
    this one.
  - **The F8 button cannot tell a Shift+click from `clicked`**, so a capture-phase gesture
    on it, claiming nothing, notes the press's modifiers. Its tooltip follows Shift and the
    place: "permanently" with Shift, and where there is no wastebasket without.
  - **A wastebasket that refuses says "not supported"** — GLib's word (`g_file_trash`) for a
    system mount such as `/dev/shm`, a mount marked `x-gvfs-notrash`, a disk where no
    trash folder can be made. For a deletion of the user's that is answered by offering to
    delete those files past it, as Nautilus does, with what did go into the wastebasket
    said after the answer — but journalled before the question: a window closed over it
    lost the record. Stopped by the user, F8 does not ask about them. Any other refusal is
    an error, as before. The GUI test deletes
    in `/dev/shm`. **Undoing a copy made in such a place asks the same**
    (`ask_to_undo_copy`), as it does of a copy on a server: it ended in the error, and
    Ctrl+Z, which goes no further than an operation it could not undo, came back to that
    copy each time.
- **F5 and F6 can do without their dialogs** (`copy_targets` and `move_targets` in
  [mod.rs](../../src/app/mod.rs)): Shift+F5 and Shift+F6, and a Shift+click or Ctrl+click on
  their buttons — noted by a capture-phase gesture, as on F8 — act at once with what the
  dialog opens with, `CopyOptions::default()`, which a drop that does not ask takes too and
  the dialog sets its switches from. Ctrl+F5 and Ctrl+F6 stay Total Commander's sorting.
  `copy-at-once` and `move-at-once` (off by default, "Copying and moving" in the
  preferences) turn it round: the key acts at once and Shift with it opens the dialog. The
  question about a name already taken is asked either way — it is not the dialog's, and
  without it a copy would replace. What says so follows the settings: a menu item loses
  its ellipsis, which promises a dialog; the buttons' tooltips follow Shift as F8's does
  (Shift only — it names the key); the shortcuts window's lines are built with them.

  **The F6 dialog is F5's, with only what applies to a move**
  ([transfer_dialog.rs](../../src/app/transfer_dialog.rs)): where to, what, and writing past the
  cache. No MD5 pass — the source is gone before it could be compared — and no choice about
  links: one skipped by a move would be deleted with its source. The switch is greyed on
  gvfs, as F5's is, and where every source is on the destination's filesystem
  (`id::filesystem`, `gfile::same_filesystem`; a folder still to be made by the nearest one
  above it): a move there renames and writes nothing. Merging a folder into one already
  there copies even so, and then through the cache. The GUI test turns it on for a move
  out of `/dev/shm`, a tmpfs. The options are a `GtkExpander`, folded every time — most
  transfers take the defaults; over AT-SPI it is a push button with an `activate` action.

  **Where to is a path to edit, taken as Total Commander takes it**
  ([destination.rs](../../src/destination.rs), `resolve`, a pure function of what the disk
  says): a folder that is there takes the items, one as well; a path ending in `/` is a
  folder, made with any missing above it; for several, any path is a folder, made if it is
  not there; for one item a path where nothing is — or, for a file, where a file is, and
  then the question about replacing it follows — ends in the name it takes, in the folder
  above, made if need be. The text is read by the panel the files go to
  (`FilePanel::interpret_typed`), so `~`, a path relative to its folder, a share's address
  as its entry shows it and a server not mounted yet all mean what they mean in its path
  entry; an address is mounted when the button is pressed (`remote::open`), never while
  typing. The engine takes the new name as `Arrival::rename` (`build_copy_plan_named`,
  `copy_async`, the move's continuation); a move that falls back to copying passes on only
  a name the user gave — the walk's own may be a Drive id, which a copy would turn into the
  title. Folders made on the way are not taken back by undoing, as in Nautilus.

  **The line under the path says what will happen**, 150 ms after the typing rests, judged
  off the main thread with a generation number (`Facts::look`, `resolve`, `check`): a
  folder to be made, a new name, a server to connect to first — or in red why not, and
  the button greyed. `check` holds the result to the refusals every transfer has — into
  the items' own folder, into a folder being transferred, into an archive — except that
  one item may go into its own folder under another name: a copy beside it, as Total
  Commander's Shift+F5 makes one. So F5 and F6 open the dialog even when the other panel
  shows the same folder, and it waits for another name; only what no destination can put
  right is refused before it, with a toast — a move out of an archive, search results as
  the target — and Shift+F5, Shift+F6 and a drop keep refusing with a toast, there being
  no path to edit. The button judges again rather than trusting the line: the disk may
  have changed. The panel read again afterwards is the one showing the destination.

  **Links are made through the same dialog** ([links.rs](../../src/links.rs),
  [link_ops.rs](../../src/app/link_ops.rs)): "Make a symbolic link…" and "Make a hard link…" in
  the menu of files, after the move — the hard one with no folder among the rows, the
  kernel making none. The path is where a copy would go (`resolve`, then `check`, so one
  item beside itself under another name is a link beside it), and `links::block`, a pure
  function of where things are, adds the rules of links. **Nothing is replaced**: a name
  taken refuses the link, in the line under the path, since a link in a file's place would
  lose the file. **No archive**, either way: nothing is written inside one, and a link into
  one leads through a FUSE path that goes with the mount. **A hard link is `link(2)`** —
  GIO has no call for one — so it is made on this computer's own disks only, not on gvfs
  nor in an administrator's place (its menu item is greyed there), and within one
  filesystem (`same_filesystem`; the GUI test refuses `/dev/shm`). **A symbolic link on a
  mount leads within that mount**, and one on this computer leads onto none: it would lead
  through the runtime directory, there only while the mount is. Several links are refused
  together, the line naming the first name taken or counting them.

  What a symbolic link holds (`links::link_text`) is the target's path as the panel shows
  it, or with the dialog's "Relative path" — a switch bound to `link-relative`, kept as
  soon as it is flipped — the way from the link's folder: counted between the **real**
  folders (`canonicalize`, the nearest one there for a folder still to be made), since
  through a folder that is a link `..` leads up from where it points. The target itself is
  not resolved: a link to a link leads to that link, as `ln -s` makes it. On a mount the
  path is always the way — a path of ours means nothing to the server — and the switch is
  greyed with a word on why. The real folders are found there by asking GIO about each part of
  the path (`real_on_mount`): `realpath` sees no link through gvfs's FUSE, which shows a link to
  a folder as a folder, and what a link holds is a path from the server's own `/`. Counted by
  the mount's paths alone, a link made in a site's `current` led nowhere. A link on the way
  that leads who knows where refuses the new one, with its name; an administrator's place is
  written as the path it stands for. For one symbolic link the line under the path says
  what it will hold ("Path in the link: ../docs/a.txt") and follows the switch. The links
  are made as an operation, journalled as `symlink` or `hard-link`, take the marks off what
  they lead to as a copy does, and a failure is a toast, or for several an error window.
