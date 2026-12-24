// SPDX-License-Identifier: GPL-3.0-or-later

//! The question about what a copy or a move cannot read — skip it, skip whatever else cannot be
//! read, or stop — and the window at the end that lists what was left out.
//!
//! The operation's thread waits meanwhile ([`crate::unreadable`]). It comes up unbidden, over
//! whatever the user has gone on to do, so:
//!
//! - one at a time, whatever the number of operations and of windows;
//! - not while another dialog is open: what is being typed into it would answer this one. The
//!   operation says that it waits for an answer, in the list and, with no window of ours in
//!   front, in a notification;
//! - and over an operation's own window where one is open: that is modal, and a question under it
//!   could not be answered.

use gtk::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use tr::tr;

use crate::operations::{self, Kind, Operation};
use crate::ui::ListRow;
use crate::unreadable::{Answer, Question, Unread};

use super::AppWindow;
use super::replace_dialog::ConflictOperation;

const SKIP: &str = "skip";
const SKIP_ALL: &str = "skip-all";
const STOP: &str = "stop";

/// The list at the end: paths, which a question's own width cuts in the middle.
const LIST_WIDTH: i32 = 440;

/// The question on the screen.
struct Shown {
    operation: operations::Id,
    number: u64,
    dialog: adw::AlertDialog,
}

thread_local! {
    static SHOWN: RefCell<Option<Shown>> = const { RefCell::new(None) };
    /// The question the user was sent a notification about, or would have been: once each.
    static TOLD: Cell<Option<(operations::Id, u64)>> = const { Cell::new(None) };
}

/// The question an operation waits for an answer to, the first there is.
fn waiting() -> Option<(Rc<Operation>, u64, Question)> {
    operations::all().into_iter().filter(|operation| operation.is_unfinished()).find_map(
        |operation| {
            let (number, question) = operation.progress.questions.waiting()?;
            Some((operation, number, question))
        },
    )
}

/// Puts up the question an operation waits with, and takes down one that nobody waits for any
/// more: the operation was stopped from elsewhere. Every window calls it on every event of the
/// operations'.
pub(super) fn keep_up() {
    let waiting = waiting();
    let is_shown = |shown: &Shown| {
        waiting.as_ref().is_some_and(|(operation, number, _)| {
            (operation.id, *number) == (shown.operation, shown.number)
        })
    };
    let outdated = SHOWN.with_borrow_mut(|shown| shown.take_if(|shown| !is_shown(shown)));
    if let Some(outdated) = outdated {
        outdated.dialog.force_close();
    }
    let told = waiting.as_ref().map(|(operation, number, _)| (operation.id, *number));
    let before = TOLD.replace(told);
    if before != told
        && let Some((operation, _)) = before
    {
        operations::withdraw_question(operation);
    }
    let Some((operation, number, question)) = waiting else { return };
    if before != told {
        operations::notify_of_question(&operation, &heading(&question));
    }
    if !is_up()
        && let Some(parent) = place()
    {
        show(&parent, &operation, number, &question);
    }
}

/// Whether the question is on the screen.
pub(super) fn is_up() -> bool {
    SHOWN.with_borrow(Option::is_some)
}

/// The window the question goes over; `None` while the user is busy with another dialog.
fn place() -> Option<gtk::Window> {
    let in_front = operations::all()
        .iter()
        .filter_map(|operation| operation.window.borrow().as_ref()?.upgrade())
        .find(|window| window.is_visible());
    let busy = gtk::Window::list_toplevels()
        .into_iter()
        .filter_map(|widget| widget.downcast::<gtk::Window>().ok())
        .any(|window| {
            window.is_visible() && window.is_modal() && Some(&window) != in_front.as_ref()
        });
    if busy {
        return None;
    }
    in_front.or_else(|| AppWindow::any_window().map(|window| window.upcast()))
}

fn heading(question: &Question) -> String {
    // A path within what was marked, whose last part is the thing itself.
    let name = question.what.name.rsplit('/').next().unwrap_or(&question.what.name);
    if question.what.folder {
        tr!("The folder \"{}\" could not be read", name)
    } else {
        tr!("\"{}\" could not be read", name)
    }
}

/// What it is about, and what comes of skipping it.
fn body(question: &Question, operation: Kind) -> String {
    let what = tr!(
        "what could not be read, and why" => "{}: {}",
        crate::utils::format_path_for_display(&question.what.source),
        question.what.reason
    );
    let then = match (&question.replacing, operation) {
        (Some(folder), Kind::Move) => tr!(
            "It is in the folder \"{}\", which was to replace the one in the target folder. If it is skipped, that folder is not moved, and the one in the target folder stays as it is.",
            folder
        ),
        (Some(folder), _) => tr!(
            "It is in the folder \"{}\", which was to replace the one in the target folder. If it is skipped, that folder is not copied, and the one in the target folder stays as it is.",
            folder
        ),
        (None, Kind::Move) => tr!(
            "If it is skipped, it stays where it is and the rest is moved. What was skipped is listed at the end."
        ),
        (None, _) => {
            tr!("If it is skipped, the rest is copied. What was skipped is listed at the end.")
        }
    };
    format!("{what}\n\n{then}")
}

fn show(parent: &gtk::Window, operation: &Rc<Operation>, number: u64, question: &Question) {
    let dialog = crate::ui::question(&heading(question), &body(question, operation.kind));
    dialog.add_responses(&[
        (STOP, &tr!("stops a copy or a move" => "Stop")),
        (SKIP_ALL, &tr!("Skip All")),
        (SKIP, &tr!("Skip")),
    ]);
    dialog.set_default_response(Some(SKIP));
    // As Total Commander and Nautilus have it: Escape is no consent to go on.
    dialog.set_close_response(STOP);

    let id = operation.id;
    let operation = Rc::downgrade(operation);
    let over = parent.downgrade();
    dialog.connect_response(None, move |_, response| {
        let was_up = SHOWN.with_borrow_mut(|shown| {
            shown.take_if(|shown| (shown.operation, shown.number) == (id, number)).is_some()
        });
        let Some(operation) = operation.upgrade().filter(|_| was_up) else { return };
        match response {
            SKIP => operation.progress.questions.answer(number, Answer::Skip),
            SKIP_ALL => operation.progress.questions.answer(number, Answer::SkipAll),
            // Gone with the window it was over, which is no answer: another window asks.
            _ if !over.upgrade().is_some_and(|over| over.is_visible()) => {}
            _ => operation.cancel(),
        }
    });
    dialog.present(Some(parent));
    SHOWN.set(Some(Shown { operation: id, number, dialog }));
}

impl AppWindow {
    /// Says at the end what was not copied or moved: what `messages` say of it, the folders
    /// `not_replaced`, and what was `unread`, in a list. Nothing, where there is nothing to say.
    pub(super) fn say_what_was_left_out(
        &self,
        operation: ConflictOperation,
        messages: Option<String>,
        not_replaced: &[PathBuf],
        unread: &[Unread],
    ) {
        if messages.is_none() && unread.is_empty() {
            return;
        }
        let mut said: Vec<String> = messages.into_iter().collect();
        said.extend(not_replaced.iter().map(|place| {
            tr!(
                "The folder \"{}\" was not replaced: something in the one that was to take its place could not be read.",
                place.file_name().unwrap_or_default().to_string_lossy()
            )
        }));
        match (unread.len(), operation) {
            (0, _) => {}
            (n, ConflictOperation::Copy) => said
                .push(tr!("{n} item was skipped: it could not be read."
                    | "{n} items were skipped: they could not be read." % n)),
            (n, ConflictOperation::Move) => {
                said.push(tr!("{n} item was skipped and stays where it was: it could not be read."
                    | "{n} items were skipped and stay where they were: they could not be read."
                        % n))
            }
        }
        let heading = match operation {
            ConflictOperation::Copy => tr!("Not everything was copied"),
            ConflictOperation::Move => tr!("Not everything was moved"),
        };
        let dialog = crate::ui::question(&heading, &said.join("\n\n"));
        dialog.add_response("ok", &tr!("OK"));
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        if !unread.is_empty() {
            let rows = unread
                .iter()
                .map(|unread| ListRow {
                    icon: if unread.folder { "folder-symbolic" } else { "text-x-generic-symbolic" },
                    text: unread.name.clone(),
                    detail: Some(unread.reason.clone()),
                })
                .collect();
            let list = crate::ui::short_list(rows);
            list.set_size_request(LIST_WIDTH, -1);
            dialog.set_extra_child(Some(&list));
        }
        dialog.present(Some(self));
    }
}
