// SPDX-License-Identifier: GPL-3.0-or-later

//! The keyboard-shortcuts window.
//!
//! GTK draws this one itself. `GtkShortcutsWindow` arranges the groups in columns and
//! spreads them over pages when they stop fitting, renders every accelerator through
//! `GtkShortcutLabel` — so `<Alt>Left` comes out as the platform's own "Alt + ←", with
//! the key names translated by GTK — and brings its own search. All of that used to be
//! hand-built here out of boxes, frames and monospace labels.
//!
//! **The sections are built in code, not in markup.** The documented way is a
//! `GtkBuilder` file, and that is why `gtk_shortcuts_window_add_section()` and its two
//! companions did not exist before GTK 4.14 — bindings had no way to fill the window in
//! at all. They do exist now, and going through them keeps the strings in Rust next to
//! the `tr!` calls that already hold the same wording for the toolbar. A `.blp` route
//! would mean a second template loaded through a builder of its own, for a tree with no
//! signals and no template children to bind.
//!
//! **It is installed as the window's help overlay** rather than presented from an
//! action of our own: `gtk_application_window_set_help_overlay()` installs the
//! `win.show-help-overlay` action the menu item is bound to, keeps one instance alive
//! across openings instead of building a new window each time, and destroys it together
//! with the main window.

use gtk::prelude::*;
use gtk::{Application, ShortcutsGroup, ShortcutsSection, ShortcutsShortcut, ShortcutsWindow};
use tr::tr;

use super::AppWindow;

/// What opens the window from the keyboard: the binding GNOME applications use for it.
/// It is listed in the window itself, which is the only place it can be discovered.
const HELP_OVERLAY_ACCEL: &str = "<Control>question";

impl AppWindow {
    /// Builds the shortcuts window and hands it to GTK.
    ///
    /// Takes the `Application` for the accelerator, so this runs from `AppWindow::new`
    /// rather than from `constructed`, where there is no application yet.
    pub(crate) fn install_help_overlay(&self, app: &Application) {
        // One section. The window puts a view switcher in its header as soon as there
        // are several, and a file manager has no modes to split the list by.
        // Eighteen lines a column, not GTK's fifteen, a group's title counting as one: the
        // groups are thirty-six lines, two full columns, and one page. At fifteen the
        // general group had a second page to itself, and with the marks' added GTK filled
        // two pages in an order of its own, the navigation off the first.
        let section = ShortcutsSection::builder()
            .section_name("shortcuts")
            .title(tr!("Shortcuts"))
            .max_height(18)
            .build();

        section.add_group(&group(
            &tr!("File operations"),
            &[
                ("F2", tr!("Rename"), tr!("Rename the file or folder")),
                ("F3", tr!("View"), tr!("Open the file in the viewer")),
                ("F4", tr!("Edit"), tr!("Open the file in the editor")),
                ("F5", tr!("Copy"), tr!("Copy to the opposite panel")),
                ("F6", tr!("Move"), tr!("Move to the opposite panel")),
                ("F7", tr!("New folder"), tr!("Create a new folder")),
                ("F8", tr!("Delete"), tr!("Move to the wastebasket")),
                (
                    "<Control>z",
                    tr!("Undo"),
                    tr!("Undo the last file operation"),
                ),
                (
                    "Menu <Shift>F10",
                    tr!("Context menu"),
                    tr!("The menu of the marked files or the one under the cursor, or of the folder"),
                ),
                (
                    super::COPY_PATH_ACCEL,
                    tr!("Copy the path"),
                    tr!("Copy the paths of the marked files or the one under the cursor, or the folder's"),
                ),
                (
                    "<Alt>Return <Control>i",
                    tr!("Properties"),
                    tr!("The properties of the marked files or the one under the cursor, or of the folder"),
                ),
            ],
        ));

        // The marks' keys, Total Commander's. The mouse's — Ctrl+click, Shift+click and the
        // middle button — are no accelerators, and the window shows none of them. Three
        // lines, under the file operations, and the general group under them: the first
        // column is then eighteen lines and so is the second (see `max_height` above). Room
        // for a fourth would have taken twenty, and a window a thousand pixels high.
        section.add_group(&group(
            &tr!("Marks"),
            &[
                (
                    "Insert space",
                    tr!("Mark"),
                    tr!("Mark the file under the cursor, or unmark it, and go down a row"),
                ),
                (
                    "<Shift>Down <Shift>Up",
                    tr!("Mark on the way"),
                    tr!("Mark what the cursor passes, with the arrows, Page Up, Page Down, Home or End"),
                ),
                (
                    "<Control>a <Control><Shift>a",
                    tr!("Mark all, unmark all"),
                    tr!("Mark every file in the panel, or take the marks off them"),
                ),
            ],
        ));

        // At the head of the second column: after the navigation it pushed the sorting into
        // a third column — a second page.
        section.add_group(&group(
            &tr!("General"),
            &[(
                HELP_OVERLAY_ACCEL,
                tr!("Keyboard Shortcuts"),
                tr!("Show this window"),
            )],
        ));

        section.add_group(&group(
            &tr!("Search"),
            &[
                (
                    "<Control>f <Alt>F7",
                    tr!("Find files"),
                    tr!("Search the tree under the panel's folder, the results in the panel"),
                ),
                (
                    "Escape",
                    tr!("Stop the search"),
                    tr!("Stop a search under way, keeping what it has found"),
                ),
            ],
        ));

        section.add_group(&group(
            &tr!("Navigation"),
            &[
                (
                    "Tab",
                    tr!("Switch panel"),
                    tr!("Switch between the left and right panels"),
                ),
                (
                    "<Control>h",
                    tr!("Hidden files"),
                    tr!("Show or hide hidden files"),
                ),
                (
                    "<Alt>Left",
                    tr!("Back in history"),
                    tr!("Go to the previous folder in the navigation history"),
                ),
                (
                    "<Alt>Right",
                    tr!("Forward in history"),
                    tr!("Go to the next folder in the navigation history"),
                ),
                (
                    "<Control>l <Alt>d",
                    tr!("Go to a location"),
                    tr!("Type a path or a server address into the path entry"),
                ),
                (
                    "slash asciitilde",
                    tr!("Start a path"),
                    tr!("Typed in the file list, starts a path in the path entry"),
                ),
                (
                    "Escape",
                    tr!("Leave the path entry"),
                    tr!("Show where the panel is again and return to the file list"),
                ),
                (
                    super::HISTORY_ACCEL,
                    tr!("History"),
                    tr!("Show the folders visited"),
                ),
                (
                    "F9",
                    tr!("Terminal"),
                    tr!("Open a terminal in the panel's folder"),
                ),
            ],
        ));

        section.add_group(&group(
            &tr!("Sorting"),
            &[
                (
                    "<Control>F3",
                    tr!("By name"),
                    tr!("Sort the panel by name; again to turn the order round"),
                ),
                (
                    "<Control>F4",
                    tr!("By type"),
                    tr!("Sort the panel by type; again to turn the order round"),
                ),
                (
                    "<Control>F5",
                    tr!("By date"),
                    tr!("Sort the panel by date, newest first; again to turn the order round"),
                ),
                (
                    "<Control>F6",
                    tr!("By size"),
                    tr!("Sort the panel by size, largest first; again to turn the order round"),
                ),
            ],
        ));


        // GTK builds the header itself and puts its own translation of the title in it,
        // but it never sets the window's title — which leaves the entry in the window
        // list, in alt-tab and in the accessibility tree nameless. So we set one.
        let overlay = ShortcutsWindow::builder()
            .title(tr!("Keyboard Shortcuts"))
            .build();
        // add_section, not set_child: the window keeps its children in a stack of its
        // own and set_child would replace the whole thing.
        overlay.add_section(&section);

        // Takes ownership: the window destroys the overlay with itself, and installs
        // the win.show-help-overlay action that both the menu and the accelerator use.
        self.set_help_overlay(Some(&overlay));
        app.set_accels_for_action("win.show-help-overlay", &[HELP_OVERLAY_ACCEL]);
    }
}

/// One titled group, holding the shortcuts in the order given.
///
/// The accelerators are in `gtk_accelerator_parse` syntax — `<Control>h`, not `Ctrl+H`.
/// GTK parses them and produces the label itself, which is what keeps the key names
/// translated and the modifier order right for the platform.
fn group(title: &str, shortcuts: &[(&str, String, String)]) -> ShortcutsGroup {
    let group = ShortcutsGroup::builder().title(title).build();

    for (accelerator, title, subtitle) in shortcuts {
        group.add_shortcut(
            &ShortcutsShortcut::builder()
                .accelerator(*accelerator)
                .title(title.as_str())
                .subtitle(subtitle.as_str())
                .build(),
        );
    }

    group
}
