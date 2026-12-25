// SPDX-License-Identifier: GPL-3.0-or-later

pub(crate) mod administrator;
pub(crate) mod checksum;
pub(crate) mod checksum_window;
pub(crate) mod column_chooser;
pub(crate) mod context_menu;
pub(crate) mod copy_ops;
pub(crate) mod create_rename;
pub(crate) mod delete_ops;
pub(crate) mod dialogs;
pub(crate) mod dnd;
pub(crate) mod file_view_edit;
pub(crate) mod helpers;
pub(crate) mod history_window;
pub(crate) mod link_ops;
pub(crate) mod mark_group;
pub(crate) mod merge_question;
pub(crate) mod move_ops;
pub(crate) mod opening;
pub(crate) mod operations_view;
pub(crate) mod permissions;
pub(crate) mod preferences;
pub(crate) mod properties;
pub(crate) mod replace_dialog;
pub(crate) mod search_dialog;
pub(crate) mod shortcuts;
pub(crate) mod skip_question;
pub(crate) mod transfer_dialog;
pub(crate) mod undo;
pub(crate) mod wastebasket;
pub(crate) mod window_state;

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{Application, ApplicationWindow, EventControllerKey, gdk, gio};
use std::path::{Path, PathBuf};

use tr::tr;

use crate::file_entry::{FileEntry, Named};
use crate::file_panel::FilePanel;
use crate::file_panel::columns::Column;
use crate::file_panel::sorting::{self, SortBy};

/// What opens the history window.
pub(crate) const HISTORY_ACCEL: &str = "<Control><Shift>h";

/// What copies the paths of the marked rows or the cursor's, or the folder's.
pub(crate) const COPY_PATH_ACCEL: &str = "<Control><Shift>c";

/// What opens the properties window; Ctrl+I does too, as in Nautilus.
pub(crate) const PROPERTIES_ACCEL: &str = "<Alt>Return";

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum PanelSide {
    #[default]
    Left,
    Right,
}

mod imp {
    use super::*;
    use gtk::TemplateChild;
    use gtk::subclass::prelude::*;
    use libadwaita::ToastOverlay;
    use std::cell::{Cell, OnceCell};

    #[derive(Default, gtk::CompositeTemplate)]
    #[template(file = "src/app/app_window.blp")]
    pub struct AppWindow {
        #[template_child]
        pub left_panel: TemplateChild<FilePanel>,
        #[template_child]
        pub right_panel: TemplateChild<FilePanel>,
        #[template_child]
        pub toast_overlay: TemplateChild<ToastOverlay>,
        /// The two panels side by side, and the divider between them.
        #[template_child]
        pub panes: TemplateChild<gtk::Paned>,
        #[template_child]
        pub rename_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub view_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub edit_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub copy_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub move_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub new_folder_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub delete_button: TemplateChild<gtk::Button>,
        #[template_child]
        pub menu_button: TemplateChild<gtk::MenuButton>,
        #[template_child]
        pub operations_button: TemplateChild<gtk::MenuButton>,

        pub active_panel: Cell<PanelSide>,
        /// Kept so that handlers reached from the key controller and the toolbar can
        /// read a setting. `constructed()` runs before the application exists, so this
        /// is filled in by `AppWindow::new`.
        pub settings: OnceCell<gio::Settings>,
        /// The search last asked for, which the dialog opens with next time.
        pub last_search: std::cell::RefCell<Option<crate::search::Fields>>,
        /// The pattern Num+ or Num− last marked by, which their dialog opens with.
        pub last_mark_pattern: std::cell::RefCell<String>,
        /// Whether Shift is down, as the last key the window or its context menu saw says.
        /// Meanwhile the menu offers "Delete permanently", and the F5, F6 and F8 buttons'
        /// tooltips say what a click does (`AppWindow::sync_shift_shows`).
        pub shift_held: Cell<bool>,
        /// Whether the last press on the F8 button had Shift held: its `clicked` cannot tell.
        pub delete_press_shifted: Cell<bool>,
        /// Whether the last press on the F5 button had Shift or Ctrl held.
        pub copy_press_modified: Cell<bool>,
        /// Whether the last press on the F6 button had Shift or Ctrl held.
        pub move_press_modified: Cell<bool>,
        /// Whether the folder the context menu is about takes writing — not an archive.
        pub menu_writable: Cell<bool>,
        /// Torn down: what an operation that began here reports to another window instead.
        pub disposed: Cell<bool>,
        /// The user agreed to stop the operations; the close request lets the window go.
        pub closing_anyway: Cell<bool>,
        /// Asked to close, and waiting for operations begun a moment ago to be over.
        pub closing_soon: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for AppWindow {
        const NAME: &'static str = "GrustyFmAppWindow";
        type Type = super::AppWindow;
        type ParentType = gtk::ApplicationWindow;

        fn class_init(klass: &mut Self::Class) {
            // The panel type has to be registered before the template is parsed,
            // or GTK will not find the GrustyFmFilePanel class
            FilePanel::ensure_type();
            klass.bind_template();
            // The button handlers are declared in the markup and live on the public
            // wrapper, which is why this is the instance variant
            klass.bind_template_instance_callbacks();
        }

        fn instance_init(obj: &glib::subclass::InitializingObject<Self>) {
            obj.init_template();
        }
    }

    impl ObjectImpl for AppWindow {
        fn constructed(&self) {
            self.parent_constructed();
            self.obj().setup();
        }

        fn dispose(&self) {
            self.disposed.set(true);
            // The child and the titlebar are given back to GtkWindow before the
            // template is torn down, and the order is what matters.
            //
            // gtk_widget_dispose_template() unparents the template's widgets directly.
            // For a GtkWindow two of them — `child` and `titlebar` — are also held in
            // the window's own private fields, and gtk_widget_unparent() does not clear
            // those. Unparenting the child released the last reference to it, and the
            // GtkWindow dispose that glib chains up to afterwards then unparented the
            // freed object a second time:
            //
            //     Gtk-CRITICAL: gtk_widget_unparent: assertion 'GTK_IS_WIDGET (widget)'
            //
            // set_child(None) and set_titlebar(None) go through GtkWindow, so the
            // private fields are cleared too and it has nothing left to free.
            self.obj().set_child(None::<&gtk::Widget>);
            self.obj().set_titlebar(None::<&gtk::Widget>);
            self.dispose_template();
        }
    }

    impl WidgetImpl for AppWindow {}
    impl WindowImpl for AppWindow {}
    impl ApplicationWindowImpl for AppWindow {}
}

glib::wrapper! {
    pub struct AppWindow(ObjectSubclass<imp::AppWindow>)
        @extends gtk::ApplicationWindow, gtk::Window, gtk::Widget,
        @implements gio::ActionGroup, gio::ActionMap, gtk::Accessible, gtk::Buildable,
                    gtk::ConstraintTarget, gtk::Native, gtk::Root, gtk::ShortcutManager;
}

#[gtk::template_callbacks]
impl AppWindow {
    pub fn new(app: &Application, settings: &gio::Settings) -> Self {
        let window: Self = glib::Object::builder().property("application", app).build();

        window.imp().settings.set(settings.clone()).expect("the window was just created");

        // The histories and the journal are in already: read at the application's startup,
        // once for the process (main.rs), before the panels of any window go anywhere.
        window.install_context_actions(settings);
        window.install_operations_view();
        window.restore_size(settings);
        window.connect_close_request(|window| {
            // First, whatever the answer: a close held off by a question is harmless to
            // have saved for.
            window.save_size();
            window.close_requested()
        });
        window.install_help_overlay(app);
        window.open_home(settings);
        window.sync_copy_tooltip();
        window.sync_move_tooltip();
        settings.connect_changed(
            Some(copy_ops::COPY_AT_ONCE_KEY),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.sync_copy_tooltip()
            ),
        );
        settings.connect_changed(
            Some(move_ops::MOVE_AT_ONCE_KEY),
            glib::clone!(
                #[weak]
                window,
                move |_, _| window.sync_move_tooltip()
            ),
        );

        // Only now that the list has contents: focus grabbed on an empty model lands
        // nowhere, and no cursor shows up in the list
        let imp = window.imp();
        imp.right_panel.set_active(false);
        imp.left_panel.focus_cursor();
        window.update_button_states(&imp.left_panel);

        window
    }

    /// Signal wiring. Called from `constructed`, once the template widgets exist but
    /// while the application settings are still out of reach.
    fn setup(&self) {
        let imp = self.imp();

        // Button clicks are wired up in the markup through template callbacks; what
        // is left here is everything the markup cannot express.

        // Hotkeys are caught before any widget sees them
        let key_controller = EventControllerKey::new();
        key_controller.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_controller.connect_key_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            #[upgrade_or]
            glib::Propagation::Proceed,
            move |controller, key, _code, state| {
                // Shift alone changes nothing but what the deletion items and the F8
                // button say. Told by the key itself: a modifier's own event carries the
                // state from before it.
                if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R) {
                    window.set_shift_held(true);
                    return glib::Propagation::Proceed;
                }
                window.set_shift_held(state.contains(gdk::ModifierType::SHIFT_MASK));
                let chord = |wanted, modifiers| crate::ui::is_chord(controller, wanted, modifiers);
                let ctrl = gdk::ModifierType::CONTROL_MASK;
                let alt = gdk::ModifierType::ALT_MASK;
                let shift = gdk::ModifierType::SHIFT_MASK;
                let none = gdk::ModifierType::empty();
                match key {
                    // Not while typing: in a text field Ctrl+Z takes back the typing.
                    _ if chord(gdk::Key::z, ctrl) && !window.typing() => window.undo_latest(),
                    _ if chord(gdk::Key::c, ctrl | gdk::ModifierType::SHIFT_MASK)
                        && !window.typing() =>
                    {
                        window.copy_path()
                    }
                    // Total Commander's and Windows', and Nautilus's.
                    _ if chord(gdk::Key::Return, alt) || chord(gdk::Key::i, ctrl) => {
                        window.show_properties()
                    }
                    _ if chord(gdk::Key::h, ctrl) => window.toggle_hidden_files(),
                    // Total Commander's, Double Commander's and Nautilus's: F5 is copying.
                    _ if chord(gdk::Key::r, ctrl) => window.active_panel().refresh(),
                    // Total Commander's, ahead of F7, which takes no notice of modifiers;
                    // and Nautilus's, since GNOME's window manager keeps Alt+F7 for itself.
                    _ if chord(gdk::Key::F7, alt) || chord(gdk::Key::f, ctrl) => {
                        window.find_files(&window.active_panel())
                    }
                    // As in a browser and in Nautilus: both are there in muscle memory.
                    _ if chord(gdk::Key::l, ctrl) || chord(gdk::Key::d, alt) => {
                        window.active_panel().focus_address(None)
                    }
                    // Total Commander's, ahead of the F-keys, which take no notice of
                    // modifiers: Ctrl+F5 would otherwise copy.
                    _ if chord(gdk::Key::F3, ctrl) => window.active_panel().sort_by(SortBy::Name),
                    _ if chord(gdk::Key::F4, ctrl) => {
                        window.active_panel().sort_by(SortBy::Column(Column::Type))
                    }
                    _ if chord(gdk::Key::F5, ctrl) => {
                        window.active_panel().sort_by(SortBy::Column(Column::Modified))
                    }
                    _ if chord(gdk::Key::F6, ctrl) => {
                        window.active_panel().sort_by(SortBy::Column(Column::Size))
                    }
                    // The other way round from the dialog, and past the wastebasket: ahead
                    // of F5, F6 and F8.
                    _ if chord(gdk::Key::F5, shift) => window.copy_targets(true),
                    _ if chord(gdk::Key::F6, shift) => window.move_targets(true),
                    _ if chord(gdk::Key::F8, shift) => window.delete_targets(true),
                    gdk::Key::F2 => window.handle_rename(),
                    gdk::Key::F3 => window.handle_view(),
                    gdk::Key::F4 => window.handle_edit(),
                    gdk::Key::F5 => window.handle_copy(),
                    gdk::Key::F6 => window.handle_move(),
                    gdk::Key::F7 => window.handle_create_dir(),
                    gdk::Key::F8 => window.handle_delete(),
                    // Total Commander's and Nautilus's. Not while typing: in a text field
                    // Delete takes a character away and Shift+Delete cuts.
                    _ if (chord(gdk::Key::Delete, shift) || chord(gdk::Key::KP_Delete, shift))
                        && !window.typing() =>
                    {
                        window.delete_targets(true)
                    }
                    _ if (chord(gdk::Key::Delete, none) || chord(gdk::Key::KP_Delete, none))
                        && !window.typing() =>
                    {
                        window.delete_targets(false)
                    }
                    gdk::Key::F9 => window.open_terminal_here(),
                    // Total Commander's group marks, on the keypad: the same keys elsewhere
                    // start a quick search. Not while typing: in a text field they type.
                    _ if chord(gdk::Key::KP_Add, none) && !window.typing() => window.mark_group(),
                    _ if chord(gdk::Key::KP_Subtract, none) && !window.typing() => {
                        window.unmark_group()
                    }
                    _ if chord(gdk::Key::KP_Multiply, none) && !window.typing() => {
                        window.invert_marks()
                    }
                    // While a path is being typed, Tab completes it: the entry has it.
                    gdk::Key::Tab
                        if window.imp().left_panel.address_has_focus()
                            || window.imp().right_panel.address_has_focus() =>
                    {
                        return glib::Propagation::Proceed;
                    }
                    gdk::Key::Tab => window.handle_tab(),
                    _ => return glib::Propagation::Proceed,
                }
                glib::Propagation::Stop
            }
        ));
        key_controller.connect_key_released(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |_, key, _code, _state| {
                if matches!(key, gdk::Key::Shift_L | gdk::Key::Shift_R) {
                    window.set_shift_held(false);
                }
            }
        ));
        self.add_controller(key_controller);
        // A Shift let go in another window never reaches this one: on coming back, the
        // keyboard says what is held. Not on going: on Wayland the window stops being
        // active while its own context menu is up, and the Shift held for that menu went
        // with it (measured).
        self.connect_is_active_notify(|window| {
            if window.is_active() {
                let held = WidgetExt::display(window)
                    .default_seat()
                    .and_then(|seat| seat.keyboard())
                    .is_some_and(|keyboard| {
                        keyboard.modifier_state().contains(gdk::ModifierType::SHIFT_MASK)
                    });
                window.set_shift_held(held);
            }
        });

        // Shift+click on the F8 button deletes past the wastebasket, as in Total
        // Commander; Shift+click or Ctrl+click on F5 and F6 skips their dialog (or, with
        // `copy-at-once` or `move-at-once`, opens it).
        self.note_press_modifiers(&imp.delete_button, gdk::ModifierType::SHIFT_MASK, |imp| {
            &imp.delete_press_shifted
        });
        self.note_press_modifiers(
            &imp.copy_button,
            gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK,
            |imp| &imp.copy_press_modified,
        );
        self.note_press_modifiers(
            &imp.move_button,
            gdk::ModifierType::SHIFT_MASK | gdk::ModifierType::CONTROL_MASK,
            |imp| &imp.move_press_modified,
        );

        // The keyboard's arrival in a list decides which panel is active (`marks`)
        imp.left_panel.set_on_activate_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.activate_panel(PanelSide::Left)
        ));
        imp.right_panel.set_on_activate_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || window.activate_panel(PanelSide::Right)
        ));

        // Button states follow the cursor
        imp.left_panel.set_on_selection_changed_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || {
                if window.imp().active_panel.get() == PanelSide::Left {
                    window.update_button_states(&window.imp().left_panel);
                }
            }
        ));
        imp.right_panel.set_on_selection_changed_callback(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move || {
                if window.imp().active_panel.get() == PanelSide::Right {
                    window.update_button_states(&window.imp().right_panel);
                }
            }
        ));

        // A panel has no ToastOverlay of its own, so what it cannot report itself comes
        // up here.
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.set_on_error_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |message: &str| window.show_toast(message)
            ));
        }

        // The panel says what its menu is about and where it goes; what it offers is ours.
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.set_on_context_menu_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                #[weak]
                panel,
                move |point, shifted| window.show_context_menu(&panel, point, shifted)
            ));
            // Shift pressed or let go while the menu is up: the menu has the keyboard then.
            panel.set_on_menu_shift_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |held| window.set_shift_held(held)
            ));
        }

        // A panel says what was dropped on it and where; copying and moving are ours.
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.set_on_drop_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                #[weak]
                panel,
                move |sources, place, action| window.handle_drop(&panel, sources, place, action)
            ));
        }

        self.connect_search();
        self.connect_wastebasket();
        self.connect_admin();

        // A breadcrumb's "open in the other panel": each panel's other is the window's to say.
        for (panel, other) in [
            (imp.left_panel.get(), imp.right_panel.get()),
            (imp.right_panel.get(), imp.left_panel.get()),
        ] {
            panel.set_on_open_in_other_panel_callback(glib::clone!(
                #[weak]
                other,
                move |path: &Path| other.navigate_to(path)
            ));
        }
    }

    /// The main window last used, if there is one: what is handed over goes to it, and what the
    /// application's actions do is done in it.
    pub fn last_used(app: &Application) -> Option<Self> {
        app.windows().into_iter().find_map(|window| window.downcast().ok())
    }

    /// Has the panels of a window that closes let go of what they wait for
    /// ([`FilePanel::let_go`]).
    pub fn call_off_what_closed_windows_wait_for(app: &Application) {
        app.connect_window_removed(|_, window| {
            if let Some(window) = window.downcast_ref::<Self>()
                && !window.imp().disposed.get()
            {
                window.imp().left_panel.let_go();
                window.imp().right_panel.let_go();
            }
        });
    }

    /// The application's actions, once for the process: the menu's, a toast's "Undo", a
    /// notification's. Each asks for the window as it is activated. Installed by every window
    /// for itself, as they were, they were the last one's: close it, and in the window that was
    /// left "Preferences", "History", "About" and "Undo" did nothing.
    pub fn install_actions(app: &Application, settings: &gio::Settings) {
        let entry = |name: &str, act: fn(&Self)| {
            gio::ActionEntry::builder(name)
                .activate(move |app: &Application, _, _| {
                    if let Some(window) = Self::last_used(app) {
                        act(&window);
                    }
                })
                .build()
        };
        let preferences = gio::ActionEntry::builder("preferences")
            .activate(glib::clone!(
                #[strong]
                settings,
                move |app: &Application, _, _| {
                    if let Some(window) = Self::last_used(app) {
                        Self::show_preferences_dialog(window.upcast_ref(), &settings);
                    }
                }
            ))
            .build();
        let undo_operation = gio::ActionEntry::builder("undo-operation")
            .parameter_type(Some(&u64::static_variant_type()))
            .activate(|app: &Application, _, id: Option<&glib::Variant>| {
                let id = id.and_then(|id| id.get::<u64>());
                if let (Some(window), Some(id)) = (Self::last_used(app), id) {
                    window.undo_operation(id);
                }
            })
            .build();

        // "Keyboard Shortcuts" is not here: it is a window action, win.show-help-overlay,
        // installed with the window it opens (see shortcuts.rs).
        app.add_action_entries([
            preferences,
            undo_operation,
            entry("about", |window| Self::show_about_dialog(window.upcast_ref())),
            entry("history", Self::show_history_window),
            // Ctrl+Z is not an accelerator: those run before the focused widget does, and
            // would take Ctrl+Z from the path entry, where it takes back the typing. The
            // window's key controller has it instead, and the menu only shows it (`accel` in
            // the markup).
            entry("undo", Self::undo_latest),
            // A notification's own: the window, with the operations' list open. Plain
            // activation would build a second window.
            entry("show-operations", |window| {
                window.present();
                window.show_operations();
            }),
        ]);

        // "Undo" is offered while this session has something to undo.
        let undo_state = glib::clone!(
            #[weak]
            app,
            move || {
                let something =
                    crate::journal::with(|journal| journal.latest_in_session().is_some());
                if let Some(undo) = app.lookup_action("undo").and_downcast::<gio::SimpleAction>() {
                    undo.set_enabled(something);
                }
            }
        );
        undo_state();
        crate::journal::connect_changed(undo_state);
        // Firefox's, for its history; Ctrl+H is the hidden files here.
        app.set_accels_for_action("app.history", &[HISTORY_ACCEL]);
    }

    /// Opens the home directory in both panels and follows the hidden-files setting.
    fn open_home(&self, settings: &gio::Settings) {
        let show_hidden = settings.boolean("show-hidden-files");
        let home = std::env::home_dir().unwrap_or_else(|| PathBuf::from("/"));

        let imp = self.imp();
        imp.left_panel.initialize(settings, sorting::LEFT_KEY, home.clone(), show_hidden);
        imp.right_panel.initialize(settings, sorting::RIGHT_KEY, home, show_hidden);

        settings.connect_changed(
            Some("show-hidden-files"),
            glib::clone!(
                #[weak(rename_to = window)]
                self,
                move |settings, _key| {
                    let show = settings.boolean("show-hidden-files");
                    let imp = window.imp();
                    imp.left_panel.set_hidden_files_state(show);
                    imp.right_panel.set_hidden_files_state(show);
                }
            ),
        );
    }

    pub fn toggle_hidden_files(&self) {
        self.active_panel().toggle_hidden_files();
    }

    /// Whether the keyboard is in a text field, where keys like Ctrl+Z are its own.
    fn typing(&self) -> bool {
        GtkWindowExt::focus(self).is_some_and(|focus| focus.is::<gtk::Editable>())
    }

    /// The active panel.
    fn active_panel(&self) -> FilePanel {
        let imp = self.imp();
        match imp.active_panel.get() {
            PanelSide::Left => imp.left_panel.get(),
            PanelSide::Right => imp.right_panel.get(),
        }
    }

    /// Returns the (active, target) panels.
    fn panels(&self) -> (FilePanel, FilePanel) {
        let imp = self.imp();
        match imp.active_panel.get() {
            PanelSide::Left => (imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (imp.right_panel.get(), imp.left_panel.get()),
        }
    }

    /// The panel standing in `dir`, or else the active one.
    pub(super) fn panel_showing(&self, dir: Option<&Path>) -> FilePanel {
        let (active, other) = self.panels();
        match dir {
            Some(dir) if other.current_path() == dir && active.current_path() != dir => other,
            _ => active,
        }
    }

    /// Takes the marks off `paths` in both panels: they have been dealt with.
    pub(super) fn unmark(&self, paths: &[PathBuf]) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.unmark_paths(paths);
        }
    }

    /// Reads again every panel standing in `dir` or below it, so that what was changed there
    /// shows.
    pub(crate) fn refresh_panels_under(&self, dir: &Path) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            if panel.current_path().starts_with(dir) {
                panel.refresh();
            }
        }
    }

    /// Shows a toast notification.
    fn show_toast(&self, message: &str) {
        self.imp().toast_overlay.add_toast(crate::ui::toast(message));
    }

    /// Shows a toast with a button labelled `button` that runs `then`.
    pub(crate) fn show_toast_with_button(
        &self,
        message: &str,
        button: &str,
        then: impl Fn() + 'static,
    ) {
        let toast = crate::ui::toast(message);
        toast.set_button_label(Some(button));
        toast.connect_button_clicked(move |_| then());
        self.imp().toast_overlay.add_toast(toast);
    }

    /// Refreshes the panels that show `folder`: what an operation wrote there. On this
    /// machine the folder's watch has shown it already; on a server nothing else will.
    pub(crate) fn refresh_showing(&self, folder: &Path) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            if panel.current_path() == folder && !panel.showing_results() {
                panel.refresh();
            }
        }
    }

    /// Shows a toast of operation `id`, with a button that undoes it where that can be done: one
    /// that would only answer why not is not offered.
    fn show_toast_of(&self, message: &str, id: Option<u64>) {
        let undoable = |id: &u64| {
            crate::journal::with(|journal| journal.get(*id).is_some_and(|op| op.undoable()))
        };
        match id.filter(undoable) {
            Some(id) => self.show_toast_with_undo(message, id),
            None => self.show_toast(message),
        }
    }

    /// Shows a toast with a button that undoes operation `id`.
    fn show_toast_with_undo(&self, message: &str, id: u64) {
        self.imp().toast_overlay.add_toast(undo::undo_toast(message, id));
    }

    #[template_callback]
    fn handle_view(&self) {
        // The row under the cursor, marks or none, as in Total Commander. Asked of the row,
        // as the buttons are (`update_button_states`): an administrator's place has no path
        // for `Path::is_file` to look at.
        let panel = self.active_panel();
        if let Some(selected) = panel.cursor_entry() {
            if selected.is_dir() {
                self.show_toast(&tr!("A folder cannot be viewed"));
            } else if selected.is_broken() {
                panel.say_link_is_broken(&selected);
            } else {
                self.preview_file(&selected.path());
            }
        }
    }

    #[template_callback]
    fn handle_edit(&self) {
        let panel = self.active_panel();
        if let Some(selected) = panel.cursor_entry() {
            if !self.wastebasket_allows(&selected.path(), crate::trash::Block::Change) {
                return;
            }
            if selected.is_dir() {
                self.show_toast(&tr!("A folder cannot be edited"));
            } else if selected.is_broken() {
                panel.say_link_is_broken(&selected);
            } else {
                self.edit_file(&selected.path());
            }
        }
    }

    /// Shift pressed or let go, as the window or its context menu heard it.
    pub(super) fn set_shift_held(&self, held: bool) {
        if self.imp().shift_held.replace(held) != held {
            self.sync_shift_shows();
        }
    }

    /// Everything that says what Shift does: the menu's deletion, and the F5, F6 and F8
    /// buttons' tooltips — which GTK updates on screen while they are shown, and hands on
    /// to AT-SPI as the buttons' descriptions.
    pub(super) fn sync_shift_shows(&self) {
        self.sync_deletion_shows();
        self.sync_copy_tooltip();
        self.sync_move_tooltip();
    }

    /// Notes in `held` whether a press on `button` came with any of `modifiers`, which its
    /// `clicked` cannot tell. Caught on the press's way to the button, claimed by nothing.
    fn note_press_modifiers(
        &self,
        button: &gtk::Button,
        modifiers: gdk::ModifierType,
        held: fn(&imp::AppWindow) -> &std::cell::Cell<bool>,
    ) {
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        press.connect_pressed(glib::clone!(
            #[weak(rename_to = window)]
            self,
            move |gesture, _n_press, _x, _y| {
                held(window.imp()).set(gesture.current_event_state().intersects(modifiers));
            }
        ));
        button.add_controller(press);
    }

    /// Turns away, by the paths alone, a transfer an archive or the wastebasket does not
    /// allow — said before any dialog.
    ///
    /// Whether it goes where the files are already, or into one of them — which achieves
    /// nothing, or destroys data — asks the disk, and is not asked here, on the main
    /// thread: a dialog judges it off it, and a transfer with none looks at it with its
    /// items ([`crate::transfer_look`], `check_blocks`).
    ///
    /// The check lives here rather than on the buttons: F5/F6 arrive from the key
    /// controller straight into this method, bypassing the buttons, so greying the
    /// buttons out would have guaranteed nothing.
    fn transfer_allowed(&self, sources: &[PathBuf], target_dir: &Path, is_move: bool) -> bool {
        // An archive is read-only, so say so plainly rather than letting the operation
        // start and fail on "unsupported operation" halfway through.
        if let Some(reason) = crate::archive::transfer_block_reason(sources, target_dir, is_move) {
            self.show_toast(&reason.message());
            return false;
        }

        self.wastebasket_lets_through(sources, target_dir)
    }

    /// Turns away a copy or a move out of the wastebasket or into it: said before any
    /// dialog, which could put neither right.
    fn wastebasket_lets_through(&self, sources: &[PathBuf], target_dir: &Path) -> bool {
        match crate::trash::transfer_block(sources, target_dir) {
            Some(block) => {
                self.show_toast(&block.message());
                false
            }
            None => true,
        }
    }

    /// Turns away what the wastebasket does not allow to be done to `path`, saying why.
    pub(super) fn wastebasket_allows(&self, path: &Path, block: crate::trash::Block) -> bool {
        if crate::trash::is_inside(path) {
            self.show_toast(&block.message());
            return false;
        }
        true
    }

    /// Turns away what would put something into `panel` while it shows the results of a
    /// search: they are no folder, and what landed in the one the search began in would
    /// not be among them.
    fn panel_is_a_folder(&self, panel: &FilePanel) -> bool {
        if panel.showing_recent() {
            self.show_toast(&tr!("These are the recent files, not a folder"));
            return false;
        }
        if panel.showing_results() {
            self.show_toast(&tr!("These are search results, not a folder"));
            return false;
        }
        true
    }

    /// Turns away a move out of an archive, whatever its destination: the files could be
    /// copied there and not taken away.
    fn moving_out_allowed(&self, sources: &[PathBuf]) -> bool {
        if sources.iter().any(|source| crate::archive::is_inside(source)) {
            self.show_toast(&crate::archive::WriteBlock::MoveOutOf.message());
            return false;
        }
        true
    }

    /// Turns away an operation that would write inside an archive.
    ///
    /// Returns whether the operation may go ahead, showing the reason when it may not.
    fn write_allowed(&self, path: &Path, reason: crate::archive::WriteBlock) -> bool {
        if crate::archive::is_inside(path) {
            self.show_toast(&reason.message());
            return false;
        }

        true
    }

    /// The F5 button: at once, without the dialog, if Shift or Ctrl was held as it was
    /// pressed.
    #[template_callback]
    fn handle_copy_button(&self) {
        self.copy_targets(self.imp().copy_press_modified.take());
    }

    fn handle_copy(&self) {
        self.copy_targets(false);
    }

    /// F5, or with `other_way` Shift+F5: the active panel's targets into the other panel's
    /// folder, through the copy dialog or at once with its defaults — which of the two F5
    /// does is `copy-at-once`'s. Asked about a name already taken either way: that question
    /// is not the dialog's.
    fn copy_targets(&self, other_way: bool) {
        let (active, target) = self.panels();
        let selected = active.targets();
        if selected.is_empty() {
            return;
        }
        let selected_files: Vec<PathBuf> = selected.iter().map(FileEntry::path).collect();
        let target_path = target.current_path();
        if !self.panel_is_a_folder(&target)
            || !self.wastebasket_lets_through(&selected_files, &target_path)
        {
            return;
        }
        let window = self.upcast_ref::<ApplicationWindow>();
        if self.copies_at_once() != other_way {
            // The dialog says what is wrong with a destination under its path, where it
            // can be put right; without one, a toast says it.
            if !self.transfer_allowed(&selected_files, &target_path, false) {
                return;
            }
            Self::check_file_conflicts_and_copy(
                &selected_files,
                &crate::destination::Arrival::into(target_path.clone()),
                &target,
                self.transfer_options(transfer_dialog::Transfer::Copy),
                window,
                true,
            );
        } else {
            let named: Vec<Named> = selected.iter().map(Named::from).collect();
            Self::show_copy_dialog_multiple(window, &named, &target_path, &target);
        }
    }

    /// The F6 button: at once, without the dialog, if Shift or Ctrl was held as it was
    /// pressed.
    #[template_callback]
    fn handle_move_button(&self) {
        self.move_targets(self.imp().move_press_modified.take());
    }

    fn handle_move(&self) {
        self.move_targets(false);
    }

    /// F6, or with `other_way` Shift+F6: as `copy_targets`, for a move — `move-at-once`
    /// decides which of the two F6 does.
    fn move_targets(&self, other_way: bool) {
        let (active, target) = self.panels();
        let selected = active.targets();
        if selected.is_empty() {
            return;
        }
        let selected_files: Vec<PathBuf> = selected.iter().map(FileEntry::path).collect();
        let target_path = target.current_path();
        // Out of an archive nothing moves, wherever to: said before any dialog.
        if !self.panel_is_a_folder(&target)
            || !self.moving_out_allowed(&selected_files)
            || !self.wastebasket_lets_through(&selected_files, &target_path)
        {
            return;
        }
        if self.moves_at_once() != other_way {
            if !self.transfer_allowed(&selected_files, &target_path, true) {
                return;
            }
            Self::move_files_multiple(
                &selected_files,
                &crate::destination::Arrival::into(target_path.clone()),
                &active,
                &target,
                crate::journal::Journalled::New,
                self.transfer_options(transfer_dialog::Transfer::Move),
                true,
            );
        } else {
            let named: Vec<Named> = selected.iter().map(Named::from).collect();
            Self::show_move_dialog(
                self.upcast_ref::<ApplicationWindow>(),
                &named,
                &target_path,
                &active,
                &target,
            );
        }
    }

    #[template_callback]
    fn handle_rename(&self) {
        let panel = self.active_panel();
        if let Some(selected) = panel.cursor_entry() {
            let selected_file = selected.path();
            if !self.write_allowed(&selected_file, crate::archive::WriteBlock::Rename)
                || !self.wastebasket_allows(&selected_file, crate::trash::Block::Change)
            {
                return;
            }
            Self::rename_file(
                self.upcast_ref::<ApplicationWindow>(),
                &selected_file,
                &selected.name(),
                selected.is_dir(),
                &panel,
            );
        }
    }

    #[template_callback]
    fn handle_create_dir(&self) {
        let panel = self.active_panel();
        let current_dir = panel.current_path();
        if !self.panel_is_a_folder(&panel)
            || !self.write_allowed(&current_dir, crate::archive::WriteBlock::CreateFolder)
            || !self.wastebasket_allows(&current_dir, crate::trash::Block::CreateFolder)
        {
            return;
        }
        Self::create_directory(self.upcast_ref::<ApplicationWindow>(), &current_dir, &panel);
    }

    /// The F8 button: past the wastebasket if Shift was held as it was pressed.
    #[template_callback]
    fn handle_delete_button(&self) {
        self.delete_targets(self.imp().delete_press_shifted.take());
    }

    fn handle_delete(&self) {
        self.delete_targets(false);
    }

    fn handle_delete_permanently(&self) {
        self.delete_targets(true);
    }

    /// F8, or with `permanent` Shift+F8: the active panel's targets, into the wastebasket
    /// or past it — past it anyway where there is none.
    fn delete_targets(&self, permanent: bool) {
        let panel = self.active_panel();
        let selected = panel.targets();
        if selected.is_empty() {
            return;
        }
        // One archived file is enough: the deletion would be attempted for it and
        // refused, after the others were already gone.
        if selected.iter().any(|entry| crate::archive::is_inside(&entry.path())) {
            self.show_toast(&crate::archive::WriteBlock::Delete.message());
            return;
        }
        // In the wastebasket an item goes whole, for good; what is inside one stays with it.
        let inside = |entry: &FileEntry| {
            let path = entry.path();
            crate::trash::is_inside(&path) && !crate::trash::is_item(&path)
        };
        if selected.iter().any(inside) {
            self.show_toast(&crate::trash::Block::DeleteInside.message());
            return;
        }
        Self::delete_files_multiple(
            self.upcast_ref::<ApplicationWindow>(),
            selected.iter().map(delete_ops::Doomed::of).collect(),
            permanent,
            &panel,
        );
    }

    fn handle_tab(&self) {
        let imp = self.imp();
        let (new_side, from, to) = match imp.active_panel.get() {
            PanelSide::Left => (PanelSide::Right, imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (PanelSide::Left, imp.right_panel.get(), imp.left_panel.get()),
        };
        imp.active_panel.set(new_side);
        // Each panel keeps its cursor and its marks: only the keyboard moves.
        from.set_active(false);
        to.set_active(true);
        to.focus_cursor();
        self.update_button_states(&to);
    }

    fn activate_panel(&self, side: PanelSide) {
        let imp = self.imp();
        imp.active_panel.set(side);
        let (active, other) = match side {
            PanelSide::Left => (imp.left_panel.get(), imp.right_panel.get()),
            PanelSide::Right => (imp.right_panel.get(), imp.left_panel.get()),
        };
        active.set_active(true);
        other.set_active(false);
        self.update_button_states(&active);
    }
}
