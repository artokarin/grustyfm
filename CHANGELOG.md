# Changes

## 0.2.0 — the first release

A two-panel file manager for GNOME, with Total Commander's keys. What it does is in
the [README](README.md); this is what a user of it will meet first.

* **Two panels, the keys and the marks of Total Commander** — or, as a setting,
  Nautilus's way of selecting. The path is a row of buttons by default; Ctrl+L types one,
  with completion from the folder and the history of visited folders.
* **Copies and moves run in the background**, queued by disk, with pause and cancel,
  progress in the header bar and in the dock, and a notification when one ends. A copy
  can be checked with MD5, or written past the page cache.
* **Ctrl+Z undoes** copies, moves, deletions into the wastebasket, renames, new
  folders, links and restores from the wastebasket. The history window lists the folders
  visited and the operations done.
* **The wastebasket, Recent files and the Desktop** in the list of places: restore,
  delete for good, empty, look inside a deleted folder.
* **Servers, phones and archives** through gvfs — SFTP, SMB, WebDAV, FTP, Google Drive
  and Nextcloud from GNOME Online Accounts, MTP phones; zip and tar archives as
  read-only folders. A folder can be opened as the administrator.
* **Search** by name, text, size and date, the results in the panel; **properties**
  with permissions, owner and group; **checksums**; **symbolic and hard links**; drag
  and drop; a terminal in the panel's folder.
* **The window comes back** at the size it was closed at, the divider where it was.
* English and Russian.

Needs GTK 4.14, libadwaita 1.5 and GLib 2.76 or newer: Ubuntu 24.04 or later.
