// SPDX-License-Identifier: GPL-3.0-or-later

use gtk::prelude::*;
use gtk::{ApplicationWindow, gio};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::path::Path;
use tr::tr;

use crate::transfer_look::Looked;

use super::AppWindow;

/// Which operation ran into the conflict.
///
/// A value rather than the name of the operation as text: a sentence built around a word the
/// caller supplies only works in a language where the word does not change its shape there.
/// Russian is not one, and neither are most others.
#[derive(Debug, Clone, Copy)]
pub(crate) enum ConflictOperation {
    Copy,
    Move,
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

/// The question's answers.
const CANCEL: &str = "cancel";
const SKIP: &str = "skip";
const MERGE: &str = "merge";
const REPLACE: &str = "replace";
const REPLACE_ALL: &str = "replace-all";

impl AppWindow {
    /// The question about one conflict: `item` meets something at `target_path`. Both sides
    /// are described as they were looked at before the questions began
    /// ([`crate::transfer_look`]) — nothing here asks the disk, this is the main thread.
    ///
    /// `callback` carries the whole walk — the selection still to be dealt with, every decision
    /// taken so far, the panels — so it hears of every way out: Escape and the window manager's
    /// X are "Cancel" ([`crate::ui::question`]). Dropped, it took the copy with it: nothing
    /// copied, no toast, and not a line in the log. It is called once the question is gone, as
    /// it may open the progress window: shown over a modal window that is still up, and closed
    /// again at once, that left Mutter dimming the main window with nothing on top of it.
    pub(crate) fn show_replace_dialog(
        parent_window: &ApplicationWindow,
        item: &Looked,
        target_path: &Path,
        operation: ConflictOperation,
        show_replace_all: bool,
        callback: impl FnOnce(ReplaceDecision) + 'static,
    ) {
        let target_name = target_path.file_name().unwrap_or_default().to_string_lossy();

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

        // "Replace" was offered all the same, and always ended in "No such file or directory":
        // the folder was moved aside with what was to take its place.
        let can_replace = !item.holds_a_source;

        let heading = if is_directory {
            tr!("The folder already exists")
        } else {
            tr!("The file already exists")
        };
        let mut body = if is_directory {
            tr!("A folder named \"{}\" already exists in the target folder.", target_name)
        } else {
            tr!("A file named \"{}\" already exists in the target folder.", target_name)
        };
        if !can_replace {
            body.push_str("\n\n");
            body.push_str(&match operation {
                ConflictOperation::Copy => {
                    tr!("The folder cannot be replaced: what is being copied is inside it.")
                }
                ConflictOperation::Move => {
                    tr!("The folder cannot be replaced: what is being moved is inside it.")
                }
            });
        }

        let dialog = crate::ui::question(&heading, &body);
        dialog.add_responses(&[(CANCEL, &tr!("Cancel")), (SKIP, &tr!("Skip"))]);
        // Merging keeps what is already in the folder, so it comes before the
        // destructive answer and is the one suggested.
        if can_merge {
            dialog.add_response(MERGE, &tr!("Merge"));
            dialog.set_response_appearance(MERGE, adw::ResponseAppearance::Suggested);
        }
        if can_replace {
            dialog.add_response(REPLACE, &tr!("Replace"));
            dialog.set_response_appearance(REPLACE, adw::ResponseAppearance::Destructive);
        }
        // It answers for conflicts of this one kind, and says which: pressed on a file it used
        // to take whole folders away further down the list, and nothing on the button told it
        // would. The kinds here are the same on both sides — a folder meeting a file is refused
        // before any question.
        if show_replace_all && can_replace {
            let label =
                if is_directory { tr!("Replace all folders") } else { tr!("Replace all files") };
            dialog.add_response(REPLACE_ALL, &label);
            dialog.set_response_appearance(REPLACE_ALL, adw::ResponseAppearance::Destructive);
        }
        dialog.set_default_response(Some(CANCEL));
        dialog.set_close_response(CANCEL);

        let (source_title, target_title) = if is_directory {
            (tr!("Source folder"), tr!("Existing folder"))
        } else {
            (tr!("Source file"), tr!("Existing file"))
        };
        let sides = adw::PreferencesGroup::new();
        sides.add(&side(&source_title, &item.source, item.source_info.as_ref()));
        sides.add(&side(&target_title, target_path, item.there.as_ref()));
        crate::ui::widen(&sides);
        dialog.set_extra_child(Some(&sides));
        // libadwaita 1.5 gives the keyboard to the first path, which can be selected.
        dialog.set_focus(dialog.default_widget().as_ref());

        dialog.clone().choose(Some(parent_window), gio::Cancellable::NONE, move |response| {
            callback(match response.as_str() {
                SKIP => ReplaceDecision::Skip,
                MERGE => ReplaceDecision::Merge,
                REPLACE => ReplaceDecision::Replace,
                REPLACE_ALL => ReplaceDecision::ReplaceAll,
                _ => ReplaceDecision::Cancel,
            });
        });
    }
}

/// One of the two that meet: where it is, how large and of when.
fn side(title: &str, path: &Path, info: Option<&crate::gfile::Info>) -> adw::ActionRow {
    let place = crate::utils::format_path_for_display(path);
    let row = adw::ActionRow::builder()
        .title(title)
        // A path is no markup.
        .use_markup(false)
        .subtitle(format!("{place}\n{}", AppWindow::details_of(info)))
        .subtitle_selectable(true)
        // Nothing to press in it.
        .focusable(false)
        .build();
    row.add_css_class("property");
    row
}
