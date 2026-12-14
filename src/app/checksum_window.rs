// SPDX-License-Identifier: GPL-3.0-or-later

//! The checksum window: the digests of the files picked, in the algorithm chosen at its
//! top, each with a button that copies it.
//!
//! Not modal, as the properties window is not: several can be open, and the panels stay
//! usable meanwhile. So the reading is a **thread of its own**, not the shared pool — a
//! digest of a large image on a server takes minutes, and a few windows at once would
//! hold every worker the listings need. It reads through GIO ([`checksum::of_file`]) with
//! a `Cancellable` that closing the window and choosing another algorithm cancel, and
//! hands back what it found through a `Mutex` the window drains ten times a second, as
//! the properties window reads its count.
//!
//! The rows are a `GtkListView`, not a `GtkListBox`: Ctrl+A and this item over a folder
//! of thousands of files is a thing that happens, and a list box builds every row at once.
//! What the list holds are snapshots of the rows ([`RowView`]), replaced where they
//! change; everything known is kept in [`Checker`], digests by file and algorithm, so going
//! back to an algorithm already read is instant.
//!
//! The digests are what [`crate::checksum`] computes; this is only their window.

use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tr::tr;

use super::AppWindow;
use crate::checksum::{self, Algorithm};
use crate::gfile::{self, Kind};
use crate::utils;

/// The algorithm a window starts in: the one chosen last.
pub(crate) const ALGORITHM_KEY: &str = "checksum-algorithm";

/// How often the window reads what the thread has found.
const REFRESH: Duration = Duration::from_millis(100);

/// How many rows the window is made tall enough for; more scroll.
const ROWS_SHOWN: usize = 6;

/// What a row of a `GtkListView` adds to what it holds: Adwaita's 2 px of padding above
/// and below, and the separator's 1 px.
const ROW_FRAME: i32 = 5;

/// A file of the window.
struct File {
    path: PathBuf,
    /// As the panel showed it: on Google Drive the title, not the id the path is made of.
    /// From a list, as the list has it.
    name: String,
    /// What a list says the digest is, in which algorithm: when checking by one.
    expected: Option<(Algorithm, String)>,
}

/// Which of its two uses the window is put to.
enum Mode {
    /// The digests of the files picked, in the algorithm chosen at the top.
    Calculate,
    /// The files a list names, each against its digest there.
    Verify {
        /// The list's name, for the title.
        list: String,
        /// Its lines that were neither an entry nor a comment.
        not_understood: usize,
    },
}

/// What reading a file came to.
#[derive(Debug, Clone, PartialEq)]
enum Outcome {
    Digest(String),
    Missing,
    Failed(String),
}

/// A row as it is shown, which is what the list holds.
#[derive(Debug, Clone, PartialEq)]
struct RowView {
    name: String,
    state: State,
    /// Whether the digest is the one expected: `None` where nothing is expected of it.
    verdict: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
enum State {
    Waiting,
    Reading,
    Done(String),
    Missing,
    Failed(String),
}

/// One run of the thread: the files it reads, and what it says about them.
struct Job {
    /// Indices into [`Checker::files`], in the order they are read.
    order: Vec<usize>,
    cancellable: gio::Cancellable,
    shared: Arc<Shared>,
}

#[derive(Default)]
struct Shared {
    /// The position in [`Job::order`] being read.
    position: AtomicUsize,
    /// Of that file: how much has been read, and its size.
    done: AtomicU64,
    size: AtomicU64,
    /// What has been found and not yet taken by the window.
    found: Mutex<Vec<(usize, Algorithm, Outcome)>>,
    /// Set after the last of `found` has been put there.
    over: AtomicBool,
}

struct Checker {
    window: glib::WeakRef<adw::Window>,
    toasts: glib::WeakRef<adw::ToastOverlay>,
    settings: gio::Settings,
    files: Vec<File>,
    /// Where a list of the digests is written relative to: the panel's folder.
    folder: PathBuf,
    algorithm: Cell<Algorithm>,
    /// Every outcome known, by file and algorithm.
    known: RefCell<HashMap<(usize, Algorithm), Outcome>>,
    /// What the list shows, row by row, to replace only the rows that change.
    shown: RefCell<Vec<RowView>>,
    rows: gio::ListStore,
    job: RefCell<Option<Job>>,
    scroller: gtk::ScrolledWindow,
    toggles: Vec<(Algorithm, gtk::ToggleButton)>,
    progress: gtk::Box,
    progress_bar: gtk::ProgressBar,
    progress_label: gtk::Label,
    /// The digest pasted to compare with, and what it came to.
    compare: adw::EntryRow,
    verdict: gtk::Label,
    copy_all: gtk::Button,
    save: gtk::Button,
    /// Lines of a list that could not be read, when checking by one.
    not_understood: Option<usize>,
    /// What checking by a list came to: a line for each kind of outcome, in its colour.
    summary: gtk::Box,
    summarized: RefCell<Vec<(String, &'static str)>>,
}

impl AppWindow {
    /// "Checksum…": the digests of the files the operations would take. Folders are left
    /// out; the menu offers the item only where there are none.
    pub(super) fn show_checksums(&self) {
        let panel = self.active_panel();
        let files: Vec<File> = panel
            .targets()
            .iter()
            .filter(|entry| !entry.is_dir())
            .map(|entry| File { path: entry.path(), name: entry.name(), expected: None })
            .collect();
        if files.is_empty() {
            return;
        }
        let Some(settings) = self.imp().settings.get().cloned() else { return };
        present(self, settings, files, panel.current_path(), Mode::Calculate);
    }

    /// "Verify the checksums": the list under the cursor is read — through GIO, off the
    /// main thread — and the files it names are checked against it, each name taken
    /// relative to the list's own folder, as `sha256sum -c` takes it.
    pub(super) fn verify_checksums(&self) {
        let Ok([entry]) = <[_; 1]>::try_from(self.active_panel().targets()) else { return };
        let Some(settings) = self.imp().settings.get().cloned() else { return };
        let path = entry.path();
        let name = entry.name();
        glib::spawn_future_local(glib::clone!(
            #[weak(rename_to = window)]
            self,
            async move {
                let read = gfile::file(&path).load_contents_future().await;
                let text = match read {
                    Ok((text, _)) => text,
                    Err(error) => {
                        window.show_toast(&tr!("Could not read \"{}\": {}", name, error.message()));
                        return;
                    }
                };
                let list = checksum::parse_list(&text);
                if list.entries.is_empty() {
                    window.show_toast(&tr!("There are no checksums in \"{}\"", name));
                    return;
                }
                let folder = path.parent().map(Path::to_path_buf).unwrap_or_default();
                let files = list
                    .entries
                    .into_iter()
                    .map(|entry| File {
                        path: folder.join(&entry.name),
                        name: entry.name.to_string_lossy().into_owned(),
                        expected: Some((entry.algorithm, entry.digest)),
                    })
                    .collect();
                let mode = Mode::Verify { list: name, not_understood: list.not_understood };
                present(&window, settings, files, folder, mode);
            }
        ));
    }
}

fn present(
    parent: &AppWindow,
    settings: gio::Settings,
    files: Vec<File>,
    folder: PathBuf,
    mode: Mode,
) {
    let title = match (&mode, files.as_slice()) {
        (Mode::Verify { list, .. }, _) => tr!("Checking by \"{}\"", list),
        (Mode::Calculate, [one]) => tr!("Checksum of \"{}\"", one.name),
        (Mode::Calculate, several) => {
            tr!("Checksums of {n} file" | "Checksums of {n} files" % several.len())
        }
    };
    let verifying = matches!(mode, Mode::Verify { .. });
    let window =
        adw::Window::builder().transient_for(parent).title(&title).default_width(640).build();

    let algorithm =
        Algorithm::from_id(&settings.string(ALGORITHM_KEY)).unwrap_or(Algorithm::Sha256);

    // The algorithms, in the header: a row of linked toggles, as a view switcher looks.
    let switcher = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    switcher.add_css_class("linked");
    let mut toggles = Vec::new();
    for choice in Algorithm::ALL {
        let toggle = gtk::ToggleButton::with_label(choice.label());
        if let Some((_, first)) = toggles.first() {
            toggle.set_group(Some(first));
        }
        toggle.set_active(choice == algorithm);
        switcher.append(&toggle);
        toggles.push((choice, toggle));
    }
    let header = adw::HeaderBar::new();
    if verifying {
        // The list says which algorithm; there is nothing to choose.
        let mut algorithms: Vec<&str> = files
            .iter()
            .filter_map(|file| file.expected.as_ref().map(|(algorithm, _)| algorithm.label()))
            .collect();
        algorithms.sort_unstable();
        algorithms.dedup();
        header.set_title_widget(Some(&adw::WindowTitle::new(&title, &algorithms.join(", "))));
        toggles.clear();
    } else {
        header.set_title_widget(Some(&switcher));
    }

    let progress_label = gtk::Label::new(None);
    progress_label.set_halign(gtk::Align::Start);
    progress_label.add_css_class("dim-label");
    let progress_bar = gtk::ProgressBar::new();
    let progress = gtk::Box::new(gtk::Orientation::Vertical, 6);
    progress.append(&progress_label);
    progress.append(&progress_bar);
    progress.set_visible(false);

    let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
    let view = gtk::ListView::builder()
        .model(&gtk::NoSelection::new(Some(rows.clone())))
        .show_separators(true)
        .build();
    // The rows' buttons take the keyboard; the list itself has nothing to offer it, and
    // with nothing else in the window it took the keyboard and drew its ring round the card.
    view.set_focusable(false);
    // Its height is set from a row measured beforehand (`fit_list`): what a list view
    // reports as its natural height is a guess made before any row exists, and the window
    // took its size from that — a row too many with one file, one cut off with four.
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .valign(gtk::Align::Start)
        .build();
    scroller.add_css_class("card");
    scroller.set_overflow(gtk::Overflow::Hidden);
    scroller.set_focusable(false);

    let compare = adw::EntryRow::builder().title(tr!("Compare with")).build();
    let paste = gtk::Button::from_icon_name("edit-paste-symbolic");
    paste.add_css_class("flat");
    paste.set_valign(gtk::Align::Center);
    paste.set_tooltip_text(Some(&tr!("Paste")));
    paste.connect_clicked(glib::clone!(
        #[weak]
        compare,
        move |paste| {
            paste.clipboard().read_text_async(
                gio::Cancellable::NONE,
                glib::clone!(
                    #[weak]
                    compare,
                    move |text| {
                        if let Ok(Some(text)) = text {
                            compare.set_text(text.trim());
                        }
                    }
                ),
            );
        }
    ));
    compare.add_suffix(&paste);
    let compare_list = gtk::ListBox::new();
    compare_list.add_css_class("boxed-list");
    compare_list.set_selection_mode(gtk::SelectionMode::None);
    compare_list.append(&compare);
    compare_list.set_visible(!verifying);
    let verdict = gtk::Label::builder().halign(gtk::Align::Start).wrap(true).visible(false).build();

    let content = gtk::Box::new(gtk::Orientation::Vertical, 12);
    content.set_margin_top(12);
    content.set_margin_bottom(18);
    content.set_margin_start(12);
    content.set_margin_end(12);
    content.append(&progress);
    content.append(&scroller);
    content.append(&compare_list);
    content.append(&verdict);
    let summary = gtk::Box::new(gtk::Orientation::Vertical, 3);
    summary.set_visible(false);
    content.append(&summary);

    let copy_all = gtk::Button::with_label(&tr!("Copy all"));
    copy_all
        .set_tooltip_text(Some(&tr!("Copy every checksum, a line each, as sha256sum writes them")));
    copy_all.set_visible(files.len() > 1);
    let save = gtk::Button::with_label(&tr!("Save…"));
    let actions = gtk::ActionBar::new();
    actions.pack_start(&save);
    actions.pack_end(&copy_all);
    actions.set_revealed(!verifying);

    let toasts = adw::ToastOverlay::new();
    toasts.set_child(Some(&content));
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&toasts));
    toolbar.add_bottom_bar(&actions);
    window.set_content(Some(&toolbar));

    let checker = Rc::new(Checker {
        window: window.downgrade(),
        toasts: toasts.downgrade(),
        settings,
        files,
        folder,
        algorithm: Cell::new(algorithm),
        known: RefCell::new(HashMap::new()),
        shown: RefCell::new(Vec::new()),
        rows,
        job: RefCell::new(None),
        scroller,
        toggles: toggles.clone(),
        progress,
        progress_bar,
        progress_label,
        compare: compare.clone(),
        verdict,
        copy_all: copy_all.clone(),
        save: save.clone(),
        not_understood: match mode {
            Mode::Verify { not_understood, .. } => Some(not_understood),
            Mode::Calculate => None,
        },
        summary,
        summarized: RefCell::new(Vec::new()),
    });

    view.set_factory(Some(&row_factory(Rc::downgrade(&checker))));
    for (choice, toggle) in toggles {
        let weak = Rc::downgrade(&checker);
        toggle.connect_toggled(move |toggle| {
            if let Some(checker) = weak.upgrade().filter(|_| toggle.is_active()) {
                checker.choose(choice);
            }
        });
    }
    let weak = Rc::downgrade(&checker);
    copy_all.connect_clicked(move |_| {
        if let Some(checker) = weak.upgrade() {
            checker.copy_all();
        }
    });
    let weak = Rc::downgrade(&checker);
    save.connect_clicked(move |_| {
        if let Some(checker) = weak.upgrade() {
            checker.save();
        }
    });
    let weak = Rc::downgrade(&checker);
    compare.connect_changed(move |_| {
        if let Some(checker) = weak.upgrade() {
            checker.compare_changed();
        }
    });

    // The widgets hold the checker weakly, and this is the one strong hold on it: it goes
    // with the window, and whatever is being read stops then (`Drop`).
    let keeper = RefCell::new(Some(Rc::clone(&checker)));
    window.connect_close_request(move |_| {
        keeper.borrow_mut().take();
        glib::Propagation::Proceed
    });

    let escape = gtk::ShortcutController::new();
    escape.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.add_controller(escape);

    checker.start();
    window.present();
    if !verifying {
        // Where a digest copied from a web page goes: Ctrl+V straight away.
        compare.grab_focus();
    }
}

impl Checker {
    /// Another algorithm, from its toggle: remembered for the next window, and read.
    fn choose(self: &Rc<Self>, algorithm: Algorithm) {
        if algorithm == self.algorithm.get() {
            return;
        }
        self.algorithm.set(algorithm);
        let _ = self.settings.set_string(ALGORITHM_KEY, algorithm.id());
        self.start();
    }

    /// What is pasted is read for its digest; one of another algorithm switches to it,
    /// through its toggle, so that the header says so.
    fn compare_changed(self: &Rc<Self>) {
        if let Some((algorithm, _)) = checksum::expected_from(&self.compare.text()) {
            if algorithm != self.algorithm.get() {
                if let Some((_, toggle)) =
                    self.toggles.iter().find(|(choice, _)| *choice == algorithm)
                {
                    toggle.set_active(true);
                }
            }
        }
        self.refresh();
    }

    /// The digest pasted, if it is one, in the algorithm the window reads.
    fn expected(&self) -> Option<String> {
        checksum::expected_from(&self.compare.text())
            .filter(|(algorithm, _)| *algorithm == self.algorithm.get())
            .map(|(_, digest)| digest)
    }

    /// Makes the list tall enough for its rows, up to [`ROWS_SHOWN`] of them, measured on
    /// a row like theirs with a digest of the algorithm's length; past that it scrolls,
    /// and takes whatever height the window is given.
    fn fit_list(&self) {
        let longest = (0..self.files.len())
            .map(|index| self.algorithm_of(index).hex_len())
            .max()
            .unwrap_or_default();
        let sample = "0".repeat(longest);
        let row = build_row();
        bind_row(&row, &RowView { name: "Xg".into(), state: State::Done(sample), verdict: None });
        let width = self.scroller.width().max(600);
        let (_, height, _, _) = row.measure(gtk::Orientation::Vertical, width);
        let shown = self.files.len().min(ROWS_SHOWN) as i32;
        self.scroller.set_min_content_height(shown * (height + ROW_FRAME));
        let many = self.files.len() > ROWS_SHOWN;
        self.scroller.set_vexpand(many);
        self.scroller.set_valign(if many { gtk::Align::Fill } else { gtk::Align::Start });
    }

    /// Reads whatever is not known yet in the algorithm now chosen, calling off a reading
    /// under way — its file is read again only if the algorithm comes back.
    fn start(self: &Rc<Self>) {
        self.stop();
        self.fit_list();
        let order: Vec<usize> = {
            let known = self.known.borrow();
            (0..self.files.len())
                .filter(|index| !known.contains_key(&(*index, self.algorithm_of(*index))))
                .collect()
        };
        if !order.is_empty() {
            let work: Vec<(usize, PathBuf, Algorithm)> = order
                .iter()
                .map(|index| (*index, self.files[*index].path.clone(), self.algorithm_of(*index)))
                .collect();
            let cancellable = gio::Cancellable::new();
            let shared = Arc::new(Shared::default());
            read(work, Arc::clone(&shared), cancellable.clone());
            self.job.replace(Some(Job { order, cancellable, shared: Arc::clone(&shared) }));
            self.watch(shared);
        }
        self.refresh();
    }

    fn stop(&self) {
        if let Some(job) = self.job.take() {
            job.cancellable.cancel();
            // What was read before the call came is kept for when the algorithm comes back.
            self.take_in(&job.shared);
        }
        self.progress.set_visible(false);
    }

    /// Moves what the thread has found so far into what is known.
    fn take_in(&self, shared: &Shared) {
        let found = std::mem::take(&mut *shared.found.lock().unwrap());
        let mut known = self.known.borrow_mut();
        for (index, algorithm, outcome) in found {
            known.insert((index, algorithm), outcome);
        }
    }

    /// Takes in what the thread has found, ten times a second, until it is over or another
    /// reading has taken its place.
    fn watch(self: &Rc<Self>, shared: Arc<Shared>) {
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(REFRESH, move || {
            let Some(checker) = weak.upgrade() else { return glib::ControlFlow::Break };
            let current =
                checker.job.borrow().as_ref().is_some_and(|job| Arc::ptr_eq(&job.shared, &shared));
            if !current {
                return glib::ControlFlow::Break;
            }
            // `over` first: what was found before it was set is all in `found` by then.
            let over = shared.over.load(Ordering::Acquire);
            checker.take_in(&shared);
            if over {
                checker.stop();
            } else {
                // Shown only once a reading has lasted a moment: most are over before it.
                checker.progress.set_visible(true);
            }
            checker.refresh();
            if over {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// The algorithm file `index` is read in: its list's, or the one chosen.
    fn algorithm_of(&self, index: usize) -> Algorithm {
        match &self.files[index].expected {
            Some((algorithm, _)) => *algorithm,
            None => self.algorithm.get(),
        }
    }

    /// The row of file `index` as it stands; `expected` is the digest pasted.
    fn view(&self, index: usize, expected: Option<&str>) -> RowView {
        let algorithm = self.algorithm_of(index);
        let state = match self.known.borrow().get(&(index, algorithm)) {
            Some(Outcome::Digest(digest)) => State::Done(digest.clone()),
            Some(Outcome::Missing) => State::Missing,
            Some(Outcome::Failed(message)) => State::Failed(message.clone()),
            None => {
                let reading = self.job.borrow().as_ref().is_some_and(|job| {
                    job.order.get(job.shared.position.load(Ordering::Relaxed)) == Some(&index)
                });
                if reading {
                    State::Reading
                } else {
                    State::Waiting
                }
            }
        };
        // A digest pasted is somebody's: with several files, a row that is not it says
        // nothing, the one that is says so.
        let verdict = match (&state, &self.files[index].expected, expected) {
            // Checking by a list: every file has its own.
            (State::Done(digest), Some((_, listed)), _) => Some(digest == listed),
            (State::Done(digest), None, Some(expected)) => {
                let matches = digest == expected;
                (matches || self.files.len() == 1).then_some(matches)
            }
            _ => None,
        };
        RowView { name: self.files[index].name.clone(), state, verdict }
    }

    /// Brings the list, the progress and the buttons up to date with what is known.
    fn refresh(&self) {
        let expected = self.expected();
        let views: Vec<RowView> =
            (0..self.files.len()).map(|index| self.view(index, expected.as_deref())).collect();
        {
            let mut shown = self.shown.borrow_mut();
            if shown.len() != views.len() {
                let objects: Vec<glib::BoxedAnyObject> =
                    views.iter().cloned().map(glib::BoxedAnyObject::new).collect();
                self.rows.splice(0, self.rows.n_items(), &objects);
            } else {
                for (index, (old, new)) in shown.iter().zip(&views).enumerate() {
                    if old != new {
                        self.rows.splice(
                            index as u32,
                            1,
                            &[glib::BoxedAnyObject::new(new.clone())],
                        );
                    }
                }
            }
            *shown = views;
        }

        if let Some(job) = self.job.borrow().as_ref() {
            let position = job.shared.position.load(Ordering::Relaxed);
            let size = job.shared.size.load(Ordering::Relaxed);
            let done = job.shared.done.load(Ordering::Relaxed);
            let within = if size > 0 { done.min(size) as f64 / size as f64 } else { 0.0 };
            let total = job.order.len();
            self.progress_bar.set_fraction((position as f64 + within) / total as f64);
            self.progress_label.set_text(&if total > 1 {
                tr!("File {} of {}", (position + 1).min(total), total)
            } else {
                tr!("{} of {}", utils::format_file_size(done), utils::format_file_size(size))
            });
        }

        let all_done = self
            .shown
            .borrow()
            .iter()
            .all(|row| !matches!(row.state, State::Waiting | State::Reading));
        let digests = self.digests().len();
        self.copy_all.set_sensitive(all_done && digests > 0);
        // A list that leaves a file out would pass `sha256sum -c` all the same.
        let whole = digests == self.files.len();
        self.save.set_sensitive(all_done && whole);
        self.save.set_tooltip_text(Some(&if all_done && !whole {
            tr!("Not every file could be read, and a list without them would pass a check")
        } else {
            tr!("Save the checksums to a file that sha256sum -c and this window can check")
        }));
        self.show_verdict(all_done);
    }

    /// What the digest pasted came to, under the field, and the field's colour — or, when
    /// checking by a list, what the check came to.
    fn show_verdict(&self, all_done: bool) {
        if let Some(not_understood) = self.not_understood {
            self.show_summary(all_done, not_understood);
            return;
        }
        let text = self.compare.text();
        let shown = self.shown.borrow();
        let matched = shown.iter().find(|row| row.verdict == Some(true));
        let (message, good) = if text.trim().is_empty() {
            (None, None)
        } else if checksum::expected_from(&text).is_none() {
            (Some(tr!("This is not a checksum")), Some(false))
        } else if let Some(row) = matched {
            let message = if self.files.len() == 1 {
                tr!("The checksums match")
            } else {
                tr!("Matches \"{}\"", row.name)
            };
            (Some(message), Some(true))
        } else if !all_done {
            (None, None)
        } else if self.files.len() == 1 {
            (Some(tr!("The checksums differ")), Some(false))
        } else {
            (Some(tr!("Matches none of the files")), Some(false))
        };

        for class in ["success", "error"] {
            self.compare.remove_css_class(class);
            self.verdict.remove_css_class(class);
        }
        if let Some(good) = good {
            let class = if good { "success" } else { "error" };
            self.compare.add_css_class(class);
            self.verdict.add_css_class(class);
        }
        self.verdict.set_visible(message.is_some());
        self.verdict.set_text(message.as_deref().unwrap_or_default());
    }

    /// What checking by a list came to, once it is over: a sentence for each kind of
    /// trouble, a whole one, as the plural forms of other languages need.
    fn show_summary(&self, all_done: bool, not_understood: usize) {
        let shown = self.shown.borrow();
        let count = |wanted: fn(&RowView) -> bool| shown.iter().filter(|row| wanted(row)).count();
        let matching = count(|row| row.verdict == Some(true));
        let differing = count(|row| row.verdict == Some(false));
        let missing = count(|row| row.state == State::Missing);
        let unreadable = count(|row| matches!(row.state, State::Failed(_)));

        // Each line in the colour of what it says: a red "1 file matches" read as trouble.
        let mut lines = Vec::new();
        if all_done {
            if matching == shown.len() {
                lines.push((
                    if matching == 1 {
                        tr!("The file matches")
                    } else {
                        tr!("All {n} file match" | "All {n} files match" % matching)
                    },
                    "success",
                ));
            } else {
                if matching > 0 {
                    lines.push((tr!("{n} file matches" | "{n} files match" % matching), "success"));
                }
                if differing > 0 {
                    lines.push((
                        tr!("{n} file does not match" | "{n} files do not match" % differing),
                        "error",
                    ));
                }
                if missing > 0 {
                    lines.push((
                        tr!("{n} file is not found" | "{n} files are not found" % missing),
                        "error",
                    ));
                }
                if unreadable > 0 {
                    lines.push((
                        tr!("{n} file could not be read"
                            | "{n} files could not be read" % unreadable),
                        "error",
                    ));
                }
            }
        }
        if not_understood > 0 {
            lines.push((
                tr!("{n} line of the list was not understood"
                    | "{n} lines of the list were not understood" % not_understood),
                "dim-label",
            ));
        }

        if *self.summarized.borrow() == lines {
            return;
        }
        while let Some(child) = self.summary.first_child() {
            self.summary.remove(&child);
        }
        for (text, class) in &lines {
            let line =
                gtk::Label::builder().label(text).halign(gtk::Align::Start).wrap(true).build();
            line.add_css_class(class);
            self.summary.append(&line);
        }
        self.summary.set_visible(!lines.is_empty());
        self.summarized.replace(lines);
    }

    /// The files read in the algorithm chosen, with their digests.
    fn digests(&self) -> Vec<(PathBuf, String)> {
        let algorithm = self.algorithm.get();
        let known = self.known.borrow();
        self.files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| match known.get(&(index, algorithm)) {
                Some(Outcome::Digest(digest)) => Some((file.path.clone(), digest.clone())),
                _ => None,
            })
            .collect()
    }

    /// Every digest, in the form of a list, names relative to the panel's folder.
    fn copy_all(&self) {
        let digests = self.digests();
        let text = checksum::format_list(&digests, &self.folder);
        self.copy(&String::from_utf8_lossy(&text), &tr!("The checksums are copied"));
    }

    /// Asks where to save the list, beside the files to begin with, and writes it there.
    fn save(self: &Rc<Self>) {
        let Some(window) = self.window.upgrade() else { return };
        let one = match self.files.as_slice() {
            [one] => Some(one.name.as_str()),
            _ => None,
        };
        let dialog = gtk::FileDialog::builder()
            .title(tr!("Save the checksums"))
            .modal(true)
            .initial_name(checksum::list_file_name(one, &self.folder, self.algorithm.get()))
            .initial_folder(&gio::File::for_path(writable_folder(&self.folder)))
            .build();
        let weak = Rc::downgrade(self);
        dialog.save(Some(&window), gio::Cancellable::NONE, move |chosen| {
            let Some(checker) = weak.upgrade() else { return };
            match chosen {
                Ok(file) => checker.write_list(file),
                Err(error) if error.matches(gtk::DialogError::Dismissed) => {}
                Err(error) => {
                    checker.toast(&tr!("Could not save the checksums: {}", error.message()))
                }
            }
        });
    }

    /// Writes the digests to `file`, the names relative to where it is.
    fn write_list(self: &Rc<Self>, file: gio::File) {
        let folder = gfile::path_of(&file)
            .and_then(|path| path.parent().map(Path::to_path_buf))
            .unwrap_or_else(|| self.folder.clone());
        let text = checksum::format_list(&self.digests(), &folder);
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let written =
                file.replace_contents_future(text, None, false, gio::FileCreateFlags::NONE).await;
            let Some(checker) = weak.upgrade() else { return };
            match written {
                Ok(_) => {
                    checker.toast(&tr!("The checksums are saved to \"{}\"", file.parse_name()))
                }
                Err((_, error)) => {
                    checker.toast(&tr!("Could not save the checksums: {}", error.message()))
                }
            }
        });
    }

    fn toast(&self, message: &str) {
        if let Some(toasts) = self.toasts.upgrade() {
            toasts.add_toast(adw::Toast::new(message));
        }
    }

    fn copy(&self, text: &str, done: &str) {
        let Some(window) = self.window.upgrade() else { return };
        window.clipboard().set_text(text);
        self.toast(done);
    }
}

/// Where a list of the digests can be saved to begin with: the files' folder, or, inside
/// an archive — which is read-only — the folder the archive is in.
fn writable_folder(folder: &Path) -> PathBuf {
    let mut folder = folder.to_path_buf();
    while let Some(location) = crate::archive::enclosing_archive(&folder) {
        match location.archive.parent() {
            Some(parent) => folder = parent.to_path_buf(),
            None => break,
        }
    }
    crate::admin::local_of(&folder).unwrap_or(folder)
}

impl Drop for Checker {
    fn drop(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancellable.cancel();
        }
    }
}

/// Reads each file of `work` in turn, on a thread of its own.
fn read(
    work: Vec<(usize, PathBuf, Algorithm)>,
    shared: Arc<Shared>,
    cancellable: gio::Cancellable,
) {
    std::thread::spawn(move || {
        for (position, (index, path, algorithm)) in work.into_iter().enumerate() {
            if cancellable.is_cancelled() {
                break;
            }
            shared.done.store(0, Ordering::Relaxed);
            shared.size.store(0, Ordering::Relaxed);
            shared.position.store(position, Ordering::Relaxed);
            let Some(outcome) = read_one(&path, algorithm, &shared, &cancellable) else { break };
            shared.found.lock().unwrap().push((index, algorithm, outcome));
        }
        shared.over.store(true, Ordering::Release);
    });
}

/// The digest of one file, or what stood in the way. `None` if it was called off.
fn read_one(
    path: &Path,
    algorithm: Algorithm,
    shared: &Shared,
    cancellable: &gio::Cancellable,
) -> Option<Outcome> {
    let failed = |error: std::io::Error| {
        if gfile::is_cancelled(&error) {
            None
        } else if error.kind() == std::io::ErrorKind::NotFound {
            Some(Outcome::Missing)
        } else {
            Some(Outcome::Failed(error.to_string()))
        }
    };
    // Asked first, and not only for the size: a FIFO would hold the read for ever.
    let info = match gfile::query(path, true, Some(cancellable)) {
        Ok(info) => info,
        Err(error) => return failed(error),
    };
    match info.kind {
        Kind::File => {}
        Kind::Dir => return Some(Outcome::Failed(tr!("This is a folder"))),
        // Followed and still a link: it leads nowhere.
        Kind::Symlink => return Some(Outcome::Failed(tr!("A link that leads nowhere"))),
        Kind::Other => return Some(Outcome::Failed(tr!("Not a regular file"))),
    }
    shared.size.store(info.size, Ordering::Relaxed);
    match checksum::of_file(path, algorithm, &shared.done, Some(cancellable)) {
        Ok(digest) => Some(Outcome::Digest(digest)),
        Err(error) => failed(error),
    }
}

/// A row: the name, below it the digest or what is happening, a mark for what went
/// wrong or what was compared, and the button that copies the digest.
fn build_row() -> gtk::Box {
    let name = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    // Pango breaks a word wrapped by its characters with a hyphen, which in a digest reads
    // as one of its characters.
    let attributes = gtk::pango::AttrList::new();
    attributes.insert(gtk::pango::AttrInt::new_insert_hyphens(false));
    let detail = gtk::Label::builder()
        .halign(gtk::Align::Start)
        .xalign(0.0)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::Char)
        // A SHA-256 on a line, a SHA-512 on two, whatever the window's width: the height
        // of the list is worked out from that (`fit_list`), and a digest that wrapped once
        // a mark appeared beside it ran past the bottom of its row.
        .width_chars(64)
        .max_width_chars(64)
        .attributes(&attributes)
        .build();
    detail.add_css_class("caption");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 3);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    text.append(&name);
    text.append(&detail);

    let mark = gtk::Image::new();
    mark.set_valign(gtk::Align::Center);
    let copy = gtk::Button::from_icon_name("edit-copy-symbolic");
    copy.add_css_class("flat");
    copy.set_valign(gtk::Align::Center);
    copy.set_tooltip_text(Some(&tr!("Copy the checksum")));

    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    row.set_margin_top(9);
    row.set_margin_bottom(9);
    row.set_margin_start(12);
    row.set_margin_end(6);
    row.append(&text);
    row.append(&mark);
    row.append(&copy);
    row
}

/// Shows `view` in a row [`build_row`] made.
fn bind_row(row: &gtk::Box, view: &RowView) {
    let Some(text) = row.first_child().and_downcast::<gtk::Box>() else { return };
    let (Some(name), Some(detail), Some(mark), Some(copy)) = (
        text.first_child().and_downcast::<gtk::Label>(),
        text.last_child().and_downcast::<gtk::Label>(),
        text.next_sibling().and_downcast::<gtk::Image>(),
        row.last_child().and_downcast::<gtk::Button>(),
    ) else {
        return;
    };

    name.set_text(&utils::sanitize_string_for_gtk(&view.name));
    for class in ["monospace", "dim-label", "error", "success"] {
        detail.remove_css_class(class);
    }
    for class in ["error", "success"] {
        mark.remove_css_class(class);
    }
    // A row is bound again and again: a warning must not keep a tick's name.
    mark.reset_property(gtk::AccessibleProperty::Label);
    mark.set_visible(false);
    copy.set_visible(false);
    match &view.state {
        State::Waiting => {
            detail.set_text(&tr!("Waiting"));
            detail.add_css_class("dim-label");
        }
        State::Reading => {
            detail.set_text(&tr!("Calculating…"));
            detail.add_css_class("dim-label");
        }
        State::Done(digest) => {
            detail.set_text(digest);
            detail.add_css_class("monospace");
            copy.set_visible(true);
        }
        State::Missing | State::Failed(_) => {
            detail.set_text(&match &view.state {
                State::Failed(message) => message.clone(),
                _ => tr!("Not found"),
            });
            detail.add_css_class("error");
            mark.set_icon_name(Some("dialog-warning-symbolic"));
            mark.add_css_class("error");
            mark.set_visible(true);
        }
    }
    if let Some(matches) = view.verdict {
        let (icon, class, said) = if matches {
            ("object-select-symbolic", "success", tr!("The checksums match"))
        } else {
            // A cross in Adwaita, beside its tick; a stop sign in Yaru.
            ("process-stop-symbolic", "error", tr!("The checksums differ"))
        };
        mark.set_icon_name(Some(icon));
        mark.add_css_class(class);
        mark.update_property(&[gtk::accessible::Property::Label(&said)]);
        mark.set_visible(true);
        detail.add_css_class(class);
    }
    // One per row, so its name says which: a screen reader and the tests both ask.
    copy.update_property(&[gtk::accessible::Property::Label(&tr!(
        "Copy the checksum of \"{}\"",
        view.name
    ))]);
    // The digest can be selected only once there is one; a selectable label also takes
    // the focus, and a "Waiting" is nothing to copy.
    detail.set_selectable(matches!(view.state, State::Done(_)));
}

fn row_factory(checker: Weak<Checker>) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();
    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        item.set_activatable(false);
        item.set_selectable(false);
        item.set_focusable(false);
        let row = build_row();
        item.set_child(Some(&row));

        let Some(copy) = row.last_child().and_downcast::<gtk::Button>() else { return };
        let checker = checker.clone();
        let weak_item = item.downgrade();
        copy.connect_clicked(move |_| {
            let (Some(checker), Some(item)) = (checker.upgrade(), weak_item.upgrade()) else {
                return;
            };
            let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
            let view = object.borrow::<RowView>();
            if let State::Done(digest) = &view.state {
                checker.copy(digest, &tr!("The checksum is copied"));
            }
        });
    });

    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else { return };
        let Some(row) = item.child().and_downcast::<gtk::Box>() else { return };
        bind_row(&row, &object.borrow::<RowView>());
    });
    factory
}
