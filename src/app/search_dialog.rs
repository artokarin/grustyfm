// SPDX-License-Identifier: GPL-3.0-or-later

//! The search dialog: where to look and what for — the name, text inside the files, the
//! size, the date. What it asks for is a [`Fields`]; the search and its results are the
//! panel's (`file_panel::search`), which the dialog hands them to and closes.
//!
//! Opened by Ctrl+F and Alt+F7 — GNOME's window manager keeps Alt+F7 for moving a window,
//! so there it never arrives — by the main menu, and by each panel's button, which searches
//! in that panel. Over results it opens with their search, to be changed.

use adw::prelude::*;
use glib::subclass::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::cell::Cell;
use std::path::Path;
use std::rc::Rc;
use tr::tr;

use super::{AppWindow, PanelSide};
use crate::file_panel::FilePanel;
use crate::search::{AgeUnit, DateFields, Day, Fields, SizeUnit};
use crate::utils;

/// The action behind the menu's item.
const FIND_FILES: &str = "find-files";

impl AppWindow {
    /// Each panel's button, and the menu's item. The keys are the window's key controller's.
    pub(super) fn connect_search(&self) {
        let imp = self.imp();
        for panel in [imp.left_panel.get(), imp.right_panel.get()] {
            panel.set_on_search_callback(glib::clone!(
                #[weak(rename_to = window)]
                self,
                #[weak]
                panel,
                move || window.find_files(&panel)
            ));
        }
        let action = gio::ActionEntry::builder(FIND_FILES)
            .activate(|window: &AppWindow, _, _| window.find_files(&window.active_panel()))
            .build();
        self.add_action_entries([action]);
    }

    /// Opens the dialog for `panel`, made the active one: with the search its results answer,
    /// or a new one from where it stands, as the last one was asked for.
    pub(super) fn find_files(&self, panel: &FilePanel) {
        let side =
            if *panel == self.imp().left_panel.get() { PanelSide::Left } else { PanelSide::Right };
        self.activate_panel(side);
        if panel.in_wastebasket() {
            self.show_toast(&crate::trash::Block::Search.message());
            return;
        }
        let past = crate::search_history::list();
        let (fields, root) = match panel.shown_search() {
            Some(shown) => shown,
            None => {
                let last = self.imp().last_search.borrow().clone();
                let mut fields = last.or_else(|| past.first().cloned()).unwrap_or_default();
                // Hidden files as the panel has them: what is in sight is what is searched.
                fields.hidden = panel.shows_hidden();
                (fields, panel.current_path())
            }
        };
        SearchDialog::open(self, panel, &fields, &root, &past);
    }
}

/// A day to pick, or none: the ends of "between dates".
struct DateRow {
    row: adw::ActionRow,
    day: Rc<Cell<Option<Day>>>,
    calendar: gtk::Calendar,
    button: gtk::MenuButton,
    clear: gtk::Button,
}

impl DateRow {
    fn new(title: &str) -> Self {
        let row = adw::ActionRow::builder().title(title).build();
        let picked = Rc::new(Cell::new(None));
        let calendar = gtk::Calendar::new();
        let popover = gtk::Popover::builder().child(&calendar).build();
        let button = gtk::MenuButton::builder()
            .label(day_label(None))
            .popover(&popover)
            .valign(gtk::Align::Center)
            .build();
        let clear = gtk::Button::builder()
            .icon_name("edit-clear-symbolic")
            .tooltip_text(tr!("Any day"))
            .valign(gtk::Align::Center)
            .sensitive(false)
            .build();
        clear.add_css_class("flat");
        clear.update_property(&[gtk::accessible::Property::Label(&tr!("Any day"))]);
        row.add_suffix(&button);
        row.add_suffix(&clear);

        calendar.connect_day_selected(glib::clone!(
            #[strong]
            picked,
            #[weak]
            button,
            #[weak]
            clear,
            #[weak]
            popover,
            move |calendar| {
                let date = calendar.date();
                let day = Day { year: date.year(), month: date.month(), day: date.day_of_month() };
                picked.set(Some(day));
                button.set_label(&day_label(Some(day)));
                clear.set_sensitive(true);
                popover.popdown();
            }
        ));
        // A click on the day already selected — today, before anything was picked — changes
        // nothing, and GTK says nothing of it: today could not be picked at all. Caught on
        // the press, before the calendar takes it, by the day's own cell.
        let press = gtk::GestureClick::new();
        press.set_propagation_phase(gtk::PropagationPhase::Capture);
        press.connect_pressed(|gesture, _, x, y| {
            let Some(calendar) = gesture.widget().and_downcast::<gtk::Calendar>() else {
                return;
            };
            let on_selected = calendar
                .pick(x, y, gtk::PickFlags::DEFAULT)
                .and_downcast::<gtk::Label>()
                .filter(|cell| {
                    cell.has_css_class("day-number") && !cell.has_css_class("other-month")
                })
                .is_some_and(|cell| cell.label() == calendar.date().day_of_month().to_string());
            if on_selected {
                calendar.emit_by_name::<()>("day-selected", &[]);
            }
        });
        calendar.add_controller(press);
        clear.connect_clicked(glib::clone!(
            #[strong]
            picked,
            #[weak]
            button,
            move |clear| {
                picked.set(None);
                button.set_label(&day_label(None));
                clear.set_sensitive(false);
            }
        ));
        DateRow { row, day: picked, calendar, button, clear }
    }

    fn set(&self, day: Option<Day>) {
        if let Some(start) = day.and_then(Day::start) {
            self.calendar.select_day(&start);
        }
        self.day.set(day);
        self.button.set_label(&day_label(day));
        self.clear.set_sensitive(day.is_some());
    }
}

/// A day as the locale writes a date, or "any" for none.
fn day_label(day: Option<Day>) -> String {
    day.and_then(Day::start)
        .and_then(|at| at.format("%x").ok())
        .map(String::from)
        .unwrap_or_else(|| tr!("any day"))
}

/// A size bound: the amount, and its unit beside it.
struct SizeRow {
    row: adw::SpinRow,
    unit: gtk::DropDown,
}

impl SizeRow {
    fn new(title: &str) -> Self {
        let row = adw::SpinRow::with_range(0.0, 1_000_000.0, 1.0);
        row.set_title(title);
        row.set_subtitle(&tr!("0 is no limit"));
        let labels: Vec<String> = SizeUnit::ALL.iter().map(|unit| unit.label()).collect();
        let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
        let unit = gtk::DropDown::from_strings(&labels);
        unit.set_valign(gtk::Align::Center);
        unit.update_property(&[gtk::accessible::Property::Label(&tr!("Unit"))]);
        row.add_suffix(&unit);
        SizeRow { row, unit }
    }

    fn set(&self, bound: Option<(u64, SizeUnit)>) {
        let (amount, chosen) = bound.unwrap_or((0, SizeUnit::Megabytes));
        self.row.set_value(amount as f64);
        let position = SizeUnit::ALL.iter().position(|&unit| unit == chosen);
        self.unit.set_selected(position.unwrap_or(0) as u32);
    }

    fn bound(&self) -> Option<(u64, SizeUnit)> {
        let unit = SizeUnit::ALL.get(self.unit.selected() as usize).copied()?;
        Some((self.row.value().max(0.0) as u64, unit))
    }
}

struct SearchDialog {
    window: adw::Window,
    toasts: adw::ToastOverlay,
    panel: FilePanel,
    app: glib::WeakRef<AppWindow>,
    root: adw::EntryRow,
    names: adw::EntryRow,
    text: adw::EntryRow,
    case_sensitive: adw::SwitchRow,
    hidden: adw::SwitchRow,
    size: adw::ExpanderRow,
    min_size: SizeRow,
    max_size: SizeRow,
    date: adw::ExpanderRow,
    /// Recently, or between two days.
    date_kind: adw::ComboRow,
    age: adw::SpinRow,
    age_unit: gtk::DropDown,
    from: DateRow,
    to: DateRow,
    find: gtk::Button,
    /// The window is closed: the folder still being asked after is not wanted.
    closed: gio::Cancellable,
}

impl SearchDialog {
    fn open(app: &AppWindow, panel: &FilePanel, fields: &Fields, root: &Path, past: &[Fields]) {
        let window = adw::Window::builder()
            .transient_for(app)
            .modal(true)
            .title(tr!("Find Files"))
            .default_width(540)
            .build();

        // A box rather than a preferences page, which scrolls: the window grows as the size
        // and the date are opened out, and is no taller than it needs to be before.
        let page = gtk::Box::builder()
            .orientation(gtk::Orientation::Vertical)
            .spacing(24)
            .margin_top(24)
            .margin_bottom(24)
            .margin_start(24)
            .margin_end(24)
            .build();

        let place = adw::PreferencesGroup::new();
        // Over the name, which it is about.
        let what = adw::PreferencesGroup::builder()
            .description(tr!(
                "Masks are separated by \";\", as in *.rs; *.toml. Without * or ? a part of the name is looked for."
            ))
            .build();
        let root_row = adw::EntryRow::builder()
            .title(tr!("Look in"))
            .text(utils::format_path_for_display(root))
            .build();
        let names = adw::EntryRow::builder().title(tr!("Name")).build();
        let past_button = past_searches_button(past);
        names.add_suffix(&past_button);
        let text = adw::EntryRow::builder().title(tr!("Text inside")).build();
        let case_sensitive = adw::SwitchRow::builder().title(tr!("Match case in the text")).build();
        let hidden = adw::SwitchRow::builder().title(tr!("Hidden files and folders")).build();
        place.add(&root_row);
        page.append(&place);
        what.add(&names);
        what.add(&text);
        what.add(&case_sensitive);
        page.append(&what);

        let more = adw::PreferencesGroup::new();
        more.add(&hidden);
        let size = adw::ExpanderRow::builder().title(tr!("Size")).show_enable_switch(true).build();
        let min_size = SizeRow::new(&tr!("At least"));
        let max_size = SizeRow::new(&tr!("At most"));
        size.add_row(&min_size.row);
        size.add_row(&max_size.row);
        more.add(&size);

        let date =
            adw::ExpanderRow::builder().title(tr!("Modified")).show_enable_switch(true).build();
        let kinds = gtk::StringList::new(&[&tr!("Recently"), &tr!("Between dates")]);
        let date_kind = adw::ComboRow::builder().title(tr!("When")).model(&kinds).build();
        let age = adw::SpinRow::with_range(1.0, 10_000.0, 1.0);
        age.set_title(&tr!("Not older than"));
        let age_unit = gtk::DropDown::from_strings(&[]);
        age_unit.set_valign(gtk::Align::Center);
        age_unit.update_property(&[gtk::accessible::Property::Label(&tr!("Unit"))]);
        age.add_suffix(&age_unit);
        let from = DateRow::new(&tr!("From"));
        let to = DateRow::new(&tr!("To"));
        date.add_row(&date_kind);
        date.add_row(&age);
        date.add_row(&from.row);
        date.add_row(&to.row);
        more.add(&date);
        page.append(&more);

        let toasts = adw::ToastOverlay::new();
        toasts.set_child(Some(&page));
        let cancel = gtk::Button::with_label(&tr!("Cancel"));
        let find = gtk::Button::with_label(&tr!("Find"));
        find.add_css_class("suggested-action");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&cancel);
        header.pack_end(&find);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&toasts));
        window.set_content(Some(&toolbar));
        window.set_default_widget(Some(&find));

        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("window.close")),
        ));
        window.add_controller(escape);

        let dialog = Rc::new(SearchDialog {
            window: window.clone(),
            toasts,
            panel: panel.clone(),
            app: app.downgrade(),
            root: root_row,
            names,
            text,
            case_sensitive,
            hidden,
            size,
            min_size,
            max_size,
            date,
            date_kind,
            age,
            age_unit,
            from,
            to,
            find: find.clone(),
            closed: gio::Cancellable::new(),
        });
        dialog.window.connect_close_request(glib::clone!(
            #[strong(rename_to = closed)]
            dialog.closed,
            move |_| {
                closed.cancel();
                glib::Propagation::Proceed
            }
        ));
        dialog.fill(fields);
        dialog.connect(&cancel);
        dialog.connect_past(&past_button, past);
        // Before the window is up, so that the first field does not take the focus — and
        // come up with its text selected — on the way.
        dialog.names.grab_focus();
        window.present();
    }

    /// Puts a search into the fields — but where to look, which is the panel's.
    fn fill(&self, fields: &Fields) {
        self.names.set_text(&fields.names);
        self.text.set_text(&fields.text);
        self.case_sensitive.set_active(fields.case_sensitive);
        self.hidden.set_active(fields.hidden);

        let sized = fields.min_size.is_some() || fields.max_size.is_some();
        self.size.set_enable_expansion(sized);
        self.size.set_expanded(sized);
        self.min_size.set(fields.min_size);
        self.max_size.set(fields.max_size);

        let dated = fields.date != DateFields::Any;
        self.date.set_enable_expansion(dated);
        self.date.set_expanded(dated);
        let (amount, unit, from, to) = match &fields.date {
            DateFields::NotOlder { amount, unit } => (*amount, *unit, None, None),
            DateFields::Between { from, to } => (7, AgeUnit::default(), *from, *to),
            DateFields::Any => (7, AgeUnit::default(), None, None),
        };
        self.age.set_value(f64::from(amount.max(1)));
        let unit = AgeUnit::ALL.iter().position(|&known| known == unit);
        set_age_units(&self.age_unit, amount, unit.unwrap_or(0) as u32);
        self.from.set(from);
        self.to.set(to);
        let between = matches!(fields.date, DateFields::Between { .. });
        self.date_kind.set_selected(u32::from(between));
        self.show_date_kind();
    }

    /// The past searches' menu: picking one puts it into the fields.
    fn connect_past(self: &Rc<Self>, button: &gtk::MenuButton, past: &[Fields]) {
        let Some(list) =
            button.popover().and_then(|popover| popover.child()).and_downcast::<gtk::Box>()
        else {
            return;
        };
        let mut item = list.first_child();
        for fields in past {
            let Some(current) = item else {
                break;
            };
            item = current.next_sibling();
            let Ok(current) = current.downcast::<gtk::Button>() else {
                continue;
            };
            let weak = Rc::downgrade(self);
            let fields = fields.clone();
            let menu = button.clone();
            current.connect_clicked(move |_| {
                menu.popdown();
                if let Some(dialog) = weak.upgrade() {
                    dialog.fill(&fields);
                    dialog.names.grab_focus();
                }
            });
        }
    }

    fn connect(self: &Rc<Self>, cancel: &gtk::Button) {
        let weak = Rc::downgrade(self);
        self.find.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.start();
            }
        });
        // Enter in any field finds, as the default button would.
        for row in [&self.root, &self.names, &self.text] {
            let weak = Rc::downgrade(self);
            row.connect_entry_activated(move |_| {
                if let Some(dialog) = weak.upgrade() {
                    dialog.start();
                }
            });
        }
        self.root.connect_changed(|row| row.remove_css_class("error"));
        let weak = Rc::downgrade(self);
        self.date_kind.connect_selected_notify(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.show_date_kind();
            }
        });
        let unit = self.age_unit.clone();
        self.age.connect_value_notify(move |age| {
            set_age_units(&unit, age.value() as u32, unit.selected());
        });
        let window = self.window.clone();
        cancel.connect_clicked(move |_| window.close());
        // The dialog lives as long as its window: the handlers hold it only weakly, and this
        // lets go of it when the window goes, which also lets go of the window.
        let kept = std::cell::RefCell::new(Some(Rc::clone(self)));
        self.window.connect_destroy(move |_| {
            kept.take();
        });
    }

    /// "Not older than" for recently, the two days for between.
    fn show_date_kind(&self) {
        let between = self.date_kind.selected() == 1;
        self.age.set_visible(!between);
        self.from.row.set_visible(between);
        self.to.row.set_visible(between);
    }

    /// What the fields say now.
    fn fields(&self) -> Fields {
        let date = if !self.date.enables_expansion() {
            DateFields::Any
        } else if self.date_kind.selected() == 1 {
            DateFields::Between { from: self.from.day.get(), to: self.to.day.get() }
        } else {
            DateFields::NotOlder {
                amount: self.age.value().max(1.0) as u32,
                unit: AgeUnit::ALL
                    .get(self.age_unit.selected() as usize)
                    .copied()
                    .unwrap_or_default(),
            }
        };
        let sized = self.size.enables_expansion();
        Fields {
            names: self.names.text().to_string(),
            text: self.text.text().to_string(),
            case_sensitive: self.case_sensitive.is_active(),
            hidden: self.hidden.is_active(),
            min_size: sized.then(|| self.min_size.bound()).flatten(),
            max_size: sized.then(|| self.max_size.bound()).flatten(),
            date,
        }
    }

    /// Reads the folder — off the main thread, a server may be slow to say — then the rest,
    /// and hands the search to the panel; or says what is wrong and stays.
    fn start(self: &Rc<Self>) {
        if !self.find.is_sensitive() {
            return;
        }
        self.find.set_sensitive(false);
        let dialog = Rc::clone(self);
        self.panel.folder_for(&self.root.text(), &self.closed, move |folder| {
            dialog.find.set_sensitive(true);
            let root = match folder {
                Ok(root) => root,
                Err(message) => {
                    dialog.root.add_css_class("error");
                    dialog.toasts.add_toast(crate::ui::toast(&message));
                    return;
                }
            };
            let fields = dialog.fields();
            let Ok(now) = glib::DateTime::now_local() else {
                return;
            };
            match fields.query(root, &now) {
                Ok(query) => {
                    if let Some(app) = dialog.app.upgrade() {
                        app.imp().last_search.replace(Some(fields.clone()));
                    }
                    crate::search_history::record(&fields);
                    dialog.window.close();
                    dialog.panel.search(fields, query);
                }
                Err(message) => dialog.toasts.add_toast(crate::ui::toast(&message)),
            }
        });
    }
}

/// The units of "not older than", in the form `amount` asks for, `selected` kept.
fn set_age_units(dropdown: &gtk::DropDown, amount: u32, selected: u32) {
    let labels: Vec<String> = AgeUnit::ALL.iter().map(|unit| unit.label(amount)).collect();
    let labels: Vec<&str> = labels.iter().map(String::as_str).collect();
    dropdown.set_model(Some(&gtk::StringList::new(&labels)));
    dropdown.set_selected(selected);
}

/// The button beside the name that lists the searches asked for lately: a box of flat
/// buttons, as the network menu is, so that each has a name and a click over AT-SPI. Greyed
/// while there are none.
fn past_searches_button(past: &[Fields]) -> gtk::MenuButton {
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("menu");
    for fields in past {
        let lines = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let title = gtk::Label::builder()
            .label(utils::sanitize_string_for_gtk(&fields.describe()))
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .max_width_chars(40)
            .build();
        lines.append(&title);
        let filters = filters_of(fields);
        if !filters.is_empty() {
            let more = gtk::Label::builder().label(filters).xalign(0.0).build();
            more.add_css_class("dim-label");
            more.add_css_class("caption");
            lines.append(&more);
        }
        let item = gtk::Button::builder().child(&lines).build();
        item.add_css_class("flat");
        // Named by the search alone: the labels inside would run the filters on after it.
        item.update_property(&[gtk::accessible::Property::Label(&fields.describe())]);
        list.append(&item);
    }
    let popover = gtk::Popover::builder().child(&list).build();
    let button = gtk::MenuButton::builder()
        .icon_name("document-open-recent-symbolic")
        .tooltip_text(tr!("Past searches"))
        .valign(gtk::Align::Center)
        .popover(&popover)
        .sensitive(!past.is_empty())
        .build();
    button.add_css_class("flat");
    // Pinned, or it takes its name from every search in its menu, as the network button did.
    button.update_property(&[gtk::accessible::Property::Label(&tr!("Past searches"))]);
    button
}

/// What else a past search asked for, in a few words, under its name in the menu.
fn filters_of(fields: &Fields) -> String {
    let mut filters = Vec::new();
    if fields.case_sensitive && !fields.text.trim().is_empty() {
        filters.push(tr!("match case"));
    }
    if fields.hidden {
        filters.push(tr!("hidden files"));
    }
    if fields.min_size.is_some() || fields.max_size.is_some() {
        filters.push(tr!("size"));
    }
    if fields.date != DateFields::Any {
        filters.push(tr!("date"));
    }
    filters.join(", ")
}
