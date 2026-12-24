// SPDX-License-Identifier: GPL-3.0-or-later

use crate::destination::Arrival;
use crate::file_panel::FilePanel;
use crate::progress_dialog::MultiFileProgressReporter;
use crate::transfer_look::{Look, Looked, look};
use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;
use tr::tr;

use super::AppWindow;

/// How long a look at the disk goes on before a toast says so: locally it is over long
/// before.
const SAY_LOOKING_AFTER: Duration = Duration::from_millis(500);

/// What a question about deleting or moving folders says of the `disks` mounted inside them, which
/// stay where they are; nothing where there are none. `inside_one` says that the question names one
/// folder, and the disk needs no more than its name.
pub(super) fn disks_that_stay(disks: &[PathBuf], inside_one: bool) -> Option<String> {
    let whole = |disk: &PathBuf| crate::utils::format_path_for_display(disk);
    Some(match disks {
        [] => return None,
        [disk] => {
            let name = disk.file_name().filter(|_| inside_one);
            let name = name.map_or_else(|| whole(disk), |name| name.to_string_lossy().into_owned());
            tr!("The disk \"{}\" is connected inside. It will stay, with everything on it.", name)
        }
        many => tr!(
            "Disks are connected inside. They will stay, with everything on them:\n{}",
            many.iter().map(whole).collect::<Vec<_>>().join("\n")
        ),
    })
}

impl AppWindow {
    // Updates the view and edit buttons for the row under the cursor, which they act on
    pub(crate) fn update_button_states(&self, panel: &FilePanel) {
        let imp = self.imp();
        // What the row knows, rather than a `stat` per move of the cursor: that is a round
        // trip on a server, and an administrator's place has no path to `stat` at all.
        if let Some(selected) = panel.cursor_entry() {
            let is_file = !selected.is_dir() && !selected.is_broken();
            imp.view_button.set_sensitive(is_file);
            imp.edit_button.set_sensitive(is_file);
        } else {
            // On "..": grey the buttons out
            imp.view_button.set_sensitive(false);
            imp.edit_button.set_sensitive(false);
        }
        // The panel may have gone where there is no wastebasket, or come back from there.
        self.sync_deletion_shows();
    }

    /// A file's details as the question about a conflict shows them: its size — or that
    /// it is a folder, or a link — and when it was changed. Read off what was looked at
    /// before the question ([`crate::transfer_look`]), not asked of the disk here: this is
    /// the main thread.
    pub(crate) fn details_of(info: Option<&crate::gfile::Info>) -> String {
        use crate::gfile::Kind;
        let unavailable = || tr!("shown when a file's details cannot be read" => "Unavailable");
        let Some(info) = info else {
            return unavailable();
        };
        let size = match info.kind {
            Kind::Dir => tr!("shown in place of a file size" => "Folder"),
            Kind::Symlink => tr!("shown in place of a file size" => "Symbolic link"),
            Kind::File => crate::utils::format_file_size(info.size),
            // A Google document has no size of its own.
            Kind::Other => unavailable(),
        };

        let modified = info
            .modified
            .and_then(|at| glib::DateTime::from_unix_local(i64::try_from(at.seconds).ok()?).ok());
        // Translatable because the order of the fields is not universal, and the context
        // names it for what it is: a strftime pattern (`g_date_time_format` takes
        // strftime's conversions), where only the arrangement and the separators may be
        // changed.
        let pattern = tr!("strftime date and time pattern" => "%d.%m.%Y %H:%M");
        match modified.and_then(|modified| modified.format(&pattern).ok()) {
            Some(date) => format!("{size}, {date}"),
            None => size,
        }
    }

    /// Looks at the disk with `work` on a thread of its own — a server may never answer — and
    /// hands what it found to `then` on the main thread. Should it take longer than a moment, a
    /// toast says `saying`, with a "Cancel" that cancels the `Cancellable` `work` is handed.
    ///
    /// Called off, or if `work` panicked, `then` gets `None`, and nothing is to follow. Called
    /// off by the button, whatever `work` came to: the answer may have been on its way as the
    /// button was pressed, and what had been called off began.
    ///
    /// What changes something as it goes is no look, but an operation: [`Self::run_operation`].
    pub(crate) fn look_aside<T: Send + 'static>(
        &self,
        saying: String,
        work: impl FnOnce(&gio::Cancellable) -> T + Send + 'static,
        then: impl FnOnce(Option<T>) + 'static,
    ) {
        let cancellable = gio::Cancellable::new();
        let toast = crate::ui::toast(&saying);
        toast.set_button_label(Some(&tr!("Cancel")));
        toast.set_timeout(0);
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
                #[weak(rename_to = window)]
                self,
                move || {
                    if !looked.get() {
                        window.imp().toast_overlay.add_toast(toast);
                    }
                }
            ),
        );

        // Only the main thread may touch these; the guard carries them through the worker
        // to the idle callback, which runs there.
        let back = crate::thread_pool::Carried::new((then, toast, looked));
        crate::thread_pool::spawn_own("look", move || {
            let came =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&cancellable))).ok();
            if came.is_none() {
                tracing::error!("What was being done aside panicked");
            }
            glib::idle_add_once(move || {
                let (then, toast, looked) = back.into_inner();
                looked.set(true);
                toast.dismiss();
                then(came.filter(|_| !cancellable.is_cancelled()));
            });
        });
    }

    /// Runs `work` as an operation that carries no data ([`crate::operations::Kind`]): in the
    /// list, with its count, a pause and a cancellation, and asked about before the last window
    /// closes. On a thread of its own, once the operation starts. `then` is handed on the main
    /// thread the operation's id — ending it is `then`'s ([`crate::operations::end`]) — when
    /// `work` began, and what it came to, called off or not: what was done by then is done.
    pub(super) fn run_operation<T: Send + 'static>(
        kind: crate::operations::Kind,
        title: String,
        work: impl FnOnce(&MultiFileProgressReporter) -> T + Send + 'static,
        then: impl FnOnce(crate::operations::Id, i64, T) + 'static,
    ) {
        let footprint = crate::operations::Footprint::NoData;
        crate::operations::begin(kind, title, footprint, move |id, progress| {
            // Only the main thread may touch it; the guard carries it through the worker.
            let then = crate::thread_pool::Carried::new(then);
            let began = crate::utils::now();
            crate::thread_pool::spawn_own("operation", move || {
                let came = work(&progress);
                glib::idle_add_once(move || then.into_inner()(id, began, came));
            });
        });
    }

    /// Looks at `items` before the questions about them ([`crate::transfer_look`]) and
    /// hands what was found to `then`. Refused as a whole — with `check_blocks`, where the
    /// items are already or into one of them — it says why, and `then` gets `None`; called
    /// off, or failed, `then` gets `None` too: nothing is transferred.
    pub(crate) fn look_before_asking(
        window: &gtk::ApplicationWindow,
        items: Vec<(PathBuf, Arrival)>,
        moving: bool,
        check_blocks: bool,
        then: impl FnOnce(Option<Vec<Looked>>) + 'static,
    ) {
        let Some(app_window) = window.downcast_ref::<AppWindow>().cloned() else {
            tracing::warn!("No window to look from; nothing is transferred");
            then(None);
            return;
        };
        let shown = app_window.clone();
        app_window.look_aside(
            tr!("Checking what is in the target folder already..."),
            move |cancellable| look(&items, moving, check_blocks, cancellable),
            move |found| match found {
                Some(Ok(Look::Items(looked))) => then(Some(looked)),
                Some(Ok(Look::Blocked(block))) => {
                    shown.show_toast(&block.message());
                    then(None);
                }
                Some(Err(error)) => {
                    tracing::warn!(%error, "The items could not be looked at");
                    shown.show_toast(&tr!("The files could not be checked: {}", error));
                    then(None);
                }
                None => then(None),
            },
        );
    }
}
