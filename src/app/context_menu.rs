// SPDX-License-Identifier: GPL-3.0-or-later

//! The file list's context menu: what it offers, and the window actions behind it.
//!
//! The panel works out what a right click, the Menu key or Shift+F10 is about, holds it
//! while the menu is up, and says where the menu goes; the window builds the menu, since its
//! items are the window's operations. They are `win.*` actions that act on the active
//! panel's targets ([`FilePanel::targets`]) exactly as the F-keys do — the panel the menu
//! came from has just been made the active one — so the F-keys, the toolbar and the menu
//! share one code path.
//!
//! It is a real `GtkPopoverMenu`, not a box of flat buttons like the network menu: sections,
//! a submenu, the keys shown beside the items. Its items have no accessible name in GTK
//! 4.14, but each has a `click` action and a `labelled-by` relation whose target gives the
//! text — which is how the GUI tests find them (see the driver).
//!
//! What the menu holds is decided by [`sections`], a pure function of [`Subject`], so every
//! case is a unit test; the `gio::Menu` is only built from its answer.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::PathBuf;
use tr::tr;
use tracing::debug;

use super::AppWindow;
use crate::file_entry::FileEntry;
use crate::file_panel::FilePanel;
use crate::utils;

/// How many files "Open" opens without asking.
const OPENED_AT_ONCE: usize = 5;

/// The window's actions the menu is made of, without the `win.` prefix.
mod action {
    pub const OPEN: &str = "open";
    pub const OPEN_WITH: &str = "open-with";
    pub const OPEN_WITH_OTHER: &str = "open-with-other";
    pub const OPEN_IN_OTHER_PANEL: &str = "open-in-other-panel";
    pub const VIEW: &str = "view";
    pub const EDIT: &str = "edit";
    pub const COPY_TO_OTHER: &str = "copy-to-other";
    pub const MOVE_TO_OTHER: &str = "move-to-other";
    /// A symbolic link to each target, made where the dialog says: the other panel's
    /// folder unless the path is edited.
    pub const MAKE_SYMLINK: &str = "make-symlink";
    /// A hard link to each target — files only.
    pub const MAKE_HARD_LINK: &str = "make-hard-link";
    pub const RENAME: &str = "rename";
    pub const DELETE: &str = "delete";
    /// Shift+F8's: the item that stands in for "Delete" while Shift is held.
    pub const DELETE_PERMANENTLY: &str = "delete-permanently";
    pub const NEW_FOLDER: &str = "new-folder";
    pub const COPY_PATH: &str = "copy-path";
    /// The checksums of the selected files, in a window of their own.
    pub const CHECKSUM: &str = "checksum";
    /// The files a list of checksums names, checked against it.
    pub const VERIFY_CHECKSUMS: &str = "verify-checksums";
    /// A terminal in the folder the panel stands in: F9, and the folder's menu.
    pub const TERMINAL_HERE: &str = "terminal-here";
    /// A terminal in the selected folder.
    pub const TERMINAL_IN_FOLDER: &str = "terminal-in-folder";
    /// Of the selection, or of the folder with nothing selected.
    pub const PROPERTIES: &str = "properties";
    /// The folder a found row is in, with the cursor on it: the results of a search only.
    pub const SHOW_IN_FOLDER: &str = "show-in-folder";
    /// The selected folder, in this panel, as the administrator.
    pub const OPEN_AS_ADMIN: &str = "open-as-admin";
    /// The selected file, in F4's editor, as the administrator.
    pub const EDIT_AS_ADMIN: &str = "edit-as-admin";
    /// Made by `gio::Settings::create_action`, so it is named after its key.
    pub const SHOW_HIDDEN: &str = "show-hidden-files";
    /// Num+, Num− and Num*: a group of rows marked by their names, unmarked, the marks
    /// turned over. The main menu's items too.
    pub const MARK_GROUP: &str = "mark-group";
    pub const UNMARK_GROUP: &str = "unmark-group";
    pub const INVERT_MARKS: &str = "invert-marks";
    /// The items of the wastebasket selected, back where they were.
    pub const RESTORE: &str = "restore-from-wastebasket";
    /// Everything in the wastebasket, deleted for good: the bar's button too.
    pub const EMPTY_WASTEBASKET: &str = "empty-wastebasket";
    /// The selected files off the list of recent ones; the files stay.
    pub const FORGET_RECENT: &str = "remove-from-recent";
}

/// The actions that write into the folder, which an archive refuses.
const WRITING: [&str; 5] = [
    action::RENAME,
    action::MOVE_TO_OTHER,
    action::DELETE,
    action::DELETE_PERMANENTLY,
    action::NEW_FOLDER,
];

/// What the menu is about, as far as what it offers goes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Subject {
    /// Selected rows that are not folders.
    pub files: usize,
    /// Selected folders.
    pub folders: usize,
    /// The panel stands inside an archive, where nothing can be written.
    pub in_archive: bool,
    /// The list holds the results of a search, which are no folder to create one in.
    pub in_results: bool,
    /// The rows are this computer's, and gvfs's admin backend is there: one can be opened
    /// as the administrator. Not in an administrator's place, where it already is.
    pub as_admin: bool,
    /// The one file selected is, by its name, a list of checksums: `SHA256SUMS`, `*.md5`.
    pub checksum_list: bool,
    /// The panel stands on a server or in an administrator's place, where there is no
    /// wastebasket and "Delete" deletes permanently.
    pub no_wastebasket: bool,
    /// F5 copies at once, without the dialog (`copy-at-once`), so its item promises none.
    pub copies_at_once: bool,
    /// F6 moves at once, without the dialog (`move-at-once`), so its item promises none.
    pub moves_at_once: bool,
    /// The rows are not on this computer's own disks — a server, a phone, an administrator's
    /// place — where a hard link cannot be made.
    pub no_hard_links: bool,
    /// The panel stands at the wastebasket's top: the rows are its items, to be put back or
    /// deleted for good, and nothing else.
    pub wastebasket: bool,
    /// The panel stands in a folder of the wastebasket: the rows can be looked at only.
    pub inside_wastebasket: bool,
    /// The list holds the recent files.
    pub in_recent: bool,
}

impl Subject {
    /// Nothing selected: the menu is the folder's own.
    fn is_folder_itself(&self) -> bool {
        self.files + self.folders == 0
    }
}

/// One line of the menu.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Item {
    /// One of the window's actions, with its label and the key shown beside it — shown,
    /// not bound: the keys are the window's key controller's.
    Action {
        action: &'static str,
        label: String,
        accel: Option<&'static str>,
        /// Shown only while its action is enabled: one of the two deletion items, which
        /// Shift swaps (`AppWindow::sync_delete_items`).
        swaps: bool,
    },
    /// "Open with", whose contents depend on what is installed.
    OpenWith,
}

fn item(action: &'static str, label: String, accel: Option<&'static str>) -> Item {
    Item::Action { action, label, accel, swaps: false }
}

/// What the menu offers, section by section.
pub(crate) fn sections(subject: &Subject) -> Vec<Vec<Item>> {
    if subject.wastebasket || subject.inside_wastebasket {
        return wastebasket_sections(subject);
    }
    if subject.is_folder_itself() {
        return vec![
            vec![item(action::NEW_FOLDER, tr!("New folder…"), Some("F7"))],
            vec![
                item(action::TERMINAL_HERE, tr!("Open a terminal here"), Some("F9")),
                item(action::COPY_PATH, tr!("Copy the path"), None),
            ],
            vec![item(action::SHOW_HIDDEN, tr!("Show hidden files"), Some("<Control>h"))],
            vec![
                item(action::MARK_GROUP, tr!("Mark by Pattern…"), Some("KP_Add")),
                item(action::UNMARK_GROUP, tr!("Unmark by Pattern…"), Some("KP_Subtract")),
                item(action::INVERT_MARKS, tr!("Invert Marks"), Some("KP_Multiply")),
            ],
            vec![properties()],
        ];
    }

    let mut opening = vec![item(action::OPEN, tr!("Open"), None), Item::OpenWith];
    if subject.folders == 1 && subject.files == 0 {
        opening.push(item(action::OPEN_IN_OTHER_PANEL, tr!("Open in the other panel"), None));
    }
    if subject.in_results && subject.files + subject.folders == 1 {
        opening.push(item(action::SHOW_IN_FOLDER, tr!("Show in its folder"), None));
    }
    if subject.as_admin && subject.folders == 1 && subject.files == 0 {
        opening.push(item(action::OPEN_AS_ADMIN, tr!("Open as the administrator"), None));
    }

    let mut menu = vec![opening];
    if subject.in_recent {
        menu.push(vec![item(action::FORGET_RECENT, tr!("Remove from Recent"), None)]);
    }
    if subject.files > 0 {
        let mut looking = vec![
            item(action::VIEW, tr!("context menu item" => "View"), Some("F3")),
            item(action::EDIT, tr!("context menu item" => "Edit"), Some("F4")),
        ];
        if subject.as_admin && subject.files == 1 && subject.folders == 0 {
            looking.push(item(action::EDIT_AS_ADMIN, tr!("Edit as the administrator"), None));
        }
        menu.push(looking);
    }
    // "Delete" and "Delete permanently" are both in the menu, one shown at a time: the
    // second while Shift is held. In an archive both are greyed, and so both are shown.
    let swaps = !subject.in_archive;
    let delete = if subject.no_wastebasket { tr!("Delete permanently") } else { tr!("Delete") };
    // The ellipsis says a dialog comes first, as GNOME's menus use it.
    let copy = if subject.copies_at_once {
        tr!("Copy to the other panel")
    } else {
        tr!("Copy to the other panel…")
    };
    let mov = if subject.moves_at_once {
        tr!("Move to the other panel")
    } else {
        tr!("Move to the other panel…")
    };
    let mut transfers = vec![
        item(action::COPY_TO_OTHER, copy, Some("F5")),
        item(action::MOVE_TO_OTHER, mov, Some("F6")),
        item(action::MAKE_SYMLINK, tr!("Make a symbolic link…"), None),
    ];
    // Never of a folder: the kernel makes none.
    if subject.folders == 0 {
        transfers.push(item(action::MAKE_HARD_LINK, tr!("Make a hard link…"), None));
    }
    transfers.extend([
        item(action::RENAME, tr!("Rename…"), Some("F2")),
        Item::Action { action: action::DELETE, label: delete, accel: Some("F8"), swaps },
        Item::Action {
            action: action::DELETE_PERMANENTLY,
            label: tr!("Delete permanently"),
            accel: Some("<Shift>F8"),
            swaps,
        },
    ]);
    menu.push(transfers);
    let mut paths =
        vec![item(action::COPY_PATH, tr!("Copy the path"), Some(super::COPY_PATH_ACCEL))];
    if subject.folders == 0 {
        paths.push(item(action::CHECKSUM, tr!("Checksum…"), None));
    }
    if subject.checksum_list && subject.files == 1 && subject.folders == 0 {
        paths.push(item(action::VERIFY_CHECKSUMS, tr!("Verify the checksums"), None));
    }
    if subject.folders == 1 && subject.files == 0 {
        paths.push(item(action::TERMINAL_IN_FOLDER, tr!("Open in a terminal"), None));
    }
    menu.push(paths);
    menu.push(vec![properties()]);
    menu
}

/// What the menu offers in the wastebasket: at its top, putting back and deleting for good;
/// in a folder of it, looking only — what is in there is kept as it went in.
fn wastebasket_sections(subject: &Subject) -> Vec<Vec<Item>> {
    let marks = vec![
        item(action::MARK_GROUP, tr!("Mark by Pattern…"), Some("KP_Add")),
        item(action::UNMARK_GROUP, tr!("Unmark by Pattern…"), Some("KP_Subtract")),
        item(action::INVERT_MARKS, tr!("Invert Marks"), Some("KP_Multiply")),
    ];
    if subject.is_folder_itself() {
        let mut menu = Vec::new();
        if subject.wastebasket {
            menu.push(vec![item(action::EMPTY_WASTEBASKET, tr!("Empty the Wastebasket…"), None)]);
        }
        menu.push(vec![item(action::COPY_PATH, tr!("Copy the path"), None)]);
        menu.push(vec![item(action::SHOW_HIDDEN, tr!("Show hidden files"), Some("<Control>h"))]);
        menu.push(marks);
        return menu;
    }

    let mut opening = vec![item(action::OPEN, tr!("Open"), None), Item::OpenWith];
    if subject.folders == 1 && subject.files == 0 {
        opening.push(item(action::OPEN_IN_OTHER_PANEL, tr!("Open in the other panel"), None));
    }
    let mut menu = vec![opening];
    if subject.files > 0 {
        menu.push(vec![item(action::VIEW, tr!("context menu item" => "View"), Some("F3"))]);
    }
    if subject.wastebasket {
        // There is no wastebasket in the wastebasket: both deletions are for good, and
        // either of the two items Shift swaps says so.
        let delete = |action, accel| Item::Action {
            action,
            label: tr!("Delete permanently"),
            accel: Some(accel),
            swaps: true,
        };
        menu.push(vec![
            item(action::RESTORE, tr!("Restore from the Wastebasket"), None),
            delete(action::DELETE, "F8"),
            delete(action::DELETE_PERMANENTLY, "<Shift>F8"),
        ]);
    }
    let mut paths =
        vec![item(action::COPY_PATH, tr!("Copy the path"), Some(super::COPY_PATH_ACCEL))];
    if subject.folders == 0 {
        paths.push(item(action::CHECKSUM, tr!("Checksum…"), None));
    }
    menu.push(paths);
    menu.push(vec![properties()]);
    menu
}

fn properties() -> Item {
    item(action::PROPERTIES, tr!("Properties"), Some(super::PROPERTIES_ACCEL))
}

/// The ids of the applications that open every one of `lists`, in the first list's order.
pub(crate) fn common_to_all(lists: &[Vec<String>]) -> Vec<String> {
    let Some((first, rest)) = lists.split_first() else {
        return Vec::new();
    };
    first.iter().filter(|id| rest.iter().all(|list| list.contains(id))).cloned().collect()
}

/// The text "Copy the path" puts on the clipboard: one path a line.
pub(crate) fn path_lines(paths: &[PathBuf]) -> String {
    paths.iter().map(|path| utils::format_path_for_display(path)).collect::<Vec<_>>().join("\n")
}

/// The type an application has to open for a row to be offered to it.
fn content_type_of(entry: &FileEntry) -> String {
    if entry.is_dir() {
        "inode/directory".to_string()
    } else {
        entry.content_type().unwrap_or("application/octet-stream").to_string()
    }
}

/// The applications for every row: the desktop's default for the first type first, then
/// the rest that handle it, kept only if they handle the other types too.
fn applications_for(entries: &[FileEntry]) -> Vec<gio::AppInfo> {
    let mut types: Vec<String> = entries.iter().map(content_type_of).collect();
    types.dedup();
    types.sort();
    types.dedup();
    let Some(first_type) = entries.first().map(content_type_of) else {
        return Vec::new();
    };

    let id_of = |app: &gio::AppInfo| app.id().map(|id| id.to_string());
    let mut first = Vec::new();
    if let Some(default) = gio::AppInfo::default_for_type(&first_type, false) {
        first.push(default);
    }
    for app in gio::AppInfo::all_for_type(&first_type) {
        if app.should_show() && !first.iter().any(|known| id_of(known) == id_of(&app)) {
            first.push(app);
        }
    }

    let mut lists = vec![first.iter().filter_map(id_of).collect::<Vec<_>>()];
    for content_type in types.iter().filter(|t| **t != first_type) {
        lists.push(gio::AppInfo::all_for_type(content_type).iter().filter_map(id_of).collect());
    }
    let common = common_to_all(&lists);
    first.into_iter().filter(|app| id_of(app).is_some_and(|id| common.contains(&id))).collect()
}

impl AppWindow {
    /// The actions the menu's items stand for. From `AppWindow::new`: "show hidden files"
    /// is made from the settings, which `constructed` does not have yet.
    pub(super) fn install_context_actions(&self, settings: &gio::Settings) {
        let simple = |name: &'static str, run: fn(&AppWindow)| {
            gio::ActionEntry::builder(name)
                .activate(move |window: &AppWindow, _, _| run(window))
                .build()
        };
        let open_with = gio::ActionEntry::builder(action::OPEN_WITH)
            .parameter_type(Some(&String::static_variant_type()))
            .activate(|window: &AppWindow, _, id: Option<&glib::Variant>| {
                if let Some(id) = id.and_then(|id| id.get::<String>()) {
                    window.open_selection_with(&id);
                }
            })
            .build();

        self.add_action_entries([
            simple(action::OPEN, Self::open_selection),
            open_with,
            simple(action::OPEN_WITH_OTHER, Self::open_selection_with_other),
            simple(action::OPEN_IN_OTHER_PANEL, Self::open_in_other_panel),
            simple(action::VIEW, Self::handle_view),
            simple(action::EDIT, Self::handle_edit),
            simple(action::COPY_TO_OTHER, Self::handle_copy),
            simple(action::MOVE_TO_OTHER, Self::handle_move),
            simple(action::MAKE_SYMLINK, Self::make_symlinks),
            simple(action::MAKE_HARD_LINK, Self::make_hard_links),
            simple(action::RENAME, Self::handle_rename),
            simple(action::DELETE, Self::handle_delete),
            simple(action::DELETE_PERMANENTLY, Self::handle_delete_permanently),
            simple(action::NEW_FOLDER, Self::handle_create_dir),
            simple(action::COPY_PATH, Self::copy_path),
            simple(action::CHECKSUM, Self::show_checksums),
            simple(action::VERIFY_CHECKSUMS, Self::verify_checksums),
            simple(action::TERMINAL_HERE, Self::open_terminal_here),
            simple(action::TERMINAL_IN_FOLDER, Self::open_terminal_in_selection),
            simple(action::PROPERTIES, Self::show_properties),
            simple(action::SHOW_IN_FOLDER, Self::show_in_folder),
            simple(action::OPEN_AS_ADMIN, Self::open_selection_as_admin),
            simple(action::EDIT_AS_ADMIN, Self::edit_selection_as_admin),
            simple(action::MARK_GROUP, Self::mark_group),
            simple(action::UNMARK_GROUP, Self::unmark_group),
            simple(action::INVERT_MARKS, Self::invert_marks),
            simple(action::RESTORE, |window| {
                window.restore_from_wastebasket(&window.active_panel())
            }),
            simple(action::EMPTY_WASTEBASKET, |window| {
                window.empty_wastebasket(&window.active_panel())
            }),
            simple(action::FORGET_RECENT, Self::forget_recent),
        ]);
        // A check item that follows the setting, whoever changes it.
        self.add_action(&settings.create_action("show-hidden-files"));
    }

    /// Builds the menu for `panel` and hands it back to be shown at `point`: of what the
    /// panel has pinned for it, or of the folder when that is nothing.
    pub(super) fn show_context_menu(
        &self,
        panel: &FilePanel,
        point: gdk::Rectangle,
        shifted: bool,
    ) {
        let entries = panel.targets();
        let folders = entries.iter().filter(|entry| entry.is_dir()).count();
        let subject = Subject {
            files: entries.len() - folders,
            folders,
            in_archive: crate::archive::is_inside(&panel.current_path()),
            in_results: panel.showing_results(),
            as_admin: crate::admin::available()
                && crate::admin::path_of(&panel.current_path()).is_some(),
            checksum_list: matches!(
                entries.as_slice(),
                [one] if !one.is_dir() && crate::checksum::is_list_name(&one.name())
            ),
            no_wastebasket: crate::remote::deletes_permanently(&panel.current_path()),
            copies_at_once: self.copies_at_once(),
            moves_at_once: self.moves_at_once(),
            no_hard_links: crate::remote::is_remote(&panel.current_path()),
            wastebasket: panel.in_wastebasket() && crate::trash::is_top(&panel.current_path()),
            inside_wastebasket: panel.in_wastebasket()
                && !crate::trash::is_top(&panel.current_path()),
            in_recent: panel.showing_recent(),
        };

        for name in WRITING {
            self.set_action_enabled(name, !subject.in_archive);
        }
        // A link can neither lead into an archive nor be made in one; a hard link only on
        // this computer's own disks.
        self.set_action_enabled(action::MAKE_SYMLINK, !subject.in_archive);
        self.set_action_enabled(
            action::MAKE_HARD_LINK,
            !subject.in_archive && !subject.no_hard_links,
        );
        // Shift as the click found it; held afterwards, the menu passes it on.
        self.imp().menu_writable.set(!subject.in_archive);
        self.imp().shift_held.set(shifted);
        self.sync_shift_shows();
        if subject.in_results {
            self.set_action_enabled(action::NEW_FOLDER, false);
        }
        // The chooser takes one file.
        self.set_action_enabled(action::OPEN_WITH_OTHER, entries.len() == 1);

        let applications = applications_for(&entries);
        let menu = gio::Menu::new();
        for section in sections(&subject) {
            let part = gio::Menu::new();
            for line in section {
                match line {
                    Item::Action { action, label, accel, swaps } => {
                        let item = gio::MenuItem::new(Some(&label), Some(&format!("win.{action}")));
                        if let Some(accel) = accel {
                            item.set_attribute_value("accel", Some(&accel.to_variant()));
                        }
                        if swaps {
                            item.set_attribute_value(
                                "hidden-when",
                                Some(&"action-disabled".to_variant()),
                            );
                        }
                        part.append_item(&item);
                    }
                    Item::OpenWith => {
                        part.append_submenu(
                            Some(&tr!("Open with")),
                            &open_with_menu(&applications),
                        );
                    }
                }
            }
            menu.append_section(None, &part);
        }

        panel.popup_context_menu(menu.upcast_ref(), point);
    }

    /// Which of the two deletion items the menu shows: "Delete permanently" while Shift is
    /// held, "Delete" otherwise — each hidden while its action is disabled. Out of an
    /// archive's reach both are disabled, and shown greyed (they do not swap there).
    pub(super) fn sync_delete_items(&self) {
        let imp = self.imp();
        let writable = imp.menu_writable.get();
        let shifted = imp.shift_held.get();
        self.set_action_enabled(action::DELETE, writable && !shifted);
        self.set_action_enabled(action::DELETE_PERMANENTLY, writable && shifted);
    }

    fn set_action_enabled(&self, name: &str, enabled: bool) {
        if let Some(action) = self.lookup_action(name).and_downcast::<gio::SimpleAction>() {
            action.set_enabled(enabled);
        }
    }

    /// "Remove from Recent": the targets off GTK's list of recent files, which the panel
    /// then reads again — the files stay where they are.
    fn forget_recent(&self) {
        let panel = self.active_panel();
        let paths: Vec<PathBuf> = panel.targets().iter().map(FileEntry::path).collect();
        crate::file_panel::forget_recent(&paths);
        panel.refresh();
    }

    /// "Open": one row as Enter opens it. Of several, the files — walking into several
    /// folders at once is not a thing a panel can do. Of more than a few, asked about first:
    /// the item picked by a slip with three hundred pictures marked opened three hundred
    /// windows.
    fn open_selection(&self) {
        let panel = self.active_panel();
        let targets = panel.targets();
        if let [one] = targets.as_slice() {
            return panel.open_entry(one);
        }
        let files: Vec<FileEntry> = targets
            .into_iter()
            .filter(|entry| !entry.is_dir() && !crate::archive::is_archive(&entry.path()))
            .collect();
        if files.len() <= OPENED_AT_ONCE {
            return files.iter().for_each(|entry| panel.open_entry(entry));
        }
        let dialog = crate::ui::question(
            &tr!("Open {n} file?" | "Open {n} files?" % files.len()),
            &tr!("Each will open in its own application, and there may be as many windows."),
        );
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("open", &tr!("Open"))]);
        dialog.set_response_appearance("open", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("open"));
        dialog.set_close_response("cancel");
        dialog.choose(Some(self), gio::Cancellable::NONE, move |answer| {
            if answer == "open" {
                files.iter().for_each(|entry| panel.open_entry(entry));
            }
        });
    }

    /// Hands the selection to the application `id`, all of it in one launch: the
    /// application decides whether that is one window or several.
    fn open_selection_with(&self, id: &str) {
        let Some(application) = gio_unix::DesktopAppInfo::new(id) else {
            debug!(id, "No such application");
            return;
        };
        let paths = self.active_panel().target_paths();
        let files: Vec<gio::File> = paths.iter().map(|path| crate::gfile::file(path)).collect();
        match application.launch(&files, Some(&crate::ui::launch_context(self))) {
            Ok(()) => paths.iter().for_each(|path| crate::open_with::remember(path)),
            Err(error) => {
                debug!(id, %error, "The application would not start");
                self.show_toast(&tr!("Could not start {}", application.name()));
            }
        }
    }

    /// "Other application…": the desktop's own chooser, through the portal.
    fn open_selection_with_other(&self) {
        let Some(path) = self.active_panel().target_paths().into_iter().next() else { return };
        let launcher = gtk::FileLauncher::new(Some(&crate::gfile::file(&path)));
        launcher.set_always_ask(true);
        launcher.launch(
            Some(self),
            gio::Cancellable::NONE,
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |result| {
                    // Closing the chooser is an answer, not a failure.
                    if let Err(error) = result {
                        let dismissed = error.matches(gtk::DialogError::Dismissed)
                            || error.matches(gtk::DialogError::Cancelled)
                            || error.matches(gio::IOErrorEnum::Cancelled);
                        if !dismissed {
                            debug!(%error, "The chooser would not open the file");
                            window.show_toast(&tr!("Could not open the file"));
                        }
                    }
                }
            ),
        );
    }

    /// A found row in the folder it is in, the cursor on it.
    fn show_in_folder(&self) {
        let panel = self.active_panel();
        if let [found] = panel.targets().as_slice() {
            panel.show_item(&found.path());
        }
    }

    /// Shows the selected folder in the other panel.
    fn open_in_other_panel(&self) {
        let (active, other) = self.panels();
        if let [folder] = active.targets().as_slice()
            && folder.is_dir()
        {
            other.navigate_to(&folder.path());
        }
    }

    /// A terminal in the folder the panel stands in.
    pub(super) fn open_terminal_here(&self) {
        self.open_terminal_in(&self.active_panel().current_path());
    }

    /// A terminal in the one selected folder.
    fn open_terminal_in_selection(&self) {
        if let [folder] = self.active_panel().targets().as_slice()
            && folder.is_dir()
        {
            self.open_terminal_in(&folder.path());
        }
    }

    /// A folder that is far away is asked after first, off the main thread: a program is started
    /// in a folder by going there, and the main thread waits for that — for good, with a server
    /// that has stopped answering. The toast that says so has a "Cancel".
    fn open_terminal_in(&self, dir: &std::path::Path) {
        // An administrator's place has no path a shell could start in; the terminal is the
        // user's, in the folder it stands for.
        let folder = crate::admin::local_of(dir).unwrap_or_else(|| dir.to_path_buf());
        if !crate::gfile::is_far(&folder) {
            self.start_terminal(&folder);
            return;
        }
        let (window, asked) = (self.clone(), folder.clone());
        self.look_aside(
            tr!("Opening the terminal..."),
            move |cancellable| crate::gfile::query(&asked, true, cancellable).map(|_| ()),
            move |answer| match answer {
                Some(Ok(())) => window.start_terminal(&folder),
                Some(Err(error)) => {
                    window.show_toast(&tr!("Could not open the folder: {}", error));
                }
                None => {}
            },
        );
    }

    fn start_terminal(&self, folder: &std::path::Path) {
        let setting = self
            .imp()
            .settings
            .get()
            .map(|settings| settings.string(crate::terminal::TERMINAL_KEY).to_string())
            .unwrap_or_default();
        let context = crate::ui::launch_context(self);
        if let Err(message) = crate::terminal::open_in(folder, &setting, &context) {
            self.show_toast(&message);
        }
    }

    /// Puts the targets' paths on the clipboard as the panel shows them — a share as its
    /// address, a folder in an archive through the archive — or, with none (the cursor on
    /// ".."), the folder's own.
    pub(super) fn copy_path(&self) {
        let panel = self.active_panel();
        let mut paths = panel.target_paths();
        if paths.is_empty() {
            paths.push(panel.current_path());
        }
        WidgetExt::clipboard(self).set_text(&path_lines(&paths));
    }
}

/// The "Open with" submenu: the applications, then the chooser.
fn open_with_menu(applications: &[gio::AppInfo]) -> gio::Menu {
    let menu = gio::Menu::new();

    let listed = gio::Menu::new();
    for application in applications {
        let Some(id) = application.id() else { continue };
        let item = gio::MenuItem::new(Some(&application.name()), None);
        item.set_action_and_target_value(
            Some(&format!("win.{}", action::OPEN_WITH)),
            Some(&id.to_variant()),
        );
        if let Some(icon) = application.icon() {
            item.set_icon(&icon);
        }
        listed.append_item(&item);
    }
    menu.append_section(None, &listed);

    let other = gio::Menu::new();
    other.append(
        Some(&tr!("Other application…")),
        Some(&format!("win.{}", action::OPEN_WITH_OTHER)),
    );
    menu.append_section(None, &other);
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The actions of each section, which is what a test can say without the labels'
    /// translation getting in the way.
    fn actions(subject: Subject) -> Vec<Vec<&'static str>> {
        sections(&subject)
            .into_iter()
            .map(|section| {
                section
                    .into_iter()
                    .map(|line| match line {
                        Item::Action { action, .. } => action,
                        Item::OpenWith => "<open with>",
                    })
                    .collect()
            })
            .collect()
    }

    #[test]
    fn a_file_is_opened_viewed_transferred_and_named() {
        assert_eq!(
            actions(Subject { files: 1, ..Subject::default() }),
            vec![
                vec!["open", "<open with>"],
                vec!["view", "edit"],
                vec![
                    "copy-to-other",
                    "move-to-other",
                    "make-symlink",
                    "make-hard-link",
                    "rename",
                    "delete",
                    "delete-permanently"
                ],
                vec!["copy-path", "checksum"],
                vec!["properties"],
            ]
        );
    }

    /// Of files only: what a folder's checksum would be is not a question with one answer.
    #[test]
    fn checksums_are_offered_for_files_and_not_for_folders() {
        let has = |subject: Subject| actions(subject).concat().contains(&"checksum");
        assert!(has(Subject { files: 3, ..Subject::default() }));
        assert!(has(Subject { files: 1, in_archive: true, ..Subject::default() }));
        assert!(has(Subject { files: 1, in_results: true, ..Subject::default() }));
        assert!(!has(Subject { folders: 1, ..Subject::default() }));
        assert!(!has(Subject { files: 1, folders: 1, ..Subject::default() }));
        assert!(!has(Subject::default()));
    }

    #[test]
    fn a_list_of_checksums_is_offered_for_checking_by() {
        let list = actions(Subject { files: 1, checksum_list: true, ..Subject::default() });
        assert_eq!(list[3], ["copy-path", "checksum", "verify-checksums"]);
        let file = actions(Subject { files: 1, ..Subject::default() });
        assert!(!file.concat().contains(&"verify-checksums"));
    }

    #[test]
    fn a_folder_opens_in_the_other_panel_and_is_not_viewed() {
        assert_eq!(
            actions(Subject { folders: 1, ..Subject::default() }),
            vec![
                vec!["open", "<open with>", "open-in-other-panel"],
                vec![
                    "copy-to-other",
                    "move-to-other",
                    "make-symlink",
                    "rename",
                    "delete",
                    "delete-permanently"
                ],
                vec!["copy-path", "terminal-in-folder"],
                vec!["properties"],
            ]
        );
    }

    #[test]
    fn one_folder_or_one_file_is_offered_to_the_administrator() {
        let folder = actions(Subject { folders: 1, as_admin: true, ..Subject::default() });
        assert_eq!(folder[0], ["open", "<open with>", "open-in-other-panel", "open-as-admin"]);
        let file = actions(Subject { files: 1, as_admin: true, ..Subject::default() });
        assert_eq!(file[1], ["view", "edit", "edit-as-admin"]);

        for subject in [
            Subject { folders: 2, as_admin: true, ..Subject::default() },
            Subject { files: 2, as_admin: true, ..Subject::default() },
            Subject { files: 1, folders: 1, as_admin: true, ..Subject::default() },
            Subject { as_admin: true, ..Subject::default() },
            Subject { folders: 1, ..Subject::default() },
            Subject { files: 1, ..Subject::default() },
        ] {
            let menu = actions(subject).concat();
            assert!(
                !menu.contains(&"open-as-admin") && !menu.contains(&"edit-as-admin"),
                "{subject:?}"
            );
        }
    }

    /// A symbolic link to anything; a hard link to files alone, folders being refused it.
    #[test]
    fn a_hard_link_is_offered_only_with_no_folder_among_the_rows() {
        let has = |subject: Subject, wanted| actions(subject).concat().contains(&wanted);
        for subject in [
            Subject { files: 1, ..Subject::default() },
            Subject { files: 3, in_results: true, ..Subject::default() },
        ] {
            assert!(has(subject, "make-symlink") && has(subject, "make-hard-link"), "{subject:?}");
        }
        for subject in [
            Subject { folders: 1, ..Subject::default() },
            Subject { files: 2, folders: 1, ..Subject::default() },
        ] {
            assert!(has(subject, "make-symlink") && !has(subject, "make-hard-link"), "{subject:?}");
        }
        assert!(!has(Subject::default(), "make-symlink"));
    }

    #[test]
    fn two_folders_are_not_opened_in_the_other_panel_or_a_terminal() {
        let menu = actions(Subject { folders: 2, ..Subject::default() });
        assert!(!menu.concat().contains(&"open-in-other-panel"));
        assert!(!menu.concat().contains(&"terminal-in-folder"));
    }

    #[test]
    fn files_and_folders_together_can_still_be_viewed() {
        let menu = actions(Subject { files: 1, folders: 1, ..Subject::default() });
        assert!(menu.concat().contains(&"view"));
        assert!(!menu.concat().contains(&"open-in-other-panel"));
    }

    #[test]
    fn with_nothing_selected_the_menu_is_the_folders() {
        assert_eq!(
            actions(Subject::default()),
            vec![
                vec!["new-folder"],
                vec!["terminal-here", "copy-path"],
                vec!["show-hidden-files"],
                vec!["mark-group", "unmark-group", "invert-marks"],
                vec!["properties"],
            ]
        );
    }

    /// An archive changes what is enabled, not what is offered: a greyed item says the
    /// operation exists and is refused here.
    #[test]
    fn an_archive_offers_the_same_items() {
        let outside = Subject { files: 1, ..Subject::default() };
        let inside = Subject { in_archive: true, ..outside };
        assert_eq!(actions(inside), actions(outside));
    }

    /// The two deletion items, and whether each is shown only while its action is enabled.
    fn deletion(subject: Subject) -> Vec<(&'static str, String, bool)> {
        sections(&subject)
            .concat()
            .into_iter()
            .filter_map(|line| match line {
                Item::Action { action, label, swaps, .. } if action.starts_with("delete") => {
                    Some((action, label, swaps))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn shift_swaps_delete_for_delete_permanently() {
        assert_eq!(
            deletion(Subject { files: 2, ..Subject::default() }),
            [
                ("delete", "Delete".to_owned(), true),
                ("delete-permanently", "Delete permanently".to_owned(), true),
            ]
        );
    }

    /// Where "Delete" deletes permanently anyway, it says so, Shift or none.
    #[test]
    fn with_no_wastebasket_both_say_permanently() {
        assert_eq!(
            deletion(Subject { folders: 1, no_wastebasket: true, ..Subject::default() }),
            [
                ("delete", "Delete permanently".to_owned(), true),
                ("delete-permanently", "Delete permanently".to_owned(), true),
            ]
        );
    }

    /// Greyed in an archive, both: an item hidden while disabled would never show there.
    #[test]
    fn in_an_archive_both_are_shown_and_neither_swaps() {
        let both = deletion(Subject { files: 1, in_archive: true, ..Subject::default() });
        assert_eq!(
            both.iter().map(|(action, _, swaps)| (*action, *swaps)).collect::<Vec<_>>(),
            [("delete", false), ("delete-permanently", false),]
        );
    }

    fn label_of(subject: Subject, wanted: &str) -> Option<String> {
        sections(&subject).concat().into_iter().find_map(|line| match line {
            Item::Action { action, label, .. } if action == wanted => Some(label),
            _ => None,
        })
    }

    /// The ellipsis promises the dialog, and with `copy-at-once` F5 opens none.
    #[test]
    fn the_copy_item_promises_a_dialog_only_where_f5_opens_one() {
        let one = Subject { files: 1, ..Subject::default() };
        assert_eq!(
            label_of(one, action::COPY_TO_OTHER).as_deref(),
            Some("Copy to the other panel…")
        );
        let at_once = Subject { copies_at_once: true, ..one };
        assert_eq!(
            label_of(at_once, action::COPY_TO_OTHER).as_deref(),
            Some("Copy to the other panel")
        );
    }

    /// The same for F6 and `move-at-once`, each item following its own setting.
    #[test]
    fn the_move_item_promises_a_dialog_only_where_f6_opens_one() {
        let one = Subject { files: 1, ..Subject::default() };
        assert_eq!(
            label_of(one, action::MOVE_TO_OTHER).as_deref(),
            Some("Move to the other panel…")
        );
        let at_once = Subject { moves_at_once: true, ..one };
        assert_eq!(
            label_of(at_once, action::MOVE_TO_OTHER).as_deref(),
            Some("Move to the other panel")
        );
        assert_eq!(
            label_of(at_once, action::COPY_TO_OTHER).as_deref(),
            Some("Copy to the other panel…")
        );
    }

    #[test]
    fn a_found_row_is_shown_in_its_folder() {
        let found = actions(Subject { files: 1, in_results: true, ..Subject::default() });
        assert_eq!(found[0], vec!["open", "<open with>", "show-in-folder"]);
        let folder = actions(Subject { folders: 1, in_results: true, ..Subject::default() });
        assert_eq!(folder[0], vec!["open", "<open with>", "open-in-other-panel", "show-in-folder"]);
        let two = actions(Subject { files: 2, in_results: true, ..Subject::default() });
        assert!(!two.concat().contains(&"show-in-folder"));
        assert!(
            !actions(Subject { files: 1, ..Subject::default() })
                .concat()
                .contains(&"show-in-folder")
        );
    }

    #[test]
    fn every_action_in_the_menu_is_one_the_window_installs() {
        let installed = [
            action::OPEN,
            action::OPEN_IN_OTHER_PANEL,
            action::VIEW,
            action::EDIT,
            action::COPY_TO_OTHER,
            action::MOVE_TO_OTHER,
            action::MAKE_SYMLINK,
            action::MAKE_HARD_LINK,
            action::RENAME,
            action::DELETE,
            action::DELETE_PERMANENTLY,
            action::NEW_FOLDER,
            action::COPY_PATH,
            action::CHECKSUM,
            action::VERIFY_CHECKSUMS,
            action::TERMINAL_HERE,
            action::TERMINAL_IN_FOLDER,
            action::PROPERTIES,
            action::SHOW_HIDDEN,
            action::SHOW_IN_FOLDER,
            action::MARK_GROUP,
            action::UNMARK_GROUP,
            action::INVERT_MARKS,
        ];
        let subjects = [
            Subject::default(),
            Subject { files: 1, ..Subject::default() },
            Subject { folders: 1, ..Subject::default() },
            Subject { files: 1, in_results: true, ..Subject::default() },
            Subject { files: 1, checksum_list: true, ..Subject::default() },
        ];
        for subject in subjects {
            for name in actions(subject).concat() {
                assert!(
                    name == "<open with>" || installed.contains(&name),
                    "{name} is not installed"
                );
            }
        }
    }

    #[test]
    fn only_applications_that_open_every_type_are_offered() {
        let lists = vec![
            vec!["editor".to_string(), "viewer".to_string(), "browser".to_string()],
            vec!["browser".to_string(), "editor".to_string()],
        ];
        assert_eq!(common_to_all(&lists), vec!["editor", "browser"]);
    }

    #[test]
    fn one_type_offers_all_of_its_applications_in_order() {
        let lists = vec![vec!["b".to_string(), "a".to_string()]];
        assert_eq!(common_to_all(&lists), vec!["b", "a"]);
        assert!(common_to_all(&[]).is_empty());
    }

    #[test]
    fn paths_go_one_a_line() {
        let paths = [PathBuf::from("/home/u/a.txt"), PathBuf::from("/home/u/b c.txt")];
        assert_eq!(path_lines(&paths), "/home/u/a.txt\n/home/u/b c.txt");
        assert_eq!(path_lines(&paths[..1]), "/home/u/a.txt");
    }

    #[test]
    fn in_the_wastebasket_an_item_is_put_back_or_deleted_for_good_and_nothing_else() {
        let menu = actions(Subject { files: 1, wastebasket: true, ..Subject::default() });
        assert_eq!(
            menu,
            [
                vec!["open", "<open with>"],
                vec!["view"],
                vec!["restore-from-wastebasket", "delete", "delete-permanently"],
                vec!["copy-path", "checksum"],
                vec!["properties"],
            ]
        );
        // Either deletion says it is for good.
        let deletions: Vec<String> =
            sections(&Subject { files: 1, wastebasket: true, ..Subject::default() })
                .concat()
                .into_iter()
                .filter_map(|line| match line {
                    Item::Action { action, label, .. } if action.starts_with("delete") => {
                        Some(label)
                    }
                    _ => None,
                })
                .collect();
        assert_eq!(deletions.len(), 2);
        assert!(deletions.iter().all(|label| label == "Delete permanently"));
    }

    #[test]
    fn inside_a_folder_of_the_wastebasket_things_are_only_looked_at() {
        let menu = actions(Subject { files: 1, inside_wastebasket: true, ..Subject::default() });
        let all = menu.concat();
        for writing in [
            "restore-from-wastebasket",
            "delete",
            "rename",
            "copy-to-other",
            "make-symlink",
            "edit",
        ] {
            assert!(!all.contains(&writing), "{writing}");
        }
        assert!(all.contains(&"view") && all.contains(&"properties"));
    }

    #[test]
    fn the_wastebasket_itself_is_emptied_from_its_menu_and_nothing_is_made_there() {
        let top = actions(Subject { wastebasket: true, ..Subject::default() }).concat();
        assert!(top.contains(&"empty-wastebasket"));
        assert!(!top.contains(&"new-folder") && !top.contains(&"terminal-here"));
        let inside = actions(Subject { inside_wastebasket: true, ..Subject::default() }).concat();
        assert!(!inside.contains(&"empty-wastebasket") && !inside.contains(&"new-folder"));
    }

    #[test]
    fn a_recent_file_can_be_taken_off_the_list() {
        let recent =
            actions(Subject { files: 2, in_results: true, in_recent: true, ..Subject::default() });
        assert!(recent.concat().contains(&"remove-from-recent"));
        let found = actions(Subject { files: 2, in_results: true, ..Subject::default() });
        assert!(!found.concat().contains(&"remove-from-recent"));
    }
}
