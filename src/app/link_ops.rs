// SPDX-License-Identifier: GPL-3.0-or-later

//! Making links from the menu of files: a symbolic one to anything, a hard one to files.
//!
//! The dialog is F5's ([`super::transfer_dialog`]), opened on the other panel's folder, and
//! what may be made where is [`crate::links`]. The links are made as an operation in the list —
//! on a server each is a round trip — and journalled, so Ctrl+Z takes them away again.

use std::path::PathBuf;

use gtk::prelude::*;
use tr::tr;

use crate::file_entry::{FileEntry, Named};
use crate::journal::{self, Item, Operation, Outcome};
use crate::links::{self, LinkKind};
use crate::operations;
use crate::progress_dialog::{MultiFileProgressReporter, OperationOutcome, Steps};

use super::AppWindow;

impl AppWindow {
    /// The menu's "Make a symbolic link…".
    pub(super) fn make_symlinks(&self) {
        self.make_links(LinkKind::Symbolic);
    }

    /// The menu's "Make a hard link…": of files only, which is all the menu offers it for.
    pub(super) fn make_hard_links(&self) {
        self.make_links(LinkKind::Hard);
    }

    /// The dialog for links of `kind` to the active panel's targets, opened on the other
    /// panel's folder.
    fn make_links(&self, kind: LinkKind) {
        let (active, target) = self.panels();
        let selected = active.targets();
        if selected.is_empty() || (kind == LinkKind::Hard && selected.iter().any(FileEntry::is_dir))
        {
            return;
        }
        let sources: Vec<PathBuf> = selected.iter().map(FileEntry::path).collect();
        if !self.panel_is_a_folder(&target)
            || sources
                .iter()
                .any(|source| !self.wastebasket_allows(source, crate::trash::Block::Change))
        {
            return;
        }
        let named: Vec<Named> = selected.iter().map(Named::from).collect();
        let window = self.clone();
        Self::show_link_dialog(
            self.upcast_ref::<gtk::ApplicationWindow>(),
            kind,
            &named,
            &target.current_path(),
            &target,
            move |relative, arrival| window.create_links(kind, sources, arrival, relative),
        );
    }

    /// Makes the links, as an operation in the list, then journals what was made and says what
    /// was not. In a folder on a server each link is a round trip or two, and thousands of them
    /// used to go on with the window closed over them, in no journal. Stopped, the links already
    /// made stay, and undoing takes them away.
    fn create_links(
        &self,
        kind: LinkKind,
        sources: Vec<PathBuf>,
        arrival: crate::destination::Arrival,
        relative: bool,
    ) {
        let title = match sources.as_slice() {
            [one] => tr!(
                "Making a link to \"{}\"",
                one.file_name().unwrap_or_default().to_string_lossy()
            ),
            many => tr!("Making {n} link" | "Making {n} links" % many.len()),
        };
        let listed_as = operations::Kind::Link;
        let window = self.clone();
        let folder = arrival.folder.clone();
        let count = sources.len();
        let make = move |progress: &MultiFileProgressReporter| {
            let cancellable = &progress.cancellable;
            let mut steps = Steps::new(progress, sources.len());
            let mut made = Vec::new();
            let mut failures = Vec::new();
            let folders = links::Folders::default();
            for source in &sources {
                if !steps.go_on() {
                    return (made, failures, true);
                }
                // The name a copy would take; failing that, its own.
                let Some(name) = arrival
                    .name_of(source, cancellable)
                    .or_else(|| source.file_name().map(|name| name.to_os_string()))
                else {
                    continue;
                };
                let link = arrival.folder.join(&name);
                match links::make(kind, source, &link, relative, &folders, cancellable) {
                    Ok(()) => {
                        steps.done();
                        made.push((source.clone(), link));
                    }
                    Err(_) if progress.is_cancelled() => return (made, failures, true),
                    Err(error) => {
                        tracing::warn!(link = %link.display(), %error, "The link was not made");
                        failures.push(tr!(
                            "Could not make the link \"{}\": {}",
                            name.to_string_lossy(),
                            error
                        ));
                    }
                }
            }
            (made, failures, false)
        };
        Self::run_operation(listed_as, title, make, move |id, began, done| {
            let (made, failures, cancelled) = done;
            let items = made
                .iter()
                .map(|(source, link)| Item::new(Some(source), Some(link), false))
                .collect();
            let outcome = if !failures.is_empty() {
                Outcome::Failed(failures.join("\n"))
            } else if cancelled {
                Outcome::Cancelled
            } else {
                Outcome::Completed
            };
            let journal_kind = match kind {
                LinkKind::Symbolic => journal::Kind::Symlink,
                LinkKind::Hard => journal::Kind::HardLink,
            };
            let noted = journal::record(Operation::new(journal_kind, began, items, count, outcome));
            operations::end(
                id,
                match failures.first() {
                    Some(error) => OperationOutcome::Failed(error.clone()),
                    None if cancelled => OperationOutcome::Cancelled,
                    None => OperationOutcome::Completed,
                },
            );
            let Some(window) = Self::reporting_window(window.upcast_ref()) else { return };

            // As after a copy: what the links were made to is done with.
            let done = made.len();
            let linked: Vec<PathBuf> = made.into_iter().map(|(source, _)| source).collect();
            window.unmark(&linked);
            let (active, other) = window.panels();
            for panel in [active, other] {
                if panel.current_path() == folder {
                    panel.refresh();
                }
            }
            match (failures.as_slice(), noted) {
                // How far it got; the links themselves say it is done.
                ([], Some(noted)) if cancelled => window.show_toast_with_undo(
                    &tr!("Making the links stopped: {} of {} made", done, count),
                    noted,
                ),
                ([], _) => {}
                ([one], _) => window.show_toast(one),
                (many, _) => {
                    window.say_operation_failed(id, &tr!("Links not made"), &many.join("\n"))
                }
            }
        });
    }
}
