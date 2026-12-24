// SPDX-License-Identifier: GPL-3.0-or-later

//! The path entry: reading what was typed into it, and going there.
//!
//! Going there is asynchronous all the way. What a typed path names is asked off the main
//! thread — a `stat` on a share whose server has stopped answering blocks for as long as the
//! mount takes to give up, and `navigate_to` stopped gating on `exists()` for that reason
//! long ago — and the answer decides what the panel does: walk into a folder, show a file
//! in the folder it is in, or open the archive the path goes through.
//!
//! A path that leads nowhere leaves the text where it is, marked, and says why in a toast:
//! the text is usually nearly right, and the way to fix a typo is not to type it all again.
//! Escape puts back where the panel stands.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use std::path::{Path, PathBuf};
use tr::tr;

use crate::gfile::{self, Kind};
use crate::location::{self, Target};
use crate::remote::{self, Landing};
use crate::utils;

use super::FilePanel;

/// How many archives a typed path may go through, one inside the other. A guard rather
/// than a limit anyone will meet: each step mounts the next archive and asks again, and a
/// mount that somehow led back to itself must not go round for ever.
const MAX_NESTED_ARCHIVES: u32 = 8;

/// What a typed path turned out to name.
#[derive(Debug)]
enum Found {
    Dir(PathBuf),
    /// Anything that is not a folder. It is shown, not opened: the panel goes to the folder
    /// it is in and puts the cursor on it — which is what a path out of a log or a terminal
    /// is usually wanted for.
    File(PathBuf),
    /// The path goes through an archive: `archive` is a file, and `rest` is the part of the
    /// path that lies inside it.
    InArchive {
        archive: PathBuf,
        rest: PathBuf,
    },
    /// Why there is nothing to go to.
    Missing(String),
}

/// Asks what `path` is. Blocking: run it off the main thread.
fn what_is_at(path: &Path, cancellable: &gio::Cancellable) -> Found {
    let error = match gfile::query(path, true, cancellable) {
        Ok(info) if info.kind == Kind::Dir => return Found::Dir(path.to_path_buf()),
        // A link that leads nowhere is still something to show the user.
        Ok(_) => return Found::File(path.to_path_buf()),
        Err(error) => error,
    };

    // "Not a directory" means a component on the way is a file — perhaps an archive the
    // path goes on into. That is how an archive's contents are shown in the entry too,
    // `/home/u/backup.zip/inner`, so a path copied from there leads back. Not as the
    // administrator: an archive is not opened as a folder there (see `handlers.rs`).
    if gfile::gio_code(&error) == Some(gio::IOErrorEnum::NotDirectory)
        && !crate::admin::is_admin(path)
        && let Some(found) = archive_on_the_way(path, cancellable)
    {
        return found;
    }

    match error.kind() {
        std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory => {
            Found::Missing(tr!("Not found: {}", utils::format_path_for_display(path)))
        }
        // GIO's own message names the path and the reason.
        _ => Found::Missing(error.to_string()),
    }
}

/// The archive `path` runs through, if the file it runs into is one.
fn archive_on_the_way(path: &Path, cancellable: &gio::Cancellable) -> Option<Found> {
    for ancestor in path.ancestors().skip(1) {
        match gfile::query(ancestor, true, cancellable) {
            Ok(info) if info.kind == Kind::File && crate::archive::is_archive(ancestor) => {
                return Some(Found::InArchive {
                    archive: ancestor.to_path_buf(),
                    rest: path.strip_prefix(ancestor).ok()?.to_path_buf(),
                });
            }
            // A folder, or a file that is no archive: the path is simply wrong.
            Ok(_) => return None,
            // Further up, then.
            Err(_) => {}
        }
    }
    None
}

/// `place` with the text it is shown as.
fn as_shown(place: &Path) -> (String, PathBuf) {
    (utils::format_path_for_display(place), place.to_path_buf())
}

impl FilePanel {
    /// Wires the path entry up.
    pub(super) fn connect_address(&self) {
        let imp = self.imp();

        // The path entry takes an address as readily as a path: "sftp://server/folder"
        // mounts and walks in, which is the second way to reach a server besides the
        // network menu.
        imp.path_entry.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |entry| {
                // A list, not a place: nothing to interpret.
                if location::is_recent(&entry.text()) {
                    panel.show_recent();
                    return;
                }
                let Some(target) = panel.interpret_typed(&entry.text()) else {
                    return;
                };
                // Where the panel already is: Enter on it reads it again. Decided on the
                // place rather than the text, so `/a/` and `/a` are the same — and on
                // Google Drive the text is made of titles, which do not always resolve as
                // a path, but which the known places map back all the same. Over the
                // results of a search it is the folder the search began in, and Enter
                // goes there.
                if target == Target::Local(panel.current_path()) && !panel.showing_results() {
                    panel.refresh();
                    panel.grab_focus();
                    return;
                }
                panel.go_to(target);
            }
        ));

        // The mark is about the attempt that failed, and the text has moved on from it.
        imp.path_entry.connect_changed(|entry| entry.remove_css_class("error"));

        // Capture, so the entry's own text widget does not see the key first.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        keys.connect_key_pressed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |_, key, _code, modifiers| {
                // The completion's popup first: Escape closes it before it leaves the entry.
                if panel.completion_key(key, modifiers) == glib::Propagation::Stop {
                    return glib::Propagation::Stop;
                }
                if key == gtk::gdk::Key::Escape {
                    panel.leave_address();
                    return glib::Propagation::Stop;
                }
                glib::Propagation::Proceed
            }
        ));
        imp.path_entry.add_controller(keys);
    }

    /// Puts the cursor in the path entry: Ctrl+L, Alt+D, or a path begun in the file list
    /// with `initial`.
    pub fn focus_address(&self, initial: Option<char>) {
        self.show_entry_page();
        let entry = &self.imp().path_entry;
        match initial {
            Some(start) => {
                entry.grab_focus_without_selecting();
                entry.set_text(&start.to_string());
                entry.set_position(-1);
            }
            None => {
                entry.grab_focus();
                entry.select_region(0, -1);
            }
        }
    }

    /// Never mind: the entry says where the panel stands again, and the list has the keys.
    ///
    /// A typed path still on its way — a server being mounted — is dropped too: its answer
    /// would otherwise move the panel after the user had said not to.
    fn leave_address(&self) {
        self.next_address_generation();
        self.set_address_text(&utils::format_path_for_display(&self.current_path()));
        self.imp().path_entry.remove_css_class("error");
        self.grab_focus();
        self.show_resting_page();
    }

    /// Goes to a place from the history, much as typing `title` and Enter would — a share is
    /// mounted, an archive opened — but by `location`, which leads there even where the
    /// title does not (Drive). A place that has gone stays in the entry, marked, as a typed
    /// one does.
    pub fn go_to_location(&self, location: &str, title: &str) {
        self.set_address_text(title);
        if let Some(target) = self.in_context(None, |cx| location::remembered(location, cx)) {
            if let Target::Local(path) = &target {
                self.remember_shown(title, path.clone());
            }
            self.go_to(target);
        }
    }

    /// Shows `item` in the folder it is in with the cursor on it, and marks `beside` there
    /// too: what another program asked to be shown (`ShowItems`). A folder is shown in the
    /// one above, not walked into. With `take_keyboard` false the keyboard stays where it
    /// is, as for [`FilePanel::open_handed_over`].
    pub(crate) fn show_handed_over(&self, item: &Path, beside: Vec<PathBuf>, take_keyboard: bool) {
        let Some(folder) = remote::parent_of(item) else {
            self.navigate_to(item);
            return;
        };
        self.navigate_to(&folder);
        // After the navigation, which clears them; the read picks them up when it lands.
        let imp = self.imp();
        *imp.pending_focus.borrow_mut() = Some(item.to_path_buf());
        imp.pending_keyboard_stays.set(!take_keyboard);
        *imp.pending_marks.borrow_mut() = beside;
        if take_keyboard {
            self.grab_focus();
        }
    }

    /// Goes to a file another program handed over — `grustyfm <path>`, "Open with", a
    /// folder's default application — as a path typed in the entry goes: a folder is walked
    /// into, a file shown in its folder with the cursor on it, an address mounted. With
    /// `take_keyboard` false the keyboard stays where it is: the other panel, when two
    /// were handed over together.
    pub(crate) fn open_handed_over(&self, file: &gio::File, take_keyboard: bool) {
        match gfile::path_of(file) {
            Some(path) => {
                self.set_address_path(&path);
                self.go_to(Target::Local(path));
            }
            // Not mounted yet, so no path: a share's address.
            None => {
                let uri = file.uri();
                self.go_to_location(&uri, &uri);
            }
        }
        if !take_keyboard {
            let imp = self.imp();
            imp.keyboard_stays.set(imp.address_generation.get());
        }
    }

    /// Shows `path` in the folder it is in, with the cursor on it: where an operation from
    /// the history left something.
    pub fn show_item(&self, path: &Path) {
        let Some(folder) = remote::parent_of(path) else {
            self.navigate_to(path);
            return;
        };
        self.navigate_to(&folder);
        // After the navigation, which clears it; the read picks it up when it lands.
        *self.imp().pending_focus.borrow_mut() = Some(path.to_path_buf());
        self.grab_focus();
    }

    /// Reads a line typed into the path entry, or into the connect dialog, against where
    /// this panel stands. See [`location::interpret`].
    pub(crate) fn interpret_typed(&self, text: &str) -> Option<Target> {
        self.in_context(None, |cx| location::interpret(text, cx))
    }

    /// [`Self::interpret_typed`] for a field that was filled in with the folder `shown`: its text
    /// is that folder, and what is typed after it is in it, whatever there is in its name. Read
    /// as if it had been typed, `a\b` was `ab`, and a drop on the one went to the other.
    pub(crate) fn interpret_in_field_of(&self, shown: &Path, text: &str) -> Option<Target> {
        self.in_context(Some(shown), |cx| location::interpret(text, cx))
    }

    /// Does `read` with what a line is read against here, the folder `shown` among the places
    /// known.
    fn in_context<T>(&self, shown: Option<&Path>, read: impl FnOnce(&location::Context) -> T) -> T {
        let current = self.current_path();
        let home = glib::home_dir();
        let gvfs_root = remote::gvfs_root();
        let schemes: Vec<String> =
            gio::Vfs::default().supported_uri_schemes().into_iter().map(String::from).collect();
        let mut known = self.known_places();
        known.extend(shown.map(as_shown));
        let trash = crate::trash::root();

        read(&location::Context {
            current: &current,
            home: &home,
            gvfs_root: &gvfs_root,
            schemes: &schemes,
            known: &known,
            trash: &trash,
        })
    }

    /// The places whose text in the entry is known to lead somewhere: the folder the panel
    /// is in and every one above it, each as the entry would show it — and whatever
    /// completion has put into the entry on the way somewhere else.
    ///
    /// Cheap enough to build on every keystroke: mapping a gvfs path back to its address is
    /// 4.4 µs (see [`crate::remote::display`]), and a path is a dozen components deep.
    fn known_places(&self) -> Vec<(String, PathBuf)> {
        let current = self.current_path();
        let mut known: Vec<(String, PathBuf)> = current.ancestors().map(as_shown).collect();
        known.extend(self.completion_picks());
        known
    }

    /// Goes where a typed line leads.
    pub(super) fn go_to(&self, target: Target) {
        let generation = self.next_address_generation();
        match target {
            // The wastebasket's top is there before anything has gone into it: its listing
            // is every trash's, and there is nothing to ask the disk first.
            Target::Local(path) if crate::trash::is_top(&path) => {
                self.navigate_to(&path);
                self.grab_focus();
            }
            Target::Local(path) => self.settle(path, generation, 0),
            Target::Remote { uri, landing } => self.mount_typed(&uri, landing, generation),
        }
    }

    /// The keyboard to the list, unless the arrival of `generation` is to leave it be.
    fn take_keyboard_after(&self, generation: u64) {
        if self.imp().keyboard_stays.get() != generation {
            self.take_keyboard_if_not_in_the_other_panel();
        }
    }

    /// The keyboard to the list on arriving somewhere that took its time — unless the user
    /// has gone to the other panel meanwhile: the key they press next is meant for it.
    pub(super) fn take_keyboard_if_not_in_the_other_panel(&self) {
        if !self.keyboard_in_the_other_panel() {
            self.grab_focus();
        }
    }

    fn keyboard_in_the_other_panel(&self) -> bool {
        self.root()
            .and_then(|root| root.focus())
            .and_then(|focus| focus.ancestor(FilePanel::static_type()))
            .is_some_and(|panel| panel != *self.upcast_ref::<gtk::Widget>())
    }

    /// Starts a new typed navigation, which makes every earlier one stale, and its question
    /// to the disk of no use.
    ///
    /// Any navigation does the same (`navigate_to_path_no_history`): a path that took its
    /// time to answer must not pull the panel away from wherever the user has gone since. Nor
    /// must an archive, a server or a disk that took its time to be mounted. The spinner of
    /// what is not waited for any more goes with it: whatever is new has its own.
    pub(super) fn next_address_generation(&self) -> u64 {
        let imp = self.imp();
        imp.address_asks.no_more();
        imp.mount_awaited.set(None);
        self.stop_loading_unless_reading();
        let generation = imp.address_generation.get().wrapping_add(1);
        imp.address_generation.set(generation);
        generation
    }

    pub(super) fn is_current_address(&self, generation: u64) -> bool {
        self.imp().address_generation.get() == generation
    }

    /// Starts waiting for what `generation` leads to, an archive or a server being mounted.
    /// The spinner says so once it has taken a moment, as for a folder's reading: a small
    /// archive is open in a hundredth of a second.
    pub(super) fn wait_for_mount(&self, generation: u64) {
        self.imp().mount_awaited.set(Some(generation));
        glib::timeout_add_local_once(
            super::LOADING_HINT_DELAY,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move || {
                    if panel.imp().mount_awaited.get() == Some(generation)
                        && panel.is_current_address(generation)
                    {
                        panel.set_loading(true);
                    }
                }
            ),
        );
    }

    /// Whether the panel is still waiting for the mount of `generation`, which has answered:
    /// if so, it waits no more. If not, the user has gone elsewhere since, and the panel and
    /// its spinner are none of the answer's.
    pub(super) fn mount_answered(&self, generation: u64) -> bool {
        if !self.is_current_address(generation) {
            return false;
        }
        self.imp().mount_awaited.set(None);
        self.stop_loading_unless_reading();
        true
    }

    /// Whether the panel is waiting for a mount: what is read meanwhile — the folder it still
    /// stands in, changed by somebody — leaves the spinner be.
    pub(super) fn is_waiting_for_mount(&self) -> bool {
        self.imp().mount_awaited.get() == Some(self.imp().address_generation.get())
    }

    /// Takes the spinner away, but for a folder's reading still under way, which has its own.
    fn stop_loading_unless_reading(&self) {
        let imp = self.imp();
        if imp.listing_generation.get() == imp.finished_generation.get() {
            self.set_loading(false);
        }
    }

    /// Mounts a typed address, then goes where it leads — which may be a file.
    ///
    /// The network menu has [`FilePanel::open_location`] for this. A typed address differs
    /// in what happens either side of the mount: it may name a file rather than a folder,
    /// and a failure leaves the text where it is rather than nothing at all.
    fn mount_typed(&self, uri: &str, landing: Landing, generation: u64) {
        let window = self.root().and_downcast::<gtk::Window>();
        self.wait_for_mount(generation);
        // At once, as for the menu: until the server answers, nothing else is on screen to
        // explain the wait.
        self.set_loading(true);

        remote::open(
            uri,
            window.as_ref(),
            landing,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |result| {
                    if !panel.mount_answered(generation) {
                        return;
                    }
                    match result {
                        Ok(path) => panel.settle(path, generation, 0),
                        Err(error) => panel.address_failed(error.message().as_deref()),
                    }
                }
            ),
        );
    }

    /// Finds out what `path` is, off the main thread, and goes there accordingly.
    fn settle(&self, path: PathBuf, generation: u64, archives: u32) {
        // Gio's own pool rather than ours, as in `remote::where_the_server_starts`: a hung
        // mount holds one of its threads, and nothing of ours queues behind it.
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            async move {
                // A bookmark or a completion row may name an administrator's place before
                // anything has mounted `admin:///`; and once mounted, polkit's answer may
                // have run out. Asked here, the question waits on the main loop rather
                // than on the thread below.
                if crate::admin::is_admin(&path) {
                    let window = panel.root().and_downcast::<gtk::Window>();
                    if let Err(error) = crate::admin::open(window.as_ref()).await {
                        if panel.is_current_address(generation) {
                            let message = (!crate::admin::was_dismissed(&error)).then(|| {
                                tr!("Could not act as the administrator: {}", error.message())
                            });
                            panel.address_failed(message.as_deref());
                        }
                        return;
                    }
                }
                // Said as a folder's reading says it: the list's spinner, once the question
                // has taken a moment. A mount that does not answer — rclone's, the remote
                // gone quiet — answered nothing at all, and the panel showed nothing either.
                let answered = std::rc::Rc::new(std::cell::Cell::new(false));
                glib::timeout_add_local_once(
                    super::LOADING_HINT_DELAY,
                    glib::clone!(
                        #[weak]
                        panel,
                        #[strong]
                        answered,
                        move || {
                            if !answered.get() && panel.is_current_address(generation) {
                                panel.set_loading(true);
                            }
                        }
                    ),
                );
                if !panel.is_current_address(generation) {
                    return;
                }
                let (probe, cancellable) = (path.clone(), panel.imp().address_asks.ask());
                let found = gio::spawn_blocking(move || what_is_at(&probe, &cancellable))
                    .await
                    .unwrap_or_else(|_| {
                        Found::Missing(tr!(
                            "Not found: {}",
                            crate::utils::format_path_for_display(&path)
                        ))
                    });
                answered.set(true);

                // Gone elsewhere meanwhile: that navigation has the spinner now.
                if !panel.is_current_address(generation) {
                    return;
                }
                panel.set_loading(false);
                panel.arrive(found, generation, archives);
            }
        ));
    }

    fn arrive(&self, found: Found, generation: u64, archives: u32) {
        match found {
            Found::Dir(dir) => {
                self.navigate_to(&dir);
                self.take_keyboard_after(generation);
            }
            Found::File(file) => {
                let Some(parent) = remote::parent_of(&file) else {
                    return self.address_failed(Some(&tr!(
                        "Not found: {}",
                        utils::format_path_for_display(&file)
                    )));
                };
                self.navigate_to(&parent);
                // After the navigation, which clears it; the read it started is still
                // running, and picks it up when it lands.
                *self.imp().pending_focus.borrow_mut() = Some(file);
                let keyboard_stays = self.imp().keyboard_stays.get() == generation
                    || self.keyboard_in_the_other_panel();
                self.imp().pending_keyboard_stays.set(keyboard_stays);
                self.take_keyboard_after(generation);
            }
            Found::InArchive { archive, rest } if archives < MAX_NESTED_ARCHIVES => {
                self.wait_for_mount(generation);
                crate::archive::open(
                    &archive,
                    glib::clone!(
                        #[weak(rename_to = panel)]
                        self,
                        move |result| {
                            if !panel.mount_answered(generation) {
                                return;
                            }
                            match result {
                                Ok(mounted) => {
                                    panel.settle(mounted.join(rest), generation, archives + 1)
                                }
                                Err(error) => panel.address_failed(Some(&error.message())),
                            }
                        }
                    ),
                );
            }
            Found::InArchive { archive, .. } => self.address_failed(Some(&tr!(
                "Not found: {}",
                utils::format_path_for_display(&archive)
            ))),
            Found::Missing(message) => self.address_failed(Some(&message)),
        }
    }

    /// Says that a typed line led nowhere, and leaves it in place to be corrected.
    ///
    /// `None` when the user has already been told — a password dialog they closed.
    fn address_failed(&self, message: Option<&str>) {
        if let Some(message) = message {
            self.report_error(message);
        }
        self.imp().path_entry.add_css_class("error");
    }
}
