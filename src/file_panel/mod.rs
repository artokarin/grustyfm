// SPDX-License-Identifier: GPL-3.0-or-later

//! The file panel: a `Gtk.Box` subclass whose widget tree lives in
//! [`file_panel.blp`](file_panel.blp).
//!
//! Split into submodules by responsibility:
//! [`address`] — the path entry, [`bookmarks`] — bookmarks, [`connect`] — the network menu and connecting to a server,
//! [`columns`] — the columns after the name, [`sorting`] — the list's order,
//! [`directory`] — reading a directory into the model,
//! [`handlers`] — signal wiring, [`history`] — navigation history,
//! [`context_menu`] — what a right click is about, and showing the menu,
//! [`quick_search`] — finding a name by typing it in the list,
//! [`marks`] — the cursor and the marks, as Total Commander and Midnight Commander have them,
//! [`search`] — searching the tree, and the results shown in the list,
//! [`watch`] — following what other programs change in the panel's folder,
//! [`dnd`] — dragging files out of the list and dropping them onto it,
//! [`mount_state`] — tracking volumes being mounted, [`volumes`] — the volume list.
//! The submodules extend `impl FilePanel` and reach private fields through `imp()`.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tracing::info;

/// How long a read may take before the panel admits it is working. See
/// [`FilePanel::show_loading_after_a_moment`].
const LOADING_HINT_DELAY: Duration = Duration::from_millis(200);

use crate::file_entry::FileEntry;
use crate::utils;

mod address;
mod administrator;
mod bookmarks;
mod breadcrumbs;
pub mod columns;
mod completion;
mod connect;
mod context_menu;
mod directory;
mod dnd;
mod handlers;
mod history;
mod lists;
mod mark_color;
mod marks;
mod mount_state;
mod quick_search;
mod search;
pub mod sorting;
mod volumes;
pub mod wastebasket;
mod watch;

use directory::{refresh_directory_async, refresh_directory_blocking};
use history::{NavigationHistory, Place};

pub use breadcrumbs::BREADCRUMBS_KEY;
pub(crate) use directory::entry_of;
pub use dnd::{DROP_ACTION_KEY, DROP_ASKS_KEY, DROP_MOVE_ASKS_KEY, DropAction, DropMode};
pub use mark_color::{
    MARK_COLOR_KEY, MarkColor, PALETTE, palette_names, rgb_of, rgba_of, swatch_class,
};
pub use marks::{CLICK_CLEARS_MARKS_KEY, SELECTION_STYLE_KEY, SelectionStyle};
pub use search::forget_recent;
use volumes::VolumeItem;

mod imp {
    use super::*;
    use gtk::subclass::prelude::*;
    use gtk::{
        Button, ColumnView, DropDown, Entry, MenuButton, MultiSelection, SignalListItemFactory,
        SingleSelection, TemplateChild,
    };
    use std::cell::{Cell, OnceCell, RefCell};
    use std::rc::Rc;

    use super::mount_state::MountState;

    /// Reports a message the panel cannot show itself.
    type ErrorCallback = std::boxed::Box<dyn Fn(&str)>;
    /// Reports a folder that would not open for want of permission, with the reason.
    type DeniedCallback = std::boxed::Box<dyn Fn(&std::path::Path, &str)>;
    /// Asks for the context menu, pointing where it says, and whether Shift was held as it
    /// was asked for; what it is about is pinned.
    type ContextMenuCallback = std::boxed::Box<dyn Fn(gtk::gdk::Rectangle, bool)>;
    /// Opens a place in the other panel: a breadcrumb's middle click or its menu.
    type OpenElsewhereCallback = std::boxed::Box<dyn Fn(&std::path::Path)>;
    /// Shift pressed (true) or let go while the context menu has the keyboard.
    type MenuShiftCallback = std::boxed::Box<dyn Fn(bool)>;
    /// Puts back or empties, for the wastebasket's bar: the window's, which asks first.
    type WastebasketCallback = std::boxed::Box<dyn Fn(&super::FilePanel, super::wastebasket::Ask)>;

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "src/file_panel/file_panel.blp")]
    pub struct FilePanel {
        // --- widgets from the markup ---
        #[template_child]
        pub volumes_dropdown: TemplateChild<DropDown>,
        #[template_child]
        pub button_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub list_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub network_button: TemplateChild<MenuButton>,
        #[template_child]
        pub network_list: TemplateChild<gtk::Box>,
        #[template_child]
        pub bookmarks_button: TemplateChild<MenuButton>,
        #[template_child]
        pub bookmarks_list: TemplateChild<gtk::Box>,
        #[template_child]
        pub hidden_button: TemplateChild<Button>,
        #[template_child]
        pub back_button: TemplateChild<Button>,
        #[template_child]
        pub forward_button: TemplateChild<Button>,
        #[template_child]
        pub trash_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub trash_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub trash_restore: TemplateChild<Button>,
        #[template_child]
        pub trash_empty: TemplateChild<Button>,
        #[template_child]
        pub refresh_button: TemplateChild<Button>,
        #[template_child]
        pub address_stack: TemplateChild<gtk::Stack>,
        #[template_child]
        pub path_entry: TemplateChild<Entry>,
        #[template_child]
        pub crumbs_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub crumbs_box: TemplateChild<gtk::Box>,
        #[template_child]
        pub column_view: TemplateChild<ColumnView>,
        #[template_child]
        pub name_column: TemplateChild<gtk::ColumnViewColumn>,
        #[template_child]
        pub name_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub loading_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub quick_search_field: TemplateChild<Entry>,
        #[template_child]
        pub list_scroller: TemplateChild<gtk::ScrolledWindow>,
        #[template_child]
        pub search_button: TemplateChild<Button>,
        #[template_child]
        pub admin_button: TemplateChild<gtk::ToggleButton>,
        #[template_child]
        pub folder_column: TemplateChild<gtk::ColumnViewColumn>,
        #[template_child]
        pub folder_factory: TemplateChild<SignalListItemFactory>,
        #[template_child]
        pub results_bar: TemplateChild<gtk::Box>,
        #[template_child]
        pub results_spinner: TemplateChild<gtk::Spinner>,
        #[template_child]
        pub results_icon: TemplateChild<gtk::Image>,
        #[template_child]
        pub results_label: TemplateChild<gtk::Label>,
        #[template_child]
        pub results_edit: TemplateChild<Button>,
        #[template_child]
        pub results_stop: TemplateChild<Button>,
        #[template_child]
        pub results_close: TemplateChild<Button>,

        // --- models ---
        // Created lazily: ListStore and VolumeMonitor have no Default, which
        // constructing a GObject requires. Their initialization order does not matter.
        store: OnceCell<gio::ListStore>,
        volumes_store: OnceCell<gio::ListStore>,
        /// The store in the panel's order, which is what the view and every position
        /// handed out by it index — never the store itself.
        pub(in crate::file_panel) sort_model: OnceCell<gtk::SortListModel>,
        /// The cursor: GTK's selection over the sorted store (see `marks`).
        pub(in crate::file_panel) cursor_model: OnceCell<SingleSelection>,
        /// Nautilus's selection over the same store, for `selection-style` = `selection`.
        pub(in crate::file_panel) multi_model: OnceCell<MultiSelection>,
        /// Which of the two the view shows.
        pub(in crate::file_panel) selection_style: Cell<super::marks::SelectionStyle>,
        volume_monitor: OnceCell<gio::VolumeMonitor>,

        // --- state ---
        pub current_path: RefCell<PathBuf>,
        pub show_hidden: Cell<bool>,
        // Narrower than the other fields: the types themselves are private to file_panel
        pub(in crate::file_panel) history: RefCell<NavigationHistory>,
        pub(in crate::file_panel) mount_state: RefCell<MountState<gio::Volume>>,
        /// The archives being opened, by their paths.
        pub(in crate::file_panel) archives_opening: RefCell<MountState<PathBuf>>,
        pub updating_dropdown: Cell<bool>,
        /// The read currently in flight, so a newer one can call it off.
        ///
        /// The generation counter already throws the stale listing away, but the worker
        /// had run to the end regardless — and over a server that is a round trip nobody
        /// is waiting for any more.
        pub listing_cancellable: RefCell<Option<gio::Cancellable>>,
        /// Bumped by every directory read. A read whose generation is no longer the
        /// current one has been overtaken by a later navigation and is discarded:
        /// reads finish in whatever order the disk gives them back.
        pub listing_generation: Cell<u64>,
        /// The generation of the last read that actually reached the model. Together with
        /// the one above it answers "is a read still running?", which is what decides
        /// whether the spinner comes up.
        pub finished_generation: Cell<u64>,
        /// Where the navigation being read would go back to, and the results it would put
        /// back, should the folder not open — while that read is in flight. A read started
        /// meanwhile (a refresh, another navigation) calls the navigation's off, and takes
        /// this over in its place.
        pub(in crate::file_panel) reading_reverts_to: RefCell<Option<super::Revert>>,
        /// No folder has been read into the list yet: the first, on a server, is still awaited.
        pub(in crate::file_panel) nothing_read: Cell<bool>,
        /// The history as it stood before the navigation about to be read, which moved it:
        /// put back should the folder not open. Set by the navigations, taken by the read.
        pub(in crate::file_panel) history_before: RefCell<Option<super::NavigationHistory>>,
        /// Bumped by every navigation, and by every line typed into the path entry. What a
        /// typed path names is found out asynchronously, and an answer that arrives after
        /// the user has gone somewhere else is dropped rather than obeyed.
        pub address_generation: Cell<u64>,
        /// The generation waiting for an archive or a server to be mounted, if one is.
        pub(in crate::file_panel) mount_awaited: Cell<Option<u64>>,
        /// What a typed path names, being asked: the next navigation makes it of no use.
        pub(in crate::file_panel) address_asks: crate::aside::Latest,
        /// The generation whose arrival leaves the keyboard where it is: the second of two
        /// places handed over together, which the other panel goes to (`open_handed_over`).
        pub keyboard_stays: Cell<u64>,
        /// The row to put the cursor on once the listing in flight lands: a file whose
        /// path was typed, shown in the folder it is in.
        pub pending_focus: RefCell<Option<PathBuf>>,
        /// That row gets the cursor but not the keyboard: the other panel's file, of two
        /// handed over together.
        pub pending_keyboard_stays: Cell<bool>,
        /// Rows to mark once the listing in flight lands: the other items another program
        /// asked to be shown in that folder.
        pub pending_marks: RefCell<Vec<PathBuf>>,
        pub on_activate_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
        pub on_selection_changed_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
        /// Raises a message the panel itself cannot show: the `ToastOverlay` belongs to
        /// the window, not to the panel.
        pub on_error_callback: RefCell<Option<ErrorCallback>>,
        /// A folder the user may not open, and why: the window offers to open it as the
        /// administrator.
        pub on_denied_callback: RefCell<Option<DeniedCallback>>,
        /// Handed over by the window in `initialize`: the panel needs them for the list of
        /// recently visited servers, which both panels share.
        pub settings: OnceCell<gio::Settings>,
        /// The back or forward menu, while it is up — parented to its button by hand, so
        /// it has to be taken off by hand before the panel goes.
        pub history_popover: RefCell<Option<gtk::Popover>>,
        /// The bookmarks as the menu holds them: the path entry offers them by name.
        pub(in crate::file_panel) bookmarks: RefCell<Vec<super::bookmarks::Bookmark>>,
        /// What tells the menu GTK's bookmarks file has changed.
        pub bookmarks_monitor: RefCell<Option<gio::FileMonitor>>,
        pub(in crate::file_panel) completion: RefCell<super::completion::Completion>,
        pub(in crate::file_panel) completion_widgets: OnceCell<super::completion::Widgets>,
        /// Set while the panel itself puts text into the path entry, so that nothing is
        /// completed for text the user did not type.
        pub address_quiet: Cell<bool>,
        /// The row of breadcrumbs as shown, which may run on past where the panel stands,
        /// and which of them it stands at.
        pub crumbs: RefCell<Vec<crate::remote::Crumb>>,
        pub current_crumb: Cell<usize>,
        /// A scroll to the current breadcrumb is waiting for the row to be laid out.
        pub crumb_scroll_queued: Cell<bool>,
        /// A breadcrumb's menu, while it is up: parented to its button by hand.
        pub crumb_popover: RefCell<Option<gtk::Popover>>,
        pub on_open_in_other_panel_callback: RefCell<Option<OpenElsewhereCallback>>,
        pub on_context_menu_callback: RefCell<Option<ContextMenuCallback>>,
        pub on_menu_shift_callback: RefCell<Option<MenuShiftCallback>>,
        /// The context menu, made the first time it is wanted and kept: parented to the
        /// panel by hand, so unparented by hand in `dispose`.
        pub context_popover: RefCell<Option<gtk::PopoverMenu>>,
        /// The view's columns after the name, one per `columns::Column`, in the order of
        /// `Column::ALL` — not the order on screen, which the settings decide.
        pub(in crate::file_panel) columns:
            RefCell<Vec<(super::columns::Column, gtk::ColumnViewColumn)>>,
        /// Dates in full rather than relative to today: the `full-dates` setting.
        pub full_dates: Cell<bool>,
        /// Permissions as `644` rather than `-rw-r--r--`: `numeric-permissions`.
        pub numeric_permissions: Cell<bool>,
        /// The panel's order. Shared with the model's sorter, which reads it in every
        /// comparison — an `Rc` rather than a weak reference to the panel, which would be
        /// upgraded and dropped as often.
        pub(in crate::file_panel) sort_order: Rc<Cell<super::sorting::SortOrder>>,
        /// Where the order is kept: `sort-left` or `sort-right`.
        pub(in crate::file_panel) sort_setting: OnceCell<&'static str>,
        /// Set while the panel itself puts the arrow in a header, so that the column view
        /// sorter's `changed` is not taken for a click.
        pub(in crate::file_panel) showing_sort: Cell<bool>,
        /// Whether Ctrl was held when the list was last pressed — which, for a header,
        /// says whether its click may sort (`sort-needs-ctrl`).
        pub(in crate::file_panel) pressed_with_ctrl: Cell<bool>,
        /// What the context menu now up is about, for its items to act on.
        pub(in crate::file_panel) menu_subject: RefCell<Option<Vec<FileEntry>>>,
        /// Where the cursor was when the left button went down: Shift marks from there.
        pub(in crate::file_panel) cursor_at_press: Cell<Option<u32>>,
        /// What has been typed in the list to find a name: empty while no search is on.
        pub quick_search: RefCell<String>,
        /// The row the search last went to.
        pub(in crate::file_panel) quick_search_at: RefCell<Option<FileEntry>>,
        /// The folder being watched for changes made elsewhere, and its monitor.
        pub(in crate::file_panel) watch: RefCell<Option<(PathBuf, gio::FileMonitor)>>,
        /// A reading of the watched folder is due.
        pub(in crate::file_panel) watch_timer: RefCell<Option<glib::SourceId>>,
        /// The reading of it under way, which leaving the folder calls off; and whether the
        /// folder has changed again since that began.
        pub(in crate::file_panel) watch_reading: RefCell<Option<gio::Cancellable>>,
        pub(in crate::file_panel) watch_again: Cell<bool>,
        /// What is far away in the folder and has not answered yet: kept, so that its answer
        /// is wanted (`watch`).
        pub(in crate::file_panel) unanswered: RefCell<Vec<super::directory::Unanswered>>,
        /// When the watched folder was last read for a change.
        pub(in crate::file_panel) watch_read_at: Cell<Option<std::time::Instant>>,
        /// The folder row marked as where a drag over the list would drop.
        pub(in crate::file_panel) drop_row: RefCell<Option<glib::WeakRef<gtk::Widget>>>,
        pub(in crate::file_panel) on_drop_callback: RefCell<Option<super::dnd::DropCallback>>,
        /// A drop made with the right button, waiting for its menu's answer.
        pub(in crate::file_panel) pending_drop: RefCell<Option<super::dnd::PendingDrop>>,
        /// `dnd.copy`, `dnd.move` and `dnd.cancel`, the menu's.
        pub(in crate::file_panel) drop_actions: OnceCell<gio::SimpleActionGroup>,
        /// The search whose results the list holds, while it holds them.
        pub(in crate::file_panel) results: RefCell<Option<Rc<super::search::Run>>>,
        /// How many of what the search found are in the list.
        pub(in crate::file_panel) results_taken: Cell<usize>,
        /// Takes what the search finds into the list while it goes on.
        pub(in crate::file_panel) results_timer: RefCell<Option<glib::SourceId>>,
        /// Calls off the reading again of the results' folders under way, if one is: the
        /// next one does, a new search and leaving the results.
        pub(in crate::file_panel) results_refresh: RefCell<Option<gio::Cancellable>>,
        /// Which list the panel shows: a folder's, or one with columns of its own.
        pub(in crate::file_panel) listing: Cell<super::lists::Listing>,
        /// "Deleted" and "Last opened": the wastebasket's and the recent files' own.
        pub(in crate::file_panel) deleted_column: OnceCell<gtk::ColumnViewColumn>,
        pub(in crate::file_panel) used_column: OnceCell<gtk::ColumnViewColumn>,
        /// The panel's own order, while a list with an order of its own is shown.
        pub(in crate::file_panel) panel_order: Cell<Option<super::sorting::SortOrder>>,
        /// Opens the search dialog: the window's.
        pub on_search_callback: RefCell<Option<std::boxed::Box<dyn Fn()>>>,
        pub(in crate::file_panel) on_wastebasket_callback: RefCell<Option<WastebasketCallback>>,
    }

    impl FilePanel {
        pub(in crate::file_panel) fn store(&self) -> &gio::ListStore {
            self.store.get_or_init(gio::ListStore::new::<FileEntry>)
        }

        pub(in crate::file_panel) fn volumes_store(&self) -> &gio::ListStore {
            self.volumes_store.get_or_init(gio::ListStore::new::<VolumeItem>)
        }

        /// The view's model: positions in it are positions in the sorted list. Made in
        /// `setup`.
        pub(in crate::file_panel) fn selection_model(&self) -> gtk::SelectionModel {
            match self.selection_style.get() {
                super::marks::SelectionStyle::Marks => self.cursor_model().clone().upcast(),
                super::marks::SelectionStyle::Selection => self.multi_model().clone().upcast(),
            }
        }

        pub(in crate::file_panel) fn multi_model(&self) -> &MultiSelection {
            self.multi_model.get().expect("made in setup")
        }

        pub(in crate::file_panel) fn cursor_model(&self) -> &SingleSelection {
            self.cursor_model.get().expect("made in setup")
        }

        pub(in crate::file_panel) fn volume_monitor(&self) -> &gio::VolumeMonitor {
            self.volume_monitor.get_or_init(gio::VolumeMonitor::get)
        }
    }

    #[glib::object_subclass]
    impl ObjectSubclass for FilePanel {
        const NAME: &'static str = "GrustyFmFilePanel";
        type Type = super::FilePanel;
        type ParentType = gtk::Box;

        fn class_init(klass: &mut Self::Class) {
            klass.bind_template();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for FilePanel {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }

        fn dispose(&self) {
            if let Some(popover) = self.history_popover.take() {
                popover.unparent();
            }
            if let Some(popover) = self.crumb_popover.take() {
                popover.unparent();
            }
            if let Some(popover) = self.context_popover.take() {
                popover.unparent();
            }
            self.obj().let_go();
            self.obj().drop_completion();
            // Otherwise GTK complains about template children left attached
            self.dispose_template();
        }
    }

    impl WidgetImpl for FilePanel {
        /// Focusing the panel means focusing its file list.
        fn grab_focus(&self) -> bool {
            self.column_view.grab_focus()
        }
    }

    impl BoxImpl for FilePanel {}
}

/// What a navigation being read goes back to should the folder not open: where the panel
/// stood, the search it showed there, and the history as it was.
#[derive(Clone)]
pub(in crate::file_panel) struct Revert {
    path: PathBuf,
    results: Option<std::rc::Rc<search::Run>>,
    /// Back and forward used to keep a folder that would not open, and a navigation that
    /// failed cut off everything ahead of it as well.
    history: Option<NavigationHistory>,
}

impl Revert {
    /// What a read goes back to: where it was `asked` from — or, begun while a navigation was
    /// still being read, where that one, now `called_off`, would have gone back to.
    ///
    /// The panel is told to stand in a folder before the folder is read. A navigation from one
    /// not read yet, failing, went back to that one: its path over the rows of the folder
    /// before it, and F7 and F5 went where nobody was looking.
    fn of(called_off: Option<Revert>, asked: Option<Revert>) -> Option<Revert> {
        called_off.or(asked)
    }
}

glib::wrapper! {
    pub struct FilePanel(ObjectSubclass<imp::FilePanel>)
        @extends gtk::Box, gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget, gtk::Orientable;
}

impl FilePanel {
    /// Binds the models, factories and handlers. Called from `constructed`, once the
    /// template widgets exist.
    fn setup(&self) {
        let imp = self.imp();

        self.setup_sort_model();
        imp.column_view.set_model(Some(&imp.selection_model()));

        self.setup_volume_model();
        self.install_volume_actions();
        self.setup_volume_handlers();
        self.update_volumes();

        self.connect_factories();
        self.create_list_columns();
        self.create_columns();
        self.connect_handlers();
        self.connect_marks();
        self.connect_address();
        self.setup_completion();
        for button in [imp.network_button.get(), imp.bookmarks_button.get()] {
            if let Some(popover) = button.popover() {
                self.keyboard_back_from(&popover, &button);
            }
        }
        self.connect_results();
        self.connect_wastebasket();
        self.connect_admin();
    }

    /// Sets the initial directory and whether hidden files are shown.
    ///
    /// The panel is built by the main window's template and therefore arrives "empty" —
    /// this call is what tells it where to look. The settings come along because the list
    /// of recently visited servers lives in them and is shared by both panels.
    pub fn initialize(
        &self,
        settings: &gio::Settings,
        sort_setting: &'static str,
        initial_path: PathBuf,
        show_hidden: bool,
    ) {
        let imp = self.imp();

        let _ = imp.settings.set(settings.clone());
        self.connect_network_menu();
        self.connect_columns(settings);
        self.connect_sorting(settings, sort_setting);
        self.connect_selection_style(settings);

        imp.show_hidden.set(show_hidden);
        if show_hidden {
            imp.hidden_button.set_icon_name("view-reveal-symbolic");
            imp.hidden_button.add_css_class("suggested-action");
        }

        *imp.current_path.borrow_mut() = initial_path.clone();
        *imp.history.borrow_mut() = NavigationHistory::new(Place::Folder(initial_path.clone()));
        self.set_address_text(&utils::format_path_for_display(&initial_path));
        self.sync_volume_selection();
        self.sync_admin_button(&initial_path);

        if crate::gfile::is_far(&initial_path) {
            // A home on a server, NFS as a rule: the window is up at once, and the rows come
            // when they come. Waited for here, there was no window for as long as the server
            // was busy, and none at all with one that had gone silent.
            imp.nothing_read.set(true);
            self.read_directory_into_model(&initial_path, show_hidden, None, None);
        } else {
            // Synchronous, and only here: AppWindow grabs focus straight after this, and
            // grab_focus on an empty list model leaves no focused row at all.
            let (sniff, unanswered) = refresh_directory_blocking(
                imp.store(),
                &initial_path,
                show_hidden,
                imp.sort_order.get(),
            );
            self.expect_answers(unanswered);
            if sniff {
                self.learn_unclaimed_types();
            }
            self.watch_folder(&initial_path);
        }

        // Once the panel knows where it is: the buttons are built for that place.
        self.connect_breadcrumbs();
    }

    /// Calls off all the panel waits for from a disk or a server: its window is closed. A
    /// server that has gone silent answers nothing ever, and what is asked of it is given up
    /// only when somebody says so.
    ///
    /// The window says so as it closes, and not the panel alone as it is disposed of: a mount
    /// being waited for holds the panel, and it is then not disposed of yet.
    pub(crate) fn let_go(&self) {
        let imp = self.imp();
        // First, so that an answer on its way already is nobody's.
        let generation = imp.listing_generation.get().wrapping_add(1);
        imp.listing_generation.set(generation);
        imp.finished_generation.set(generation);
        imp.address_generation.set(imp.address_generation.get().wrapping_add(1));
        imp.address_asks.no_more();
        let readings = [imp.listing_cancellable.take(), imp.results_refresh.take()];
        readings.iter().flatten().for_each(gio::Cancellable::cancel);
        imp.unanswered.take();
        self.stop_watching();
        self.stop_every_search();
        self.stop_completing();
    }

    pub fn current_path(&self) -> PathBuf {
        self.imp().current_path.borrow().clone()
    }

    pub fn refresh(&self) {
        if self.showing_results() {
            self.refresh_results();
            return;
        }
        let imp = self.imp();
        let path = self.current_path();
        // Nowhere to fall back to: this is already where the panel is — unless the panel
        // has only just been sent here and the folder is still being read, and then the
        // read takes over where that one would have gone back to.
        self.read_directory_into_model(&path, imp.show_hidden.get(), None, None);
    }

    /// Starts a directory read, discarding it if a later one has been asked for since.
    ///
    /// `revert_to` is where the panel stood before, for a read that turns out to fail. A
    /// navigation used to be gated by `exists()` and `is_dir()` on the main thread, which
    /// on a hung server mount is precisely the freeze the asynchronous read exists to
    /// avoid — so the question is put to the read itself, and the answer undoes the move.
    /// `results` is the search the panel showed there, if it showed one: put back too.
    ///
    /// Started while a navigation is still being read — a refresh pressed while a slow server
    /// answers, or another folder opened — it calls that one off and takes over both
    /// ([`Revert::of`]): the folder the panel was last seen in is where it goes back to.
    fn read_directory_into_model(
        &self,
        path: &Path,
        show_hidden: bool,
        revert_to: Option<PathBuf>,
        results: Option<std::rc::Rc<search::Run>>,
    ) {
        let imp = self.imp();
        let in_flight = imp.listing_generation.get() != imp.finished_generation.get();
        let history = imp.history_before.take().filter(|_| revert_to.is_some());
        let called_off = imp.reading_reverts_to.take().filter(|_| in_flight);
        let asked = revert_to.map(|path| Revert { path, results, history });
        let reverting = Revert::of(called_off, asked);
        // A navigation is exactly a read with somewhere to go back to; a refresh has none.
        // It is a visit once the read has succeeded, so a path that would not open is not
        // remembered.
        let visit = reverting.is_some().then(|| path.to_path_buf());
        imp.reading_reverts_to.replace(reverting);
        let generation = imp.listing_generation.get().wrapping_add(1);
        imp.listing_generation.set(generation);
        self.show_loading_after_a_moment(generation);

        // Call off whatever is still being read: its answer is already unwanted, and on a
        // server it is a thread waiting on a round trip.
        let cancellable = gio::Cancellable::new();
        if let Some(previous) = imp.listing_cancellable.replace(Some(cancellable.clone())) {
            previous.cancel();
        }

        // Weakly: a panel held for as long as a server takes to answer outlived its window,
        // and never got to calling the reading off.
        let for_check = glib::SendWeakRef::from(self.downgrade());
        let for_done = for_check.clone();
        // What the entry says now, to tell later whether the user has typed into it since.
        let shown = imp.path_entry.text().to_string();

        refresh_directory_async(
            path,
            show_hidden,
            imp.sort_order.get(),
            cancellable,
            move || {
                let panel = for_check.upgrade();
                panel.is_some_and(|panel| panel.imp().listing_generation.get() == generation)
            },
            move |mut listing| {
                let Some(panel) = for_done.upgrade() else { return };
                let revert = panel.imp().reading_reverts_to.take();
                let error = listing.error.clone();
                let (denied, sniff) = (listing.denied, listing.sniff);
                // A listing that failed is not applied: an empty model would wipe the rows
                // the panel is still rightly showing, and it is about to be put back where
                // it was. A directory that is genuinely empty *is* applied, which is what
                // clears the previous one. The same folder read again keeps its marks and
                // its cursor; another folder starts afresh.
                let nothing_read = panel.imp().nothing_read.get();
                // There are no rows to keep when it is the first one that failed: "..", then.
                if error.is_none() || (nothing_read && revert.is_none()) {
                    let kept = revert.is_none().then(|| panel.keep_place());
                    if kept.is_some() {
                        panel.keep_known(&mut listing);
                    }
                    panel.expect_answers(std::mem::take(&mut listing.unanswered));
                    directory::apply_listing(panel.imp().store(), listing);
                    if let Some(kept) = kept {
                        panel.restore_place(kept);
                    }
                    if nothing_read {
                        panel.take_keyboard_for_the_first_rows();
                    }
                }
                panel.imp().finished_generation.set(generation);
                if !panel.is_waiting_for_mount() {
                    panel.set_loading(false);
                }
                panel.sync_wastebasket_bar();
                // A directory there was no reading used to come back as an empty one,
                // which is exactly what an empty directory looks like.
                let pending_focus = panel.imp().pending_focus.take();
                let keyboard_stays = panel.imp().pending_keyboard_stays.replace(false);
                let pending_marks = panel.imp().pending_marks.take();
                if let Some(message) = error {
                    match &visit {
                        Some(place) if denied => panel.report_denied(place, &message),
                        _ => panel.report_error(&message),
                    }
                    if let Some(Revert { path: previous, results, history }) = revert {
                        // The history as it was, less the folder that would not open.
                        if let (Some(mut history), Some(failed)) = (history, &visit) {
                            history.forget(&Place::Folder(failed.clone()));
                            panel.imp().history.replace(history);
                        }
                        panel.show_where_it_stands(&previous);
                        if let Some(run) = results {
                            panel.show_results(run, false);
                        } else if nothing_read {
                            // Its own rows were never there to go back to.
                            panel.refresh();
                        }
                    }
                } else {
                    panel.imp().nothing_read.set(false);
                    if let Some(place) = visit {
                        crate::places::record(&place);
                    }
                    // Only now: a folder that would not open leaves the old one watched,
                    // which is where the panel goes back to.
                    panel.watch_folder(&panel.current_path());
                    if let Some(target) = pending_focus {
                        panel.focus_row_of(&target, !keyboard_stays);
                    }
                    if !pending_marks.is_empty() {
                        panel.mark_paths(&pending_marks);
                    }
                    // The read has taught the titles of the folders on the way, where they
                    // are not their names (Google Drive). Left alone if the user has typed
                    // into the entry meanwhile.
                    let entry = &panel.imp().path_entry;
                    let titled = utils::format_path_for_display(&panel.current_path());
                    if entry.text() == shown && shown != titled {
                        panel.set_address_text(&titled);
                    }
                    // The crumbs take their titles from the same place.
                    panel.rebuild_crumbs();
                    if sniff {
                        panel.learn_unclaimed_types();
                    }
                }
            },
        );
    }

    /// Says that the panel is working, or that it has stopped.
    ///
    /// The list underneath is left alone rather than blanked: what was there is still the
    /// truth until the new listing arrives, and a panel that empties itself on every step
    /// flickers its way through a directory tree.
    fn set_loading(&self, loading: bool) {
        let spinner = &self.imp().loading_spinner;
        spinner.set_visible(loading);
        if loading {
            spinner.start();
        } else {
            spinner.stop();
        }
    }

    /// Brings the spinner up if this read is still going when the delay is out.
    ///
    /// Delayed on purpose. Almost every read is over in a millisecond — a local directory
    /// costs one `readdir` — and a spinner that appears for a single frame is worse than
    /// no spinner at all. What is slow is slow by a lot: a server being mounted, or a
    /// share with thousands of entries in it.
    fn show_loading_after_a_moment(&self, generation: u64) {
        glib::timeout_add_local_once(
            LOADING_HINT_DELAY,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move || {
                    let imp = panel.imp();
                    let running = imp.listing_generation.get() == generation
                        && imp.finished_generation.get() != generation;
                    if running {
                        panel.set_loading(true);
                    }
                }
            ),
        );
    }

    /// Sets whether hidden files are shown (idempotent).
    pub fn set_hidden_files_state(&self, show: bool) {
        let imp = self.imp();
        if imp.show_hidden.get() == show {
            return;
        }
        imp.show_hidden.set(show);

        if show {
            imp.hidden_button.set_icon_name("view-reveal-symbolic");
            imp.hidden_button.add_css_class("suggested-action");
        } else {
            imp.hidden_button.set_icon_name("view-conceal-symbolic");
            imp.hidden_button.remove_css_class("suggested-action");
        }

        // The results answer a search, which said whether it wanted hidden files: the
        // setting is for the folder the panel goes to next.
        if self.showing_results() {
            return;
        }
        let current_path = imp.current_path.borrow().clone();
        self.read_directory_into_model(&current_path, show, None, None);
    }

    /// Whether hidden files are shown: Ctrl+H, the eye button.
    pub fn shows_hidden(&self) -> bool {
        self.imp().show_hidden.get()
    }

    pub fn toggle_hidden_files(&self) {
        self.set_hidden_files_state(!self.imp().show_hidden.get());
    }

    pub fn set_on_activate_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.imp().on_activate_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    pub fn set_on_selection_changed_callback<F>(&self, callback: F)
    where
        F: Fn() + 'static,
    {
        *self.imp().on_selection_changed_callback.borrow_mut() =
            Some(std::boxed::Box::new(callback));
    }

    /// Who to ask to show a place in the other panel: only the window knows that panel.
    pub fn set_on_open_in_other_panel_callback<F>(&self, callback: F)
    where
        F: Fn(&Path) + 'static,
    {
        *self.imp().on_open_in_other_panel_callback.borrow_mut() =
            Some(std::boxed::Box::new(callback));
    }

    pub fn set_on_error_callback<F>(&self, callback: F)
    where
        F: Fn(&str) + 'static,
    {
        *self.imp().on_error_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    /// Passes a message to whoever can show it.
    ///
    /// A method rather than an inline borrow, for the same reason as
    /// `notify_selection_changed`: inside a closure the `Ref` would outlive the upgraded
    /// weak reference and the borrow would not check.
    pub(super) fn report_error(&self, message: &str) {
        if let Some(callback) = self.imp().on_error_callback.borrow().as_ref() {
            callback(message);
        }
    }

    pub fn set_on_denied_callback<F>(&self, callback: F)
    where
        F: Fn(&Path, &str) + 'static,
    {
        *self.imp().on_denied_callback.borrow_mut() = Some(std::boxed::Box::new(callback));
    }

    /// Says that `path` would not open for want of permission; the window may offer more
    /// than the message. Without a listener, the message alone.
    fn report_denied(&self, path: &Path, message: &str) {
        match self.imp().on_denied_callback.borrow().as_ref() {
            Some(callback) => callback(path, message),
            None => self.report_error(message),
        }
    }

    /// Notifies subscribers that the cursor moved. Not that the panel is active: a cursor
    /// moves in the other panel too, when its folder is read again — the keyboard's
    /// arrival says that (`marks`).
    ///
    /// A method rather than a closure: inside one, the `Ref` from the `RefCell` would
    /// outlive the upgraded weak reference to the panel and the borrow would not check.
    fn notify_selection_changed(&self) {
        if let Some(callback) = self.imp().on_selection_changed_callback.borrow().as_ref() {
            callback();
        }
    }

    /// Puts the cursor on the row of `path`, if the listing has one, and the keyboard with
    /// it — whether or not the list has it: the rows it was on are the ones the listing has
    /// just replaced (`put_keyboard`).
    fn focus_row_of(&self, path: &Path, take_keyboard: bool) {
        let imp = self.imp();
        let model = imp.selection_model();
        let position = (0..model.n_items()).find(|&i| {
            model
                .item(i)
                .and_downcast::<FileEntry>()
                .is_some_and(|entry| !entry.is_parent() && entry.path() == path)
        });
        let Some(position) = position else { return };
        if take_keyboard {
            self.put_keyboard(position, gtk::ListScrollFlags::SELECT);
        } else {
            imp.column_view.scroll_to(position, None, gtk::ListScrollFlags::SELECT, None);
        }
    }

    fn update_nav_buttons(&self) {
        let imp = self.imp();
        let history = imp.history.borrow();
        imp.back_button.set_sensitive(history.can_go_back());
        imp.forward_button.set_sensitive(history.can_go_forward());
    }

    /// Navigates to the given directory and records it in the history.
    ///
    /// Nothing is checked here first. `exists()` and `is_dir()` are two `stat` calls, and
    /// on a share whose server has stopped answering they block the main loop for as long
    /// as the mount takes to give up — the very freeze the asynchronous read was written
    /// to avoid. The read decides instead, and puts the panel back if the answer is no.
    ///
    /// The history entry is made at once, so that the buttons follow at once, and taken
    /// back with the panel should the folder not open — the history as it was put back,
    /// what was ahead of it included. It used to stay: back led to where the panel already
    /// was, and forward to a folder that would not open.
    pub fn navigate_to(&self, new_path: &Path) {
        self.move_through_history(|history| {
            history.add(Place::Folder(new_path.to_path_buf()));
            Some(Place::Folder(new_path.to_path_buf()))
        });
    }

    /// Navigates back through the history.
    pub fn navigate_back(&self) {
        self.move_through_history(NavigationHistory::back);
    }

    /// Navigates forward through the history.
    pub fn navigate_forward(&self) {
        self.move_through_history(NavigationHistory::forward);
    }

    /// Moves the history by `step` and goes where it says — a folder with the history as it
    /// was kept by, for the read to put back should the folder not open: a folder gone that
    /// back or forward leads to is then left out, and the history stays where it stood.
    pub(in crate::file_panel) fn move_through_history(
        &self,
        step: impl FnOnce(&mut NavigationHistory) -> Option<Place>,
    ) {
        let imp = self.imp();
        let before = imp.history.borrow().clone();
        let Some(place) = step(&mut imp.history.borrow_mut()) else { return };
        if matches!(place, Place::Folder(_)) {
            imp.history_before.replace(Some(before));
        }
        self.go_to_place(place);
    }

    /// Goes to a place the history already holds: a folder is read again, the results of a
    /// search are shown as they were — with the cursor on the folder just left, when they
    /// hold it, which is how one goes through what was found.
    fn go_to_place(&self, place: Place) {
        match place {
            Place::Folder(path) => self.navigate_to_path_no_history(&path),
            Place::Results(run) => {
                let left = self.current_path();
                self.show_results(run, false);
                self.imp().pending_focus.replace(Some(left));
                self.take_pending_focus();
            }
        }
    }

    /// Updates the path, the display and the navigation buttons (no history entry).
    fn navigate_to_path_no_history(&self, new_path: &Path) {
        let imp = self.imp();
        // Whatever a typed path was still waiting for is no longer wanted.
        self.next_address_generation();
        imp.pending_focus.take();
        imp.pending_keyboard_stays.set(false);
        imp.pending_marks.take();
        self.end_quick_search();
        let results = self.leave_results();
        let previous = imp.current_path.replace(new_path.to_path_buf());
        self.show_where_it_stands(new_path);
        self.remember_if_remote(new_path);
        self.read_directory_into_model(new_path, imp.show_hidden.get(), Some(previous), results);
    }

    /// Points everything that names a location at `path`: the entry, the history buttons
    /// and the volumes dropdown.
    ///
    /// Called both when a navigation starts and when one has to be undone, which is why it
    /// is separate from reading the directory.
    fn show_where_it_stands(&self, path: &Path) {
        let imp = self.imp();
        *imp.current_path.borrow_mut() = path.to_path_buf();
        self.set_address_text(&utils::format_path_for_display(path));
        imp.path_entry.remove_css_class("error");
        self.show_whose_place(path);
        self.sync_admin_button(path);
        self.rebuild_crumbs();
        self.update_nav_buttons();
        self.sync_volume_selection();
        self.sync_listing();
        self.sync_wastebasket_bar();
    }

    /// Navigates home when the volume we are standing on is unmounted.
    pub fn navigate_home_if_in_unmounted_path(&self, unmounted_path: &Path) {
        let current = self.current_path();
        if current.starts_with(unmounted_path) {
            let home_path = glib::home_dir();
            self.navigate_to_path_no_history(&home_path);
            info!("Navigated to home directory after volume unmount");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(path: &str) -> Option<Revert> {
        let history = NavigationHistory::new(Place::Folder(PathBuf::from(path)));
        Some(Revert { path: PathBuf::from(path), results: None, history: Some(history) })
    }

    /// Where a read goes back to: the path, and the folder the history then stands at.
    fn of(called_off: Option<Revert>, asked: Option<Revert>) -> Option<(PathBuf, PathBuf)> {
        let revert = Revert::of(called_off, asked)?;
        let history = revert.history.expect("no history was kept");
        let Some(Place::Folder(at)) = history.entries().last() else { panic!("no folder") };
        Some((revert.path, at.clone()))
    }

    /// From `/a`, `/a/b` was begun, and before it was read, `/a/c`, which will not open: the
    /// panel still shows the rows of `/a`, so that is where it goes back to, history and all.
    #[test]
    fn a_navigation_that_fails_goes_back_to_the_last_folder_read() {
        let a = Some((PathBuf::from("/a"), PathBuf::from("/a")));
        assert_eq!(of(from("/a"), from("/a/b")), a);
        // A refresh meanwhile, which has nowhere of its own to go back to.
        assert_eq!(of(from("/a"), None), a);
        // Nothing was being read: where it was begun from.
        assert_eq!(of(None, from("/a")), a);
        assert!(of(None, None).is_none());
    }
}
