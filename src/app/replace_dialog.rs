// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{ApplicationWindow, Box, Orientation};
use std::path::Path;
use std::rc::Rc;
use tr::tr;

use crate::transfer_look::Looked;
use crate::ui;

use super::AppWindow;

/// Which operation ran into the conflict.
///
/// A value rather than the name of the operation as text. The title used to be built
/// as "Конфликт при " + a word supplied by the caller, which only works in a language
/// where a noun does not change shape when it follows a preposition. Russian is not
/// one, and neither are most others.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ConflictOperation {
    Copy,
    Move,
}

impl ConflictOperation {
    fn title(self) -> String {
        match self {
            Self::Copy => tr!("Conflict while copying"),
            Self::Move => tr!("Conflict while moving"),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum ReplaceDecision {
    Replace,
    /// Directories only: keep what is already there and add to it.
    Merge,
    Skip,
    Cancel,
    ReplaceAll,
}

impl AppWindow {
    /// The question about one conflict: `item` meets something at `target_path`. Both sides
    /// are described as they were looked at before the questions began
    /// ([`crate::transfer_look`]) — nothing here asks the disk, this is the main thread.
    pub(crate) fn show_replace_dialog<F>(
        parent_window: &ApplicationWindow,
        item: &Looked,
        target_path: &Path,
        operation: ConflictOperation,
        show_replace_all: bool,
        callback: F,
    ) where
        F: Fn(ReplaceDecision) + 'static,
    {
        let source_path = item.source.as_path();
        let target_name = target_path.file_name().unwrap_or_default().to_string_lossy();

        let dialog_window = ui::dialog_window(parent_window, &operation.title(), 600, 350);

        // The main container. Roomier than the other dialogs: this one asks a question
        // and shows two objects side by side.
        let main_box = ui::content_box();
        main_box.set_spacing(16);

        // The heading, with a warning icon
        let header_box = Box::new(Orientation::Horizontal, 12);

        let warning_icon = gtk::Image::new();
        warning_icon.set_icon_name(Some("dialog-warning-symbolic"));
        warning_icon.set_pixel_size(32);

        // File or folder? Each branch carries a whole sentence of its own. Composing
        // one from a noun and a predicate would leave the translator unable to make
        // them agree.
        //
        // Looked at without following links: a link is its own kind of object, and
        // describing one as the folder it points at names the wrong thing entirely.
        let is_directory = item.source_is_dir();

        // Merging is meaningful whenever there is a real directory on both sides. It used
        // to be offered for a copy only, because a move went through `rename`, which
        // refuses a non-empty destination outright; a move now falls back to copy+delete
        // for this one answer, so the button means the same thing in both operations.
        let can_merge = is_directory && item.target_is_dir();

        let heading = if is_directory {
            tr!("The folder already exists")
        } else {
            tr!("The file already exists")
        };
        let title_label = gtk::Label::new(Some(&heading));
        title_label.add_css_class("heading");
        title_label.set_halign(gtk::Align::Start);

        header_box.append(&warning_icon);
        header_box.append(&title_label);
        main_box.append(&header_box);

        // What the conflict is
        let description = if is_directory {
            tr!(
                "A folder named \"{}\" already exists in the target folder.\n\nWhat do you want to do?",
                target_name
            )
        } else {
            tr!(
                "A file named \"{}\" already exists in the target folder.\n\nWhat do you want to do?",
                target_name
            )
        };
        let desc_label = gtk::Label::new(Some(&description));
        desc_label.set_halign(gtk::Align::Start);
        desc_label.set_wrap(true);
        main_box.append(&desc_label);

        // Details of the files or folders
        let info_frame_title =
            if is_directory { tr!("Folder details") } else { tr!("File details") };
        let files_box = Box::new(Orientation::Vertical, 12);

        // The source object
        let source_box = Box::new(Orientation::Vertical, 4);
        let source_title_text =
            if is_directory { tr!("Source folder:") } else { tr!("Source file:") };
        let source_title = gtk::Label::new(Some(&source_title_text));
        source_title.add_css_class("heading");
        source_title.set_halign(gtk::Align::Start);

        let source_path_label =
            gtk::Label::new(Some(&crate::utils::format_path_for_display(source_path)));
        source_path_label.add_css_class("monospace");
        source_path_label.set_halign(gtk::Align::Start);
        source_path_label.set_wrap(true);
        source_path_label.set_selectable(true);

        // Extra details of the source object
        let source_info = Self::details_of(item.source_info.as_ref());
        let source_info_label = gtk::Label::new(Some(&source_info));
        source_info_label.add_css_class("caption");
        source_info_label.set_halign(gtk::Align::Start);

        source_box.append(&source_title);
        source_box.append(&source_path_label);
        source_box.append(&source_info_label);
        files_box.append(&source_box);

        // The object already there
        let target_box = Box::new(Orientation::Vertical, 4);
        let target_title_text =
            if is_directory { tr!("Existing folder:") } else { tr!("Existing file:") };
        let target_title = gtk::Label::new(Some(&target_title_text));
        target_title.add_css_class("heading");
        target_title.set_halign(gtk::Align::Start);

        let target_path_label =
            gtk::Label::new(Some(&crate::utils::format_path_for_display(target_path)));
        target_path_label.add_css_class("monospace");
        target_path_label.set_halign(gtk::Align::Start);
        target_path_label.set_wrap(true);
        target_path_label.set_selectable(true);

        // Extra details of the object already there
        let target_info = Self::details_of(item.there.as_ref());
        let target_info_label = gtk::Label::new(Some(&target_info));
        target_info_label.add_css_class("caption");
        target_info_label.set_halign(gtk::Align::Start);

        target_box.append(&target_title);
        target_box.append(&target_path_label);
        target_box.append(&target_info_label);
        files_box.append(&target_box);

        main_box.append(&ui::framed(&info_frame_title, &files_box));

        // "Replace" was offered all the same, and always ended in "No such file or directory":
        // the folder was moved aside with what was to take its place.
        let can_replace = !item.holds_a_source;
        if !can_replace {
            let why = gtk::Label::new(Some(&match operation {
                ConflictOperation::Copy => {
                    tr!("The folder cannot be replaced: what is being copied is inside it.")
                }
                ConflictOperation::Move => {
                    tr!("The folder cannot be replaced: what is being moved is inside it.")
                }
            }));
            why.set_halign(gtk::Align::Start);
            why.set_wrap(true);
            main_box.append(&why);
        }

        // Buttons
        let button_box = ui::button_row();

        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        let skip_button = gtk::Button::with_label(&tr!("Skip"));
        let replace_button = gtk::Button::with_label(&tr!("Replace"));
        replace_button.add_css_class("destructive-action");

        button_box.append(&cancel_button);
        button_box.append(&skip_button);

        // Merging keeps what is already in the folder, so it comes before the
        // destructive answer and is the one suggested.
        let merge_button = if can_merge {
            let button = gtk::Button::with_label(&tr!("Merge"));
            button.add_css_class("suggested-action");
            button_box.append(&button);
            Some(button)
        } else {
            None
        };

        if can_replace {
            button_box.append(&replace_button);
        }

        // The "Replace all" button is added only when asked for (BEFORE the dialog
        // gets its content). It answers for conflicts of this one kind, and says which:
        // pressed on a file it used to take whole folders away further down the list, and
        // nothing on the button told it would. The kinds here are the same on both sides —
        // a folder meeting a file is refused before any question.
        let replace_all_button = if show_replace_all && can_replace {
            let label =
                if is_directory { tr!("Replace all folders") } else { tr!("Replace all files") };
            let button = gtk::Button::with_label(&label);
            button.add_css_class("destructive-action");
            button_box.append(&button);
            Some(button)
        } else {
            None
        };

        main_box.append(&button_box);
        dialog_window.set_child(Some(&main_box));

        // What the buttons do
        // Every way out of this window goes through one answer that fires exactly once.
        //
        // The window closing is itself an answer — the user shutting the question down
        // is cancelling it — and without `answer_once` wiring that up would fire a
        // second time behind whichever button had just been pressed, because every
        // button answers and then calls `close()`. It also settles a bug that was
        // already here: `callback` is an `Fn`, so a double click used to be able to
        // start two operations.
        //
        // This is the one dialog where losing the answer loses work. The callback
        // carries the whole walk: the selection still to be dealt with, every decision
        // taken so far, and the panels. Closing the window used to drop all of it —
        // nothing copied, nothing moved, no toast, and not a line in the log.
        //
        // A button answers only *after* the window is gone. The answer can open the
        // progress window, and a completed copy closes that again straight away: shown
        // while this modal window was still up and then closed before the compositor
        // had mapped it, it left Mutter dimming the main window with nothing on top of
        // it — the window looked frozen after every "Replace". So the button closes
        // first, and the close request, told a button is on its way, stays silent.
        let answer = Rc::new(crate::ui::answer_once(callback));
        let answered_by_button = Rc::new(std::cell::Cell::new(false));

        for (button, decision) in [
            (Some(cancel_button.clone()), ReplaceDecision::Cancel),
            (Some(skip_button), ReplaceDecision::Skip),
            (Some(replace_button), ReplaceDecision::Replace),
            (merge_button, ReplaceDecision::Merge),
            (replace_all_button, ReplaceDecision::ReplaceAll),
        ] {
            let Some(button) = button else { continue };
            let answer = Rc::clone(&answer);
            let answered_by_button = Rc::clone(&answered_by_button);
            let dialog = dialog_window.clone();
            button.connect_clicked(move |_| {
                answered_by_button.set(true);
                dialog.close();
                answer(decision);
            });
        }

        let answer_on_close = Rc::clone(&answer);
        dialog_window.connect_close_request(move |_| {
            if !answered_by_button.get() {
                answer_on_close(ReplaceDecision::Cancel);
            }
            gtk::glib::Propagation::Proceed
        });

        dialog_window.present();
        cancel_button.grab_focus();
    }
}
