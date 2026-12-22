// SPDX-License-Identifier: GPL-3.0-or-later

use crate::destination::Arrival;
use crate::file_panel::FilePanel;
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
    pub(crate) fn look_aside<T: Send + 'static>(
        &self,
        saying: String,
        work: impl FnOnce(&gio::Cancellable) -> T + Send + 'static,
        then: impl FnOnce(Option<T>) + 'static,
    ) {
        self.run_aside(saying, work, |found, called_off| then(found.filter(|_| !called_off)));
    }

    /// [`Self::look_aside`] for work that changes something as it goes: `then` is handed what it
    /// came to, called off or not — what was done by then is done — and `None` only if it
    /// panicked.
    pub(crate) fn work_aside<T: Send + 'static>(
        &self,
        saying: String,
        work: impl FnOnce(&gio::Cancellable) -> T + Send + 'static,
        then: impl FnOnce(Option<T>) + 'static,
    ) {
        self.run_aside(saying, work, |done, _| then(done));
    }

    /// Hands `then` what `work` came to, and whether it was called off.
    fn run_aside<T: Send + 'static>(
        &self,
        saying: String,
        work: impl FnOnce(&gio::Cancellable) -> T + Send + 'static,
        then: impl FnOnce(Option<T>, bool) + 'static,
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
        let back = glib::thread_guard::ThreadGuard::new((then, toast, looked));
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
                then(came, cancellable.is_cancelled());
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
