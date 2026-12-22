// SPDX-License-Identifier: GPL-3.0-or-later

//! Making links from the menu of files: a symbolic one to anything, a hard one to files.
//!
//! The dialog is F5's ([`super::transfer_dialog`]), opened on the other panel's folder, and
//! what may be made where is [`crate::links`]. The links are made on the pool — on a server
//! each is a round trip — and journalled, so Ctrl+Z takes them away again.

use std::path::PathBuf;

use gtk::prelude::*;
use tr::tr;

use crate::file_entry::FileEntry;
use crate::journal::{self, Item, Operation, Outcome};
use crate::links::{self, LinkKind};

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
        let names: Vec<String> = selected.iter().map(FileEntry::name).collect();
        let window = self.clone();
        let chosen = sources.clone();
        Self::show_link_dialog(
            self.upcast_ref::<gtk::ApplicationWindow>(),
            kind,
            &sources,
            &names,
            &target.current_path(),
            &target,
            move |relative, arrival| window.create_links(kind, chosen, arrival, relative),
        );
    }

    /// Makes the links on a thread of their own, then journals what was made and says what
    /// was not. Not on the pool: in a folder on a server each link is a round trip or two,
    /// and one that stopped answering held a thread of the pool for good. The toast that comes
    /// up while they are made has a "Cancel": the links already made stay, and undoing takes
    /// them away.
    fn create_links(
        &self,
        kind: LinkKind,
        sources: Vec<PathBuf>,
        arrival: crate::destination::Arrival,
        relative: bool,
    ) {
        let window = self.clone();
        let began = crate::utils::now();
        let folder = arrival.folder.clone();
        let count = sources.len();
        let make = move |cancellable: &gio::Cancellable| {
            let mut made = Vec::new();
            let mut failures = Vec::new();
            for source in &sources {
                // The name a copy would take; failing that, its own.
                let Some(name) = arrival
                    .name_of(source, cancellable)
                    .or_else(|| source.file_name().map(|name| name.to_os_string()))
                else {
                    continue;
                };
                let link = arrival.folder.join(&name);
                match links::make(kind, source, &link, relative, cancellable) {
                    Ok(()) => made.push((source.clone(), link)),
                    Err(error) if crate::gfile::is_cancelled(&error) => {
                        return (made, failures, true);
                    }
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
        self.look_aside(tr!("Making the links..."), make, move |done| {
            let Some((made, failures, cancelled)) = done else { return };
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
            journal::record(Operation::new(journal_kind, began, items, count, outcome));

            // As after a copy: what the links were made to is done with.
            let linked: Vec<PathBuf> = made.into_iter().map(|(source, _)| source).collect();
            window.unmark(&linked);
            let (active, other) = window.panels();
            for panel in [active, other] {
                if panel.current_path() == folder {
                    panel.refresh();
                }
            }
            match failures.as_slice() {
                [] => {}
                [one] => window.show_toast(one),
                many => Self::show_error_dialog(
                    window.upcast_ref::<gtk::ApplicationWindow>(),
                    &tr!("Links not made"),
                    &many.join("\n"),
                ),
            }
        });
    }
}
