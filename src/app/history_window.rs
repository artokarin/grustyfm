// SPDX-License-Identifier: GPL-3.0-or-later

//! The history window: one timeline of the folders visited and the file operations done,
//! the latest first, in a section per day.
//!
//! A visit is each of the latest visits the history keeps of a folder (ten at most — see
//! [`crate::places`]); an operation is one entry of the journal ([`crate::journal`]). A
//! `ListView`, not a box of rows: that is ten thousand rows at worst, and a `GtkBox` or
//! `GtkListBox` builds a widget per row up front — the lesson of the progress window. The
//! rows are rebuilt whenever the search changes or something is forgotten.
//!
//! **A day's heading is a row of its own**, neither activatable nor selectable, and not a
//! section header. With sections (`GtkSortListModel`'s section sorter and a header factory,
//! as the volumes dropdown has them) GTK 4.14 keeps the first *item* at the top edge, with
//! the first day's heading above it out of sight — measured 63 px down — and scrolling the
//! adjustment back to 0 is undone at the next layout.
//!
//! A visit opens its folder in the active panel the way typing it into the path entry would;
//! an operation shows where it left things, with the cursor on the first of them. An
//! operation that can be undone has a button for it. Every row has one that takes it out of
//! the history, named after the row, as the network menu's are.

use adw::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::journal::{self, Kind, Operation, Outcome};
use crate::places::{self, Place, Places};

use super::AppWindow;

/// One row of the timeline.
#[derive(Debug, Clone)]
enum Event {
    /// The heading of the day the rows below it belong to.
    Day(i64),
    Visit {
        place: Place,
        at: i64,
    },
    Operation(Operation),
}

impl Event {
    fn at(&self) -> i64 {
        match self {
            Self::Day(at) | Self::Visit { at, .. } => *at,
            Self::Operation(op) => op.at,
        }
    }

    /// Whether every one of `words`, lower-cased, is somewhere in what the row says.
    fn matches(&self, words: &[String]) -> bool {
        let text = match self {
            Self::Day(_) => return true,
            Self::Visit { place, .. } => place.title.to_lowercase(),
            Self::Operation(op) => {
                let (title, detail) = describe(op);
                format!("{title}\n{detail}").to_lowercase()
            }
        };
        words.iter().all(|word| text.contains(word.as_str()))
    }
}

/// The timeline: every visit and every operation shown, the latest first.
fn timeline<'a>(places: &Places, ops: impl Iterator<Item = &'a Operation>) -> Vec<Event> {
    let mut events: Vec<Event> = places
        .iter()
        .flat_map(|place| place.recent.iter().map(|&at| Event::Visit { place: place.clone(), at }))
        .chain(ops.cloned().map(Event::Operation))
        .collect();
    events.sort_by_key(|event| std::cmp::Reverse(event.at()));
    events
}

/// The rows to show: the events `words` find, with each day's heading above its first.
fn with_days(events: Vec<Event>, words: &[String]) -> Vec<Event> {
    let mut rows = Vec::new();
    let mut last_day = None;
    for event in events.into_iter().filter(|event| event.matches(words)) {
        let day = day_number(event.at());
        if last_day != Some(day) {
            rows.push(Event::Day(event.at()));
            last_day = Some(day);
        }
        rows.push(event);
    }
    rows
}

/// The day of a moment, as a number that compares: year and day of the year, locally.
fn day_number(at: i64) -> i64 {
    glib::DateTime::from_unix_local(at)
        .map_or(0, |day| i64::from(day.year()) * 1000 + i64::from(day.day_of_year()))
}

/// What an operation's row says: a sentence for what was done, and where.
fn describe(op: &Operation) -> (String, String) {
    let count = if op.items.is_empty() { op.asked as usize } else { op.items.len() };
    let one = (op.items.len() == 1).then(|| op.items[0].name());
    let title = match (op.kind, one) {
        (Kind::Copy, Some(name)) => tr!("Copied \"{}\"", name),
        (Kind::Copy, None) => tr!("Copied {n} item" | "Copied {n} items" % count),
        (Kind::Move, Some(name)) => tr!("Moved \"{}\"", name),
        (Kind::Move, None) => tr!("Moved {n} item" | "Moved {n} items" % count),
        (Kind::Trash, Some(name)) => tr!("\"{}\" moved to the wastebasket", name),
        (Kind::Trash, None) => {
            tr!("{n} item moved to the wastebasket" | "{n} items moved to the wastebasket" % count)
        }
        (Kind::Delete, Some(name)) => tr!("\"{}\" deleted permanently", name),
        (Kind::Delete, None) => {
            tr!("{n} item deleted permanently" | "{n} items deleted permanently" % count)
        }
        (Kind::Rename, _) => match op.items.first() {
            Some(item) => tr!("\"{}\" renamed to \"{}\"", item.name(), name_in(&item.to_title)),
            None => tr!("Renamed"),
        },
        (Kind::CreateFolder, _) => match op.items.first() {
            Some(item) => tr!("Folder \"{}\" created", name_in(&item.to_title)),
            None => tr!("Folder created"),
        },
        (Kind::Symlink, Some(name)) => tr!("Symbolic link to \"{}\" made", name),
        (Kind::Symlink, None) => {
            tr!("{n} symbolic link made" | "{n} symbolic links made" % count)
        }
        (Kind::HardLink, Some(name)) => tr!("Hard link to \"{}\" made", name),
        (Kind::HardLink, None) => tr!("{n} hard link made" | "{n} hard links made" % count),
        (Kind::Restore, Some(name)) => tr!("\"{}\" restored from the wastebasket", name),
        (Kind::Restore, None) => tr!("{n} item restored from the wastebasket"
            | "{n} items restored from the wastebasket" % count),
    };

    let detail = match op.items.first() {
        None => String::new(),
        Some(item) => match op.kind {
            Kind::Copy | Kind::Move | Kind::Symlink | Kind::HardLink => {
                format!("{} → {}", folder_of(&item.from_title), folder_of(&item.to_title))
            }
            Kind::CreateFolder | Kind::Restore => folder_of(&item.to_title).to_owned(),
            Kind::Trash | Kind::Delete | Kind::Rename => folder_of(&item.from_title).to_owned(),
        },
    };
    (title, detail)
}

/// How it ended, if that is not simply done: undone, cancelled, failed or done in part.
fn status(op: &Operation) -> Option<String> {
    if op.undone.is_some() {
        return Some(if op.undone_partly { tr!("Undone in part") } else { tr!("Undone") });
    }
    let done = op.items.len();
    match &op.outcome {
        Outcome::Completed => None,
        Outcome::Cancelled => Some(tr!("Cancelled")),
        Outcome::Failed(_) if done > 0 && done < op.asked as usize => {
            Some(tr!("Done in part: {} of {}", done, op.asked))
        }
        Outcome::Failed(_) => Some(tr!("Failed")),
    }
}

/// Where an operation left things, to be shown with the cursor on it: the result, or where
/// it came from if it was undone or deleted.
fn shown_at(op: &Operation) -> Option<PathBuf> {
    let item = op.items.first()?;
    let back = op.undone.is_some();
    match op.kind {
        Kind::Copy | Kind::Move | Kind::Rename | Kind::Symlink | Kind::HardLink if back => {
            item.from.clone()
        }
        Kind::Copy
        | Kind::Move
        | Kind::Rename
        | Kind::CreateFolder
        | Kind::Symlink
        | Kind::HardLink
        | Kind::Restore => item.to.clone(),
        Kind::Trash | Kind::Delete => item.from.clone(),
    }
}

/// The last component of a title.
fn name_in(title: &str) -> &str {
    let trimmed = title.trim_end_matches('/');
    trimmed.rsplit_once('/').map_or(trimmed, |(_, name)| name)
}

/// The folder a title is in.
fn folder_of(title: &str) -> &str {
    match title.trim_end_matches('/').rsplit_once('/') {
        Some(("", _)) => "/",
        Some((folder, _)) => folder,
        None => title,
    }
}

impl AppWindow {
    pub(crate) fn show_history_window(&self) {
        let window = adw::Window::builder()
            .transient_for(self)
            .modal(true)
            .title(tr!("History"))
            .default_width(680)
            .default_height(600)
            .build();

        let search = gtk::SearchEntry::builder()
            .placeholder_text(tr!("Search the history"))
            .hexpand(true)
            .build();
        // An icon, as a header bar's buttons are: a red pill there outweighed the list. The
        // question that follows is what keeps it from being a slip.
        let clear = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text(tr!("Clear History…"))
            .build();
        clear.update_property(&[gtk::accessible::Property::Label(&tr!("Clear History…"))]);

        let header = adw::HeaderBar::new();
        header.pack_start(&clear);

        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        search_row.set_margin_start(12);
        search_row.set_margin_end(12);
        search_row.set_margin_bottom(6);
        search_row.append(&search);

        let rows = gio::ListStore::new::<glib::BoxedAnyObject>();
        let view = gtk::ListView::builder()
            .model(&gtk::SingleSelection::builder().model(&rows).autoselect(false).build())
            .single_click_activate(true)
            .build();
        view.add_css_class("navigation-sidebar");
        let scroller = gtk::ScrolledWindow::builder()
            .child(&view)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .build();

        let empty = adw::StatusPage::new();
        let pages = gtk::Stack::new();
        pages.add_named(&scroller, Some("list"));
        pages.add_named(&empty, Some("empty"));

        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.add_top_bar(&search_row);
        toolbar.set_content(Some(&pages));
        window.set_content(Some(&toolbar));

        let refill = glib::clone!(
            #[weak]
            rows,
            #[weak]
            search,
            #[weak]
            pages,
            #[weak]
            empty,
            #[weak]
            clear,
            move || fill(&rows, &search, &pages, &empty, &clear)
        );
        refill();
        view.set_factory(Some(&row_factory(self, &window, refill.clone())));

        search.connect_search_changed(glib::clone!(
            #[strong]
            refill,
            move |_| refill()
        ));
        // Enter in the search opens what is at the top. The search waits a moment before it
        // reports a change, so the list is brought up to date first.
        search.connect_activate(glib::clone!(
            #[weak(rename_to = app_window)]
            self,
            #[weak]
            window,
            #[weak]
            rows,
            #[strong]
            refill,
            move |_| {
                refill();
                // The first row is a day's heading; the first event is the one after it.
                if let Some(event) = event_at(&rows, 1) {
                    app_window.open_event(&event);
                    window.close();
                }
            }
        ));
        view.connect_activate(glib::clone!(
            #[weak(rename_to = app_window)]
            self,
            #[weak]
            window,
            #[weak]
            rows,
            move |_, position| {
                if let Some(event) = event_at(&rows, position) {
                    app_window.open_event(&event);
                    window.close();
                }
            }
        ));
        clear.connect_clicked(glib::clone!(
            #[weak]
            window,
            #[strong]
            refill,
            move |_| confirm_clearing(&window, refill.clone())
        ));

        crate::ui::close_on_escape(&window);
        search.connect_stop_search(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));
        window.present();
        search.grab_focus();
    }

    /// Goes where a row leads, in the active panel.
    fn open_event(&self, event: &Event) {
        let panel = self.active_panel();
        match event {
            Event::Visit { place, .. } => panel.go_to_location(&place.location, &place.title),
            Event::Operation(op) => {
                if let Some(path) = shown_at(op) {
                    panel.show_item(&path);
                }
            }
            Event::Day(_) => {}
        }
    }
}

/// The row in `position` of the model the view shows.
fn event_at(model: &impl IsA<gio::ListModel>, position: u32) -> Option<Event> {
    model
        .item(position)
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|object| object.borrow::<Event>().clone())
}

/// Puts the rows the search asks for into the list, and says so when there are none.
fn fill(
    rows: &gio::ListStore,
    search: &gtk::SearchEntry,
    pages: &gtk::Stack,
    empty: &adw::StatusPage,
    clear: &gtk::Button,
) {
    let words: Vec<String> = search.text().split_whitespace().map(str::to_lowercase).collect();
    let all = places::with(|history, _now| journal::with(|ops| timeline(history, ops.shown())));
    let total = all.len();

    let objects: Vec<glib::BoxedAnyObject> =
        with_days(all, &words).into_iter().map(glib::BoxedAnyObject::new).collect();
    rows.splice(0, rows.n_items(), &objects);

    let enabled = places::enabled();
    search.set_sensitive(enabled);
    clear.set_sensitive(enabled && total > 0);

    if !objects.is_empty() {
        pages.set_visible_child_name("list");
        return;
    }
    if !enabled {
        empty.set_icon_name(Some("document-open-recent-symbolic"));
        empty.set_title(&tr!("History Is Off"));
        empty.set_description(Some(&tr!("Turn it on in the preferences")));
    } else if total == 0 {
        empty.set_icon_name(Some("document-open-recent-symbolic"));
        empty.set_title(&tr!("No History"));
        empty.set_description(Some(&tr!(
            "The folders you visit and what you do with files will show up here"
        )));
    } else {
        empty.set_icon_name(Some("edit-find-symbolic"));
        empty.set_title(&tr!("Nothing Found"));
        empty.set_description(None);
    }
    pages.set_visible_child_name("empty");
}

/// Asks before forgetting everything, then does. This session's operations can still be
/// undone afterwards: the journal keeps them, hidden.
fn confirm_clearing(window: &adw::Window, refill: impl Fn() + 'static) {
    let dialog = crate::ui::question(
        &tr!("Clear the history?"),
        &tr!(
            "The folders visited, the searches asked for and the file operations done will be forgotten."
        ),
    );
    dialog.add_responses(&[("cancel", &tr!("Cancel")), ("clear", &tr!("Clear"))]);
    dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose(Some(window), gio::Cancellable::NONE, move |answer| {
        if answer == "clear" {
            places::clear();
            journal::clear();
            crate::search_history::clear();
            refill();
        }
    });
}

/// The widgets of a row: an icon, a title over where it is, how an operation ended, the
/// time, the button that undoes an operation and the one that takes the row out of the
/// history — after which `refill` brings the window up to date.
fn row_factory(
    app_window: &AppWindow,
    window: &adw::Window,
    refill: impl Fn() + Clone + 'static,
) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();

    factory.connect_setup(glib::clone!(
        #[weak]
        app_window,
        #[weak]
        window,
        move |_, item| {
            let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            // A day's heading, shown alone in its row; the rest are an event's.
            row.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .hexpand(true)
                    .margin_top(12)
                    .margin_bottom(4)
                    .css_classes(["heading", "dim-label"])
                    .build(),
            );
            row.append(&gtk::Image::new());

            let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
            text.set_hexpand(true);
            text.set_valign(gtk::Align::Center);
            text.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::End)
                    .build(),
            );
            text.append(
                &gtk::Label::builder()
                    .xalign(0.0)
                    .ellipsize(gtk::pango::EllipsizeMode::Middle)
                    .css_classes(["dim-label", "caption"])
                    .build(),
            );
            row.append(&text);

            row.append(&gtk::Label::builder().css_classes(["dim-label", "caption"]).build());
            row.append(&gtk::Label::builder().css_classes(["dim-label", "numeric"]).build());

            let undo = gtk::Button::from_icon_name("edit-undo-symbolic");
            undo.add_css_class("flat");
            undo.set_valign(gtk::Align::Center);
            undo.connect_clicked(glib::clone!(
                #[weak]
                item,
                #[weak]
                app_window,
                #[weak]
                window,
                move |_| {
                    if let Some(Event::Operation(op)) = event_of(&item) {
                        // The undoing may ask questions and show progress over the main
                        // window; this one would stand in their way. The toast says how
                        // it went.
                        window.close();
                        app_window.undo_operation(op.id);
                    }
                }
            ));
            row.append(&undo);

            let forget = gtk::Button::from_icon_name("window-close-symbolic");
            forget.add_css_class("flat");
            forget.set_valign(gtk::Align::Center);
            let refill = refill.clone();
            forget.connect_clicked(glib::clone!(
                #[weak]
                item,
                move |_| {
                    match event_of(&item) {
                        Some(Event::Visit { place, .. }) => places::forget(&place.location),
                        Some(Event::Operation(op)) => journal::forget(op.id),
                        Some(Event::Day(_)) | None => return,
                    }
                    refill();
                }
            ));
            row.append(&forget);

            item.set_child(Some(&row));
        }
    ));

    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(event) = event_of(item) else { return };
        let Some(row) = item.child() else { return };

        let mut parts = Vec::new();
        let mut child = row.first_child();
        while let Some(widget) = child {
            child = widget.next_sibling();
            parts.push(widget);
        }
        let [heading, icon, text, state, when, undo, forget] = parts.as_slice() else { return };
        let is_day = matches!(event, Event::Day(_));
        heading.set_visible(is_day);
        for part in [icon, text, state, when, undo, forget] {
            part.set_visible(!is_day);
        }
        item.set_activatable(!is_day);
        item.set_selectable(!is_day);
        item.set_focusable(!is_day);
        if let Event::Day(at) = event {
            if let Some(heading) = heading.downcast_ref::<gtk::Label>() {
                heading.set_text(&day_title(at));
            }
            row.set_tooltip_text(None);
            return;
        }

        let (Some(icon), Some(state), Some(when), Some(undo), Some(forget)) = (
            icon.downcast_ref::<gtk::Image>(),
            state.downcast_ref::<gtk::Label>(),
            when.downcast_ref::<gtk::Label>(),
            undo.downcast_ref::<gtk::Button>(),
            forget.downcast_ref::<gtk::Button>(),
        ) else {
            return;
        };
        let title = text.first_child().and_downcast::<gtk::Label>();
        let detail = text.last_child().and_downcast::<gtk::Label>();

        when.set_text(&time_of_day(event.at()));
        let (name, where_, forget_label) = match &event {
            Event::Day(_) => return,
            Event::Visit { place, .. } => {
                icon.set_icon_name(Some(place_icon(&place.location, &place.title)));
                state.set_visible(false);
                undo.set_visible(false);
                row.set_tooltip_text(Some(&tr!(
                    "Visited {n} time" | "Visited {n} times" % place.visits
                )));
                let name = place.name();
                let label = tr!("Remove \"{}\" from the history", name);
                (name, place.title.clone(), label)
            }
            Event::Operation(op) => {
                icon.set_icon_name(Some(kind_icon(op.kind)));
                let status = status(op);
                state.set_visible(status.is_some());
                state.set_text(status.as_deref().unwrap_or_default());
                let (summary, where_) = describe(op);
                undo.set_visible(op.undoable());
                let label = tr!("Undo: {}", summary);
                undo.set_tooltip_text(Some(&label));
                undo.update_property(&[gtk::accessible::Property::Label(&label)]);
                row.set_tooltip_text(match &op.outcome {
                    Outcome::Failed(message) if !message.is_empty() => Some(message.as_str()),
                    _ => None,
                });
                let label = tr!("Remove from the history: {}", summary);
                (summary, where_, label)
            }
        };
        if let Some(title) = title {
            title.set_text(&name);
        }
        if let Some(detail) = detail {
            detail.set_text(&where_);
        }
        forget.set_tooltip_text(Some(&forget_label));
        forget.update_property(&[gtk::accessible::Property::Label(&forget_label)]);
    });

    factory
}

fn event_of(item: &gtk::ListItem) -> Option<Event> {
    item.item()
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|object| object.borrow::<Event>().clone())
}

fn kind_icon(kind: Kind) -> &'static str {
    match kind {
        Kind::Copy => "edit-copy-symbolic",
        Kind::Move => "edit-cut-symbolic",
        Kind::Trash => "user-trash-symbolic",
        Kind::Delete => "edit-delete-symbolic",
        Kind::Rename => "document-edit-symbolic",
        Kind::CreateFolder => "folder-new-symbolic",
        Kind::Symlink | Kind::HardLink => "insert-link-symbolic",
        Kind::Restore => "edit-undo-symbolic",
    }
}

/// A share by its scheme, a folder inside an archive by the archive on its way.
fn place_icon(location: &str, title: &str) -> &'static str {
    if !location.starts_with('/') {
        return "folder-remote-symbolic";
    }
    let inside_archive = Path::new(title)
        .ancestors()
        .skip(1)
        .any(|ancestor| ancestor.extension().is_some() && crate::archive::is_archive(ancestor));
    if inside_archive { "package-x-generic-symbolic" } else { "folder-symbolic" }
}

/// The time of day, in the user's locale: the day is the section's heading.
fn time_of_day(at: i64) -> String {
    glib::DateTime::from_unix_local(at)
        .ok()
        .and_then(|then| then.format("%R").ok())
        .map(String::from)
        .unwrap_or_default()
}

/// A day's heading: "Today", "Yesterday", the day this year, the date before that — in the
/// user's locale.
fn day_title(at: i64) -> String {
    let (Ok(then), Ok(now)) = (glib::DateTime::from_unix_local(at), glib::DateTime::now_local())
    else {
        return String::new();
    };
    let same_day = |a: &glib::DateTime, b: &glib::DateTime| {
        a.year() == b.year() && a.day_of_year() == b.day_of_year()
    };
    let format = if same_day(&then, &now) {
        return tr!("Today");
    } else if now.add_days(-1).is_ok_and(|yesterday| same_day(&then, &yesterday)) {
        return tr!("Yesterday");
    } else if then.year() == now.year() {
        "%-d %B"
    } else {
        "%-d %B %Y"
    };
    then.format(format).map(String::from).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Item;

    fn op(kind: Kind, items: Vec<Item>, asked: usize, outcome: Outcome) -> Operation {
        let mut op = Operation::new(kind, 0, items, asked, outcome);
        op.at = 100;
        op
    }

    fn item(from: Option<&str>, to: Option<&str>) -> Item {
        Item::new(from.map(Path::new), to.map(Path::new), false)
    }

    #[test]
    fn visits_and_operations_make_one_timeline_the_latest_first() {
        let mut places = Places::default();
        places.visit("/a", "/a", 50);
        places.visit("/a", "/a", 150);
        let moved = op(Kind::Move, vec![item(Some("/a/x"), Some("/b/x"))], 1, Outcome::Completed);
        let events = timeline(&places, [&moved].into_iter());
        let times: Vec<i64> = events.iter().map(Event::at).collect();
        assert_eq!(times, [150, 100, 50]);
        assert!(matches!(events[1], Event::Operation(_)));
    }

    #[test]
    fn each_day_has_its_heading_above_its_first_row() {
        let day = 24 * 60 * 60;
        // Noon, so that no time zone moves these across midnight.
        let noon = glib::DateTime::from_local(2026, 10, 21, 12, 0, 0.0).unwrap().to_unix();
        let mut places = Places::default();
        places.visit("/a", "/a", noon);
        places.visit("/b", "/b", noon - 3600);
        places.visit("/c", "/c", noon - day);
        let rows = with_days(timeline(&places, std::iter::empty()), &[]);
        let kinds: Vec<&str> = rows
            .iter()
            .map(|row| match row {
                Event::Day(_) => "day",
                _ => "visit",
            })
            .collect();
        assert_eq!(kinds, ["day", "visit", "visit", "day", "visit"]);

        // A day with nothing found has no heading either.
        let found = with_days(timeline(&places, std::iter::empty()), &["/c".to_owned()]);
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn an_operation_is_one_sentence_and_where() {
        let one = op(
            Kind::Move,
            vec![item(Some("/home/u/a.txt"), Some("/tmp/a.txt"))],
            1,
            Outcome::Completed,
        );
        assert_eq!(describe(&one), ("Moved \"a.txt\"".to_owned(), "/home/u → /tmp".to_owned()));

        let two = op(
            Kind::Trash,
            vec![item(Some("/home/u/a"), None), item(Some("/home/u/b"), None)],
            2,
            Outcome::Completed,
        );
        assert_eq!(describe(&two).0, "2 items moved to the wastebasket");
        assert_eq!(describe(&two).1, "/home/u");

        let renamed =
            op(Kind::Rename, vec![item(Some("/x/old"), Some("/x/new"))], 1, Outcome::Completed);
        assert_eq!(describe(&renamed).0, "\"old\" renamed to \"new\"");

        let created = op(Kind::CreateFolder, vec![item(None, Some("/top"))], 1, Outcome::Completed);
        assert_eq!(describe(&created), ("Folder \"top\" created".to_owned(), "/".to_owned()));

        let linked = op(
            Kind::Symlink,
            vec![item(Some("/home/u/a.txt"), Some("/tmp/a.txt"))],
            1,
            Outcome::Completed,
        );
        assert_eq!(
            describe(&linked),
            ("Symbolic link to \"a.txt\" made".to_owned(), "/home/u → /tmp".to_owned())
        );
        let hard = op(
            Kind::HardLink,
            vec![item(Some("/home/u/a"), Some("/tmp/a")), item(Some("/home/u/b"), Some("/tmp/b"))],
            2,
            Outcome::Completed,
        );
        assert_eq!(describe(&hard).0, "2 hard links made");
    }

    /// A link is shown where it was made, and once undone what it led to.
    #[test]
    fn a_link_is_shown_where_it_was_made() {
        let mut linked = op(
            Kind::HardLink,
            vec![item(Some("/home/u/a"), Some("/tmp/a"))],
            1,
            Outcome::Completed,
        );
        assert_eq!(shown_at(&linked), Some(PathBuf::from("/tmp/a")));
        linked.undone = Some(1);
        assert_eq!(shown_at(&linked), Some(PathBuf::from("/home/u/a")));
    }

    #[test]
    fn how_it_ended_is_said_when_it_was_not_simply_done() {
        let done = op(Kind::Copy, vec![item(Some("/a"), Some("/b/a"))], 1, Outcome::Completed);
        assert_eq!(status(&done), None);

        let part =
            op(Kind::Move, vec![item(Some("/a"), Some("/b/a"))], 3, Outcome::Failed("x".into()));
        assert_eq!(status(&part).as_deref(), Some("Done in part: 1 of 3"));

        let failed = op(Kind::Copy, vec![], 2, Outcome::Failed("x".into()));
        assert_eq!(status(&failed).as_deref(), Some("Failed"));

        let mut undone = done.clone();
        undone.undone = Some(200);
        assert_eq!(status(&undone).as_deref(), Some("Undone"));
    }

    #[test]
    fn an_operation_is_shown_where_it_left_things() {
        let mut moved =
            op(Kind::Move, vec![item(Some("/a/x"), Some("/b/x"))], 1, Outcome::Completed);
        assert_eq!(shown_at(&moved), Some(PathBuf::from("/b/x")));
        moved.undone = Some(1);
        assert_eq!(shown_at(&moved), Some(PathBuf::from("/a/x")));

        let trashed = op(Kind::Trash, vec![item(Some("/a/x"), None)], 1, Outcome::Completed);
        assert_eq!(shown_at(&trashed), Some(PathBuf::from("/a/x")));
        assert_eq!(shown_at(&op(Kind::Copy, vec![], 1, Outcome::Cancelled)), None);
    }
}
