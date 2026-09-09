use gtk::prelude::*;
use gtk::{ApplicationWindow, Box, Orientation, Window};
use std::rc::Rc;
use std::path::Path;
use tr::tr;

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
    // Shows the file-replacement dialog
    pub(crate) fn show_replace_dialog<F>(
        parent_window: &ApplicationWindow,
        source_path: &Path,
        target_path: &Path,
        operation: ConflictOperation,
        show_replace_all: bool,
        callback: F,
    ) where
        F: Fn(ReplaceDecision) + 'static,
    {
        let target_name = target_path.file_name().unwrap_or_default().to_string_lossy();

        let dialog_window = Window::builder()
            .transient_for(parent_window)
            .modal(true)
            .title(operation.title())
            .default_width(600)
            .default_height(350)
            .resizable(false)
            .build();

        // The main container
        let main_box = Box::new(Orientation::Vertical, 16);
        main_box.set_margin_top(20);
        main_box.set_margin_bottom(20);
        main_box.set_margin_start(20);
        main_box.set_margin_end(20);

        // The heading, with a warning icon
        let header_box = Box::new(Orientation::Horizontal, 12);

        let warning_icon = gtk::Image::new();
        warning_icon.set_icon_name(Some("dialog-warning-symbolic"));
        warning_icon.set_pixel_size(32);

        // File or folder? Each branch carries a whole sentence of its own. Composing
        // one from a noun and a predicate would leave the translator unable to make
        // them agree.
        //
        // Measured without following links: a link is its own kind of object, and
        // describing one as the folder it points at names the wrong thing entirely.
        let is_directory = source_path
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir());

        // Merging is only meaningful when there is a directory on both sides, and only
        // for a copy. Moving a folder onto an existing one goes through `rename`, which
        // refuses a non-empty destination outright — there is no merge to offer.
        let can_merge = is_directory
            && matches!(operation, ConflictOperation::Copy)
            && target_path
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_dir());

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
            tr!("A folder named \"{}\" already exists in the target folder.\n\nWhat do you want to do?", target_name)
        } else {
            tr!("A file named \"{}\" already exists in the target folder.\n\nWhat do you want to do?", target_name)
        };
        let desc_label = gtk::Label::new(Some(&description));
        desc_label.set_halign(gtk::Align::Start);
        desc_label.set_wrap(true);
        main_box.append(&desc_label);

        // Details of the files or folders
        let info_frame_title = if is_directory { tr!("Folder details") } else { tr!("File details") };
        let files_frame = gtk::Frame::new(Some(&info_frame_title));
        let files_box = Box::new(Orientation::Vertical, 12);
        files_box.set_margin_top(12);
        files_box.set_margin_bottom(12);
        files_box.set_margin_start(16);
        files_box.set_margin_end(16);

        // The source object
        let source_box = Box::new(Orientation::Vertical, 4);
        let source_title_text = if is_directory { tr!("Source folder:") } else { tr!("Source file:") };
        let source_title = gtk::Label::new(Some(&source_title_text));
        source_title.add_css_class("heading");
        source_title.set_halign(gtk::Align::Start);

        let source_path_label = gtk::Label::new(Some(&source_path.display().to_string()));
        source_path_label.add_css_class("monospace");
        source_path_label.set_halign(gtk::Align::Start);
        source_path_label.set_wrap(true);
        source_path_label.set_selectable(true);

        // Extra details of the source object
        let source_info = Self::get_file_info(source_path);
        let source_info_label = gtk::Label::new(Some(&source_info));
        source_info_label.add_css_class("caption");
        source_info_label.set_halign(gtk::Align::Start);

        source_box.append(&source_title);
        source_box.append(&source_path_label);
        source_box.append(&source_info_label);
        files_box.append(&source_box);

        // The object already there
        let target_box = Box::new(Orientation::Vertical, 4);
        let target_title_text = if is_directory { tr!("Existing folder:") } else { tr!("Existing file:") };
        let target_title = gtk::Label::new(Some(&target_title_text));
        target_title.add_css_class("heading");
        target_title.set_halign(gtk::Align::Start);

        let target_path_label = gtk::Label::new(Some(&target_path.display().to_string()));
        target_path_label.add_css_class("monospace");
        target_path_label.set_halign(gtk::Align::Start);
        target_path_label.set_wrap(true);
        target_path_label.set_selectable(true);

        // Extra details of the object already there
        let target_info = Self::get_file_info(target_path);
        let target_info_label = gtk::Label::new(Some(&target_info));
        target_info_label.add_css_class("caption");
        target_info_label.set_halign(gtk::Align::Start);

        target_box.append(&target_title);
        target_box.append(&target_path_label);
        target_box.append(&target_info_label);
        files_box.append(&target_box);

        files_frame.set_child(Some(&files_box));
        main_box.append(&files_frame);

        // Buttons
        let button_box = Box::new(Orientation::Horizontal, 6);
        button_box.set_halign(gtk::Align::End);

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

        button_box.append(&replace_button);

        // The "Replace all" button is added only when asked for (BEFORE the dialog
        // gets its content)
        let replace_all_button = if show_replace_all {
            let button = gtk::Button::with_label(&tr!("Replace all"));
            button.add_css_class("destructive-action");
            button_box.append(&button);
            Some(button)
        } else {
            None
        };

        main_box.append(&button_box);
        dialog_window.set_child(Some(&main_box));

        // What the buttons do
        let dialog_clone = dialog_window.clone();
        let callback_clone = Rc::new(callback);

        // Wire up the "Replace all" button when there is one
        if let Some(replace_all_btn) = replace_all_button {
            let callback_for_replace_all = callback_clone.clone();
            let dialog_for_replace_all = dialog_clone.clone();
            replace_all_btn.connect_clicked(move |_| {
                callback_for_replace_all(ReplaceDecision::ReplaceAll);
                dialog_for_replace_all.close();
            });
        }

        let callback_for_cancel = callback_clone.clone();
        let dialog_for_cancel = dialog_clone.clone();
        cancel_button.connect_clicked(move |_| {
            callback_for_cancel(ReplaceDecision::Cancel);
            dialog_for_cancel.close();
        });

        let callback_for_skip = callback_clone.clone();
        let dialog_for_skip = dialog_clone.clone();
        skip_button.connect_clicked(move |_| {
            callback_for_skip(ReplaceDecision::Skip);
            dialog_for_skip.close();
        });

        if let Some(merge_btn) = merge_button {
            let callback_for_merge = callback_clone.clone();
            let dialog_for_merge = dialog_clone.clone();
            merge_btn.connect_clicked(move |_| {
                callback_for_merge(ReplaceDecision::Merge);
                dialog_for_merge.close();
            });
        }

        let callback_for_replace = callback_clone.clone();
        let dialog_for_replace = dialog_clone.clone();
        replace_button.connect_clicked(move |_| {
            callback_for_replace(ReplaceDecision::Replace);
            dialog_for_replace.close();
        });

        dialog_window.present();
        cancel_button.grab_focus();
    }
}
