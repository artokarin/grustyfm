// SPDX-License-Identifier: GPL-3.0-or-later

//! The question before a merge: the files already in the folders a copy or a move pours
//! into, and what to do with them — asked once, before the operation starts, as every
//! question about a transfer is.
//!
//! "Merge" used to overwrite every file of the same name inside the folder, in silence. Now,
//! once the conflict dialog has had its answers, the folders merged into are looked at off
//! the main thread ([`crate::merge::look`]) — a toast says so if that takes a while, with a
//! button that calls it off — and only where files are there already is anything asked: the
//! list of them, each saying which of the two is newer, and keep them, replace the older
//! ones, replace them all, or call the whole operation off. The answer goes with the
//! operation ([`Answer`]), together with the files it was about as they were then, and is
//! applied as it starts ([`crate::merge::settle`]) — to those files and to no others.

use std::cmp::Ordering;
use std::path::PathBuf;

use adw::prelude::*;
use gtk::gio;
use libadwaita as adw;
use tr::tr;

use crate::copy_plan::SymlinkMode;
use crate::errors::FmResult;
use crate::merge::{Answer, ExistingFiles, Meeting};

use super::AppWindow;

/// A folder a merge pours into: what is copied or moved onto it, and the folder.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Pour {
    pub source: PathBuf,
    pub target: PathBuf,
    /// The disks mounted inside the source, which a move leaves where they are.
    pub leaving: Vec<PathBuf>,
}

/// A file already there, as the question lists it: its path below the folder merged into —
/// the heading names that folder — or, with several, below the folder they are in; and
/// which of the two is newer.
struct Found {
    shown: String,
    meeting: Meeting,
}

/// The question's answers.
const CANCEL: &str = "cancel";
const KEEP: &str = "keep";
const OLDER: &str = "older";
const REPLACE: &str = "replace";

impl AppWindow {
    /// Looks at what `pours` meet in the folders they pour into, asks about it where
    /// anything is there already, and hands `then` the answer — `None` when the user
    /// called the operation off. With nothing there already, nothing is asked.
    pub(crate) fn ask_about_existing_files(
        window: &gtk::ApplicationWindow,
        pours: Vec<Pour>,
        symlink_mode: SymlinkMode,
        then: impl FnOnce(Option<Answer>) + 'static,
    ) {
        let Some(app_window) = window.downcast_ref::<AppWindow>().cloned() else {
            then(Some(Answer::default()));
            return;
        };
        if pours.is_empty() {
            then(Some(Answer::default()));
            return;
        }
        let folders: Vec<String> = pours
            .iter()
            .filter_map(|pour| pour.target.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();

        let window = window.clone();
        app_window.look_aside(
            tr!("Looking for files that are already there..."),
            move |cancellable| look_all(&pours, symlink_mode, cancellable),
            move |found| match found {
                Some(Ok(found)) if found.is_empty() => then(Some(Answer::default())),
                Some(Ok(found)) => ask(&window, &folders, found, then),
                // Not looked at to the end — a server that went away, say. The copy
                // meets the same trouble and says so properly; what it finds there already
                // is kept, which is what an answer that never came amounts to.
                Some(Err(error)) => {
                    tracing::warn!(%error, "The folders merged into could not be looked at");
                    then(Some(Answer::default()));
                }
                None => then(None),
            },
        );
    }
}

/// What every pour meets, in the order the copy would come to it. Blocking.
fn look_all(
    pours: &[Pour],
    symlink_mode: SymlinkMode,
    cancellable: &gio::Cancellable,
) -> FmResult<Vec<Found>> {
    let mut found = Vec::new();
    let single = pours.len() == 1;
    for pour in pours {
        let (Some(folder), Some(name)) = (pour.target.parent(), pour.target.file_name()) else {
            continue;
        };
        let plan = crate::copy_plan::build_copy_plan_named(
            std::slice::from_ref(&pour.source),
            folder,
            Some(name),
            symlink_mode,
            &pour.leaving,
            crate::copy_plan::Unreadable::LeftOut,
            cancellable,
        )?;
        let findings = crate::merge::look(&plan, std::slice::from_ref(&pour.target), cancellable)?;
        let below = if single { pour.target.as_path() } else { folder };
        found.extend(findings.meetings.into_iter().map(|meeting| {
            let shown = meeting.target.strip_prefix(below).unwrap_or(&meeting.target);
            Found { shown: shown.to_string_lossy().into_owned(), meeting }
        }));
    }
    Ok(found)
}

/// The question itself, over `window`.
fn ask(
    window: &gtk::ApplicationWindow,
    folders: &[String],
    found: Vec<Found>,
    then: impl FnOnce(Option<Answer>) + 'static,
) {
    let heading = match folders {
        [one] => tr!("Some of these files are in \"{}\" already", one),
        _ => tr!("Some of these files are in the target folders already"),
    };
    let body = tr!("{n} file is there already. Keep it, or replace it?"
        | "{n} files are there already. Keep them, or replace them?" % found.len());
    let dialog = crate::ui::question(&heading, &body);
    dialog.set_close_response(CANCEL);
    dialog.set_default_response(Some(KEEP));
    dialog.add_responses(&[
        (CANCEL, &tr!("Cancel")),
        (KEEP, &tr!("Keep")),
        (OLDER, &tr!("Replace older")),
        (REPLACE, &tr!("Replace all")),
    ]);
    dialog.set_response_appearance(REPLACE, adw::ResponseAppearance::Destructive);

    let rows = found
        .iter()
        .map(|found| crate::ui::ListRow {
            icon: "text-x-generic-symbolic",
            text: found.shown.clone(),
            detail: found.meeting.newer.map(|newer| match newer {
                Ordering::Greater => tr!("newer in the source"),
                Ordering::Less => tr!("older in the source"),
                Ordering::Equal => tr!("the same date"),
            }),
        })
        .collect();
    dialog.set_extra_child(Some(&crate::ui::short_list(rows)));

    dialog.choose(Some(window), gio::Cancellable::NONE, move |response| {
        let policy = match response.as_str() {
            KEEP => ExistingFiles::Keep,
            OLDER => ExistingFiles::ReplaceOlder,
            REPLACE => ExistingFiles::Replace,
            _ => return then(None),
        };
        let about =
            found.into_iter().map(|found| (found.meeting.target, found.meeting.there)).collect();
        then(Some(Answer { policy, about }))
    });
}
