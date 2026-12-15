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
//! operation ([`ExistingFiles`]) and is applied as it starts ([`crate::merge::settle`]).

use std::cell::Cell;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use tr::tr;

use crate::copy_plan::SymlinkMode;
use crate::errors::FmResult;
use crate::merge::ExistingFiles;

use super::AppWindow;

/// A folder a merge pours into: what is copied or moved onto it, and the folder.
#[derive(Clone, Debug)]
pub(crate) struct Pour {
    pub source: PathBuf,
    pub target: PathBuf,
}

/// A file already there, as the question lists it: its path below the folder merged into —
/// the heading names that folder — or, with several, below the folder they are in; and
/// which of the two is newer.
struct Found {
    shown: String,
    newer: Option<Ordering>,
}

/// How long the looking goes on before a toast says so: locally it is over long before.
const SAY_LOOKING_AFTER: Duration = Duration::from_millis(500);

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
        then: impl FnOnce(Option<ExistingFiles>) + 'static,
    ) {
        let Some(app_window) = window.downcast_ref::<AppWindow>().cloned() else {
            then(Some(ExistingFiles::default()));
            return;
        };
        if pours.is_empty() {
            then(Some(ExistingFiles::default()));
            return;
        }
        let folders: Vec<String> = pours
            .iter()
            .filter_map(|pour| pour.target.file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();

        let cancellable = gio::Cancellable::new();
        let toast = adw::Toast::builder()
            .title(tr!("Looking for files that are already there..."))
            .button_label(tr!("Cancel"))
            .timeout(0)
            .build();
        toast.connect_button_clicked(glib::clone!(
            #[strong]
            cancellable,
            move |_| cancellable.cancel()
        ));
        let looked = Rc::new(Cell::new(false));
        glib::timeout_add_local_once(
            SAY_LOOKING_AFTER,
            glib::clone!(
                #[strong]
                toast,
                #[strong]
                looked,
                #[weak]
                app_window,
                move || {
                    if !looked.get() {
                        app_window.imp().toast_overlay.add_toast(toast);
                    }
                }
            ),
        );

        let window = window.clone();
        glib::spawn_future_local(async move {
            let looking = cancellable.clone();
            let found = gio::spawn_blocking(move || look_all(&pours, symlink_mode, &looking)).await;
            looked.set(true);
            toast.dismiss();
            match found {
                Ok(Ok(found)) if found.is_empty() => then(Some(ExistingFiles::default())),
                Ok(Ok(found)) => ask(&window, &folders, &found, then),
                Ok(Err(error)) if error.is_cancelled() => then(None),
                // Not looked at to the end — a folder that cannot be read, say. The copy
                // meets the same trouble and says so properly; what it finds there already
                // is kept, which is what an answer that never came amounts to.
                Ok(Err(error)) => {
                    tracing::warn!(%error, "The folders merged into could not be looked at");
                    then(Some(ExistingFiles::default()));
                }
                Err(_) => then(Some(ExistingFiles::default())),
            }
        });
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
            Some(cancellable),
        )?;
        let findings =
            crate::merge::look(&plan, std::slice::from_ref(&pour.target), Some(cancellable))?;
        let below = if single { pour.target.as_path() } else { folder };
        found.extend(findings.meetings.into_iter().map(|meeting| {
            Found {
                shown: meeting
                    .target
                    .strip_prefix(below)
                    .unwrap_or(&meeting.target)
                    .to_string_lossy()
                    .into_owned(),
                newer: meeting.newer,
            }
        }));
    }
    Ok(found)
}

/// The question itself, over `window`.
fn ask(
    window: &gtk::ApplicationWindow,
    folders: &[String],
    found: &[Found],
    then: impl FnOnce(Option<ExistingFiles>) + 'static,
) {
    let heading = match folders {
        [one] => tr!("Some of these files are in \"{}\" already", one),
        _ => tr!("Some of these files are in the target folders already"),
    };
    let body = tr!("{n} file is there already. Keep it, or replace it?"
        | "{n} files are there already. Keep them, or replace them?" % found.len());
    let dialog = adw::AlertDialog::builder()
        .heading(heading)
        .body(body)
        .close_response(CANCEL)
        .default_response(KEEP)
        .build();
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
            detail: found.newer.map(|newer| match newer {
                Ordering::Greater => tr!("newer in the source"),
                Ordering::Less => tr!("older in the source"),
                Ordering::Equal => tr!("the same date"),
            }),
        })
        .collect();
    dialog.set_extra_child(Some(&crate::ui::short_list(rows)));

    dialog.choose(Some(window), gio::Cancellable::NONE, move |response| {
        then(match response.as_str() {
            KEEP => Some(ExistingFiles::Keep),
            OLDER => Some(ExistingFiles::ReplaceOlder),
            REPLACE => Some(ExistingFiles::Replace),
            _ => None,
        })
    });
}
