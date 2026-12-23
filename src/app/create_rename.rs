// SPDX-License-Identifier: GPL-3.0-or-later

//! F7 and F2: a name asked for in a question of libadwaita's — the one kind of question
//! here — judged as it is typed, then made through the backend, asynchronously.
//!
//! The line under the field says why the button is grey: no name, a slash in it, or a name
//! the folder has already (asked of the disk off the main thread, a moment after the
//! typing rests). It used to be a second dialog over the first, after the button. A
//! question closes as it is answered, so a name the backend refuses all the same — taken
//! in between, or not allowed — puts the question up again, with what was typed and why it
//! failed under it.

use crate::file_panel::FilePanel;
use gtk::prelude::*;
use gtk::{ApplicationWindow, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use tr::tr;
use tracing::{error, info};

use super::AppWindow;

/// How long the typing rests before the disk is asked whether the name is taken.
const LOOK_DELAY: Duration = Duration::from_millis(150);

/// The answer's id: Create or Rename.
const GO: &str = "go";

/// Says something under the field, `true` for what keeps the answer grey.
type Say = dyn Fn(&str, bool);

/// What F7 or F2 asks, and what it was answered last.
#[derive(Clone)]
struct NameQuestion {
    heading: String,
    body: String,
    go: String,
    /// The folder the name is in.
    folder: PathBuf,
    /// What the field holds as the question comes up.
    text: String,
    /// F2's: what is renamed, and the name it is shown by now — which, left as it is, is
    /// no rename and no name taken.
    renaming: Option<(PathBuf, String)>,
    /// Why the last answer could not be carried out, said under the field until the text
    /// changes.
    failure: Option<String>,
}

/// What the text is as a name, before the disk is asked.
#[derive(Debug, PartialEq)]
enum Verdict {
    /// A name, to be looked for in the folder.
    Name(String),
    /// F2's name left as it was: the answer renames nothing.
    Unchanged,
    /// No name: why.
    Wrong(String),
}

/// `text` as a name, `current` being F2's name now. Left as it came — compared before any
/// trimming, so that Enter on "report " renames nothing — or trimmed back to it, it is no
/// change; otherwise trimmed, as Nautilus trims it: a space at either end is more likely a
/// slip than a wish.
fn judge(text: &str, current: Option<&str>) -> Verdict {
    if current == Some(text) {
        return Verdict::Unchanged;
    }
    let name = text.trim();
    if name.is_empty() {
        return Verdict::Wrong(tr!("The name cannot be empty"));
    }
    if name.contains('/') || name.contains('\0') {
        return Verdict::Wrong(tr!("A name cannot contain \"/\""));
    }
    if current == Some(name) {
        return Verdict::Unchanged;
    }
    Verdict::Name(name.to_owned())
}

impl NameQuestion {
    /// Puts the question up over `parent`; `answer` gets the name once Create or Rename is
    /// pressed on one — not for a name left as it was.
    fn ask(self, parent: &ApplicationWindow, answer: impl Fn(NameQuestion, String) + 'static) {
        let dialog = crate::ui::question(&self.heading, &self.body);
        dialog.add_responses(&[("cancel", &tr!("Cancel")), (GO, &self.go)]);
        dialog.set_response_appearance(GO, adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some(GO));
        dialog.set_close_response("cancel");

        let entry = gtk::Entry::new();
        entry.set_text(&self.text);
        entry.set_activates_default(true);
        let verdict = gtk::Label::new(None);
        verdict.set_halign(gtk::Align::Start);
        verdict.set_xalign(0.0);
        verdict.set_wrap(true);
        verdict.add_css_class("caption");
        let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
        content.append(&entry);
        content.append(&verdict);
        dialog.set_extra_child(Some(&content));

        let question = Rc::new(self);
        let generation = Rc::new(Cell::new(0u64));
        // The next letter makes the last name's question of no use, and so does the answer.
        let asks = Rc::new(crate::aside::Latest::default());
        let say: Rc<Say> = {
            let (dialog, verdict) = (dialog.downgrade(), verdict.clone());
            Rc::new(move |text: &str, wrong: bool| {
                verdict.set_text(text);
                verdict.set_visible(!text.is_empty());
                if wrong {
                    verdict.add_css_class("error");
                } else {
                    verdict.remove_css_class("error");
                }
                if let Some(dialog) = dialog.upgrade() {
                    dialog.set_response_enabled(GO, !wrong);
                }
            })
        };
        entry.connect_changed(glib::clone!(
            #[strong]
            question,
            #[strong]
            generation,
            #[strong]
            asks,
            #[strong]
            say,
            move |entry| {
                let now = generation.get().wrapping_add(1);
                generation.set(now);
                let current = question.renaming.as_ref().map(|(_, name)| name.as_str());
                let name = match judge(&entry.text(), current) {
                    Verdict::Wrong(why) => return say(&why, true),
                    Verdict::Unchanged => return say("", false),
                    Verdict::Name(name) => name,
                };
                say("", false);
                // Taken? Asked of the disk once the typing rests, off the main thread: on
                // a server every look is a round trip.
                let (question, generation, asks, say) =
                    (question.clone(), generation.clone(), asks.clone(), say.clone());
                glib::timeout_add_local_once(LOOK_DELAY, move || {
                    if generation.get() != now {
                        return;
                    }
                    let candidate = question.folder.join(&name);
                    let itself = question.renaming.as_ref().map(|(path, _)| path.clone());
                    let cancellable = asks.ask();
                    glib::spawn_future_local(async move {
                        let taken = gio::spawn_blocking(move || {
                            crate::gfile::exists(&candidate, &cancellable)
                                // On a disk that does not tell case apart, "Report" for
                                // "report" finds the file itself.
                                && !itself.is_some_and(|itself| {
                                    crate::gfile::one_entry(&itself, &candidate, &cancellable)
                                })
                        })
                        .await
                        .unwrap_or(false);
                        if generation.get() == now && taken {
                            say(&tr!("\"{}\" is already in this folder", name), true);
                        }
                    });
                });
            }
        ));

        // What it comes up with is judged as well: F7's "New folder" may be taken already.
        // A failure is said instead, until the text changes.
        match &question.failure {
            Some(failure) => say(failure, true),
            None => entry.emit_by_name::<()>("changed", &[]),
        }

        dialog.connect_response(
            None,
            glib::clone!(
                #[strong]
                entry,
                #[strong]
                question,
                move |_, response| {
                    asks.no_more();
                    if response != GO {
                        return;
                    }
                    let typed = entry.text().to_string();
                    let current = question.renaming.as_ref().map(|(_, name)| name.as_str());
                    if let Verdict::Name(name) = judge(&typed, current) {
                        let mut again = (*question).clone();
                        again.text = typed;
                        again.failure = None;
                        answer(again, name);
                    }
                }
            ),
        );

        dialog.present(Some(parent));
        dialog.set_focus(Some(&entry));
        entry.select_region(0, -1);
    }

    /// The same question again, with what was typed and why it could not be done.
    fn again(mut self, failure: String) -> Self {
        self.failure = Some(failure);
        self
    }
}

impl AppWindow {
    pub(crate) fn create_directory(
        parent_window: &ApplicationWindow,
        current_dir: &std::path::Path,
        active_panel: &FilePanel,
    ) {
        let question = NameQuestion {
            heading: tr!("Create a new folder"),
            body: tr!("Enter a name for the new folder:"),
            go: tr!("Create"),
            folder: current_dir.to_path_buf(),
            text: tr!("default name for a newly created folder" => "New folder"),
            renaming: None,
            failure: None,
        };
        Self::ask_for_folder(parent_window, active_panel, question);
    }

    fn ask_for_folder(parent: &ApplicationWindow, panel: &FilePanel, question: NameQuestion) {
        let (parent_for_answer, panel) = (parent.clone(), panel.clone());
        question.ask(parent, move |question, name| {
            Self::make_folder(&parent_for_answer, &panel, question, name);
        });
    }

    /// Asynchronous, through the backend: on a server this is a round trip, and the
    /// synchronous call over FUSE held the main loop for all of it.
    fn make_folder(
        parent: &ApplicationWindow,
        panel: &FilePanel,
        question: NameQuestion,
        name: String,
    ) {
        let path = question.folder.join(&name);
        let (parent, panel) = (parent.clone(), panel.clone());
        glib::spawn_future_local(async move {
            let began = crate::utils::now();
            match crate::gfile::file(&path).make_directory_future(glib::Priority::DEFAULT).await {
                Ok(()) => {
                    info!(path = %path.display(), "Directory created");
                    crate::journal::record(crate::journal::Operation::new(
                        crate::journal::Kind::CreateFolder,
                        began,
                        vec![crate::journal::Item::new(None, Some(&path), false)],
                        1,
                        crate::journal::Outcome::Completed,
                    ));
                    panel.refresh();
                }
                // A failure is not journalled: the question comes up again, to try again.
                Err(err) => {
                    let why = if err.matches(gio::IOErrorEnum::Exists) {
                        tr!("\"{}\" is already in this folder", name)
                    } else {
                        error!(path = %path.display(), error = %err, "Could not create the folder");
                        tr!("Could not create the folder: {}", err)
                    };
                    Self::ask_for_folder(&parent, &panel, question.again(why));
                }
            }
        });
    }

    /// `current_name` is the name the panel shows, which is what the entry starts with and
    /// what `g_file_set_display_name` replaces. Not the path's last component: on Google
    /// Drive that is the object's id, and offering it for editing would have the user
    /// write an id into the title. `is_directory` is the row's too, a link to a folder
    /// being one ([`crate::file_entry::FileEntry::is_dir`]).
    ///
    /// Nothing is asked of the disk first: that was a round trip on the main thread, on a
    /// server, before the question could come up. A file gone meanwhile is said by the
    /// rename itself, under the name typed, as a name already taken is.
    pub(crate) fn rename_file(
        parent_window: &ApplicationWindow,
        file_path: &Path,
        current_name: &str,
        is_directory: bool,
        active_panel: &FilePanel,
    ) {
        // A title and a prompt per kind, not a noun slotted into a sentence: the noun would
        // have to change shape with the verb in most languages.
        let question = NameQuestion {
            heading: if is_directory { tr!("Rename the folder") } else { tr!("Rename the file") },
            body: if is_directory {
                tr!("Enter a new name for the folder:")
            } else {
                tr!("Enter a new name for the file:")
            },
            go: tr!("Rename"),
            folder: file_path.parent().map(Path::to_path_buf).unwrap_or_default(),
            text: current_name.to_owned(),
            renaming: Some((file_path.to_path_buf(), current_name.to_owned())),
            failure: None,
        };
        Self::ask_for_name(parent_window, active_panel, question);
    }

    fn ask_for_name(parent: &ApplicationWindow, panel: &FilePanel, question: NameQuestion) {
        let (parent_for_answer, panel) = (parent.clone(), panel.clone());
        question.ask(parent, move |question, name| {
            Self::rename(&parent_for_answer, &panel, question, name);
        });
    }

    /// `g_file_set_display_name`, asynchronously. Not a move: on gvfs a rename through FUSE
    /// is `g_file_move`, which mtp refuses within a folder and gphoto2 performs by
    /// downloading the file and uploading it again. And no look for the name first beyond
    /// the line's: the backend's answer is `Exists`. That may be about the file itself, on a disk
    /// that does not tell "Report" from "report", and is seen to on a thread of its own.
    fn rename(
        parent: &ApplicationWindow,
        panel: &FilePanel,
        question: NameQuestion,
        new_name: String,
    ) {
        let Some((file_path, current_name)) = question.renaming.clone() else { return };
        let (parent, panel) = (parent.clone(), panel.clone());
        let began = crate::utils::now();
        // Asked before: afterwards the old path names nothing.
        let before = crate::journal::Item::new(Some(&file_path), None, false);
        let (path, name) = (file_path.clone(), new_name.clone());
        let ended = move |result: std::io::Result<Option<PathBuf>>| {
            match result {
                Ok(to) => {
                    info!(old = %file_path.display(), new = ?to, "Renamed");
                    // Named by the names the user saw and typed. On Google Drive the path
                    // ends in an id and stays as it was, and the titles the listings taught
                    // still had the old one: the history read "a → a".
                    let folder = file_path.parent();
                    crate::journal::record(crate::journal::Operation::new(
                        crate::journal::Kind::Rename,
                        began,
                        vec![crate::journal::Item {
                            to,
                            from_title: titled_in(folder, &current_name),
                            to_title: titled_in(folder, &new_name),
                            ..before
                        }],
                        1,
                        crate::journal::Outcome::Completed,
                    ));
                    panel.refresh();
                }
                // A failure is not journalled: the question comes up again, to try again.
                Err(err) => {
                    let why = if err.kind() == std::io::ErrorKind::AlreadyExists {
                        tr!("\"{}\" is already in this folder", new_name)
                    } else {
                        error!(
                            old = %file_path.display(),
                            new = %new_name,
                            error = %err,
                            "Rename failed"
                        );
                        tr!("Could not rename: {}", err)
                    };
                    Self::ask_for_name(&parent, &panel, question.again(why));
                }
            }
        };
        glib::spawn_future_local(async move {
            let result = crate::gfile::file(&path)
                .set_display_name_future(&name, glib::Priority::DEFAULT)
                .await;
            match result {
                // `path_of`, not `path`: in an administrator's place the renamed file has none,
                // and the journal knew of nowhere to undo it from.
                Ok(renamed) => ended(Ok(crate::gfile::path_of(&renamed))),
                Err(error) if error.matches(gio::IOErrorEnum::Exists) => {
                    let ended = glib::thread_guard::ThreadGuard::new(ended);
                    crate::thread_pool::spawn_own("rename", move || {
                        // Nothing cancels F2: the question about it is closed.
                        let cancellable = gio::Cancellable::new();
                        let result = crate::gfile::rename_in_place(&path, &name, &cancellable)
                            .map(|()| Some(path.with_file_name(&name)));
                        glib::idle_add_once(move || ended.into_inner()(result));
                    });
                }
                Err(error) => ended(Err(crate::gfile::to_io(error))),
            }
        });
    }
}

/// What the journal calls `name` in `folder`: the folder as the panel shows it, then the
/// name.
fn titled_in(folder: Option<&Path>, name: &str) -> String {
    let Some(folder) = folder else { return name.to_owned() };
    let shown = crate::utils::format_path_for_display(folder);
    if shown.ends_with('/') { format!("{shown}{name}") } else { format!("{shown}/{name}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Left as it came, or trimmed back to it, F2's name is no change: Enter on "report "
    /// used to rename it "report". Edited, it is trimmed.
    #[test]
    fn a_name_is_judged_before_the_disk_is_asked() {
        assert_eq!(judge("report ", Some("report ")), Verdict::Unchanged);
        assert_eq!(judge(" report", Some("report")), Verdict::Unchanged);
        assert_eq!(judge(" notes.txt ", Some("report ")), Verdict::Name("notes.txt".to_owned()));
        assert_eq!(judge("New folder", None), Verdict::Name("New folder".to_owned()));
        assert!(matches!(judge("  ", None), Verdict::Wrong(_)));
        assert!(matches!(judge("a/b", Some("a")), Verdict::Wrong(_)));
    }
}
