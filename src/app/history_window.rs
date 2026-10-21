//! The history window: every place the panels have been to, the latest first.
//!
//! A `ListView`, not a box of rows: the history holds up to a thousand places, and a
//! `GtkBox` or `GtkListBox` builds a widget per row up front — the lesson of the progress
//! window. The rows are rebuilt from the history whenever the search changes or a place is
//! forgotten, which for a thousand entries is nothing.
//!
//! A row opens its place in the active panel the way typing it into the path entry would —
//! a share is mounted, an archive opened — and the window closes. Each row carries a button
//! that forgets the place, named after it, as the network menu's are.

use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use adw::prelude::*;
use std::path::Path;
use tr::tr;

use crate::places::{self, Place};

use super::AppWindow;

impl AppWindow {
    pub(crate) fn show_history_window(&self) {
        let window = adw::Window::builder()
            .transient_for(self)
            .modal(true)
            .title(tr!("History"))
            .default_width(640)
            .default_height(560)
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
        view.set_factory(Some(&row_factory(refill.clone())));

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
                if let Some(place) = place_at(&rows, 0) {
                    app_window.open_place(&place);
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
                if let Some(place) = place_at(&rows, position) {
                    app_window.open_place(&place);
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

        window.present();
        search.grab_focus();
    }

    /// Goes to a place from the history in the active panel.
    fn open_place(&self, place: &Place) {
        self.active_panel()
            .go_to_location(&place.location, &place.title);
    }
}

/// The place in row `position`.
fn place_at(rows: &gio::ListStore, position: u32) -> Option<Place> {
    rows.item(position)
        .and_downcast::<glib::BoxedAnyObject>()
        .map(|object| object.borrow::<Place>().clone())
}

/// Puts the places the search asks for into the list, the latest visit first, and says so
/// when there are none.
fn fill(
    rows: &gio::ListStore,
    search: &gtk::SearchEntry,
    pages: &gtk::Stack,
    empty: &adw::StatusPage,
    clear: &gtk::Button,
) {
    let words: Vec<String> = search
        .text()
        .split_whitespace()
        .map(str::to_lowercase)
        .collect();
    let (found, total) = places::with(|history, _now| {
        let mut found: Vec<Place> = history
            .iter()
            .filter(|place| {
                let title = place.title.to_lowercase();
                words.iter().all(|word| title.contains(word.as_str()))
            })
            .cloned()
            .collect();
        found.sort_by_key(|place| std::cmp::Reverse(place.last_visit()));
        (found, history.len())
    });

    let objects: Vec<glib::BoxedAnyObject> =
        found.into_iter().map(glib::BoxedAnyObject::new).collect();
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
        empty.set_description(Some(&tr!("The folders you visit will show up here")));
    } else {
        empty.set_icon_name(Some("edit-find-symbolic"));
        empty.set_title(&tr!("Nothing Found"));
        empty.set_description(None);
    }
    pages.set_visible_child_name("empty");
}

/// Asks before forgetting every place, then does.
fn confirm_clearing(window: &adw::Window, refill: impl Fn() + 'static) {
    let count = places::with(|history, _now| history.len());
    let dialog = gtk::AlertDialog::builder()
        .modal(true)
        .message(tr!("Clear the history of visited folders?"))
        .detail(tr!(
            "{n} place will be forgotten." | "All {n} places will be forgotten." % count
        ))
        .buttons(vec![tr!("Cancel"), tr!("Clear")])
        .cancel_button(0)
        .default_button(0)
        .build();
    dialog.choose(Some(window), gio::Cancellable::NONE, move |answer| {
        if answer == Ok(1) {
            places::clear();
            refill();
        }
    });
}

/// The widgets of a row: an icon, the folder's name over its whole path, when it was last
/// visited, and the button that forgets it — after which `refill` brings the window up to
/// date.
fn row_factory(refill: impl Fn() + Clone + 'static) -> gtk::SignalListItemFactory {
    let factory = gtk::SignalListItemFactory::new();

    factory.connect_setup(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };

        let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        row.append(&gtk::Image::new());

        let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        let name = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::End)
            .build();
        let path = gtk::Label::builder()
            .xalign(0.0)
            .ellipsize(gtk::pango::EllipsizeMode::Middle)
            .css_classes(["dim-label", "caption"])
            .build();
        text.append(&name);
        text.append(&path);
        row.append(&text);

        let when = gtk::Label::builder()
            .css_classes(["dim-label", "numeric"])
            .build();
        row.append(&when);

        let forget = gtk::Button::from_icon_name("window-close-symbolic");
        forget.add_css_class("flat");
        forget.set_valign(gtk::Align::Center);
        let refill = refill.clone();
        forget.connect_clicked(glib::clone!(
            #[weak]
            item,
            move |_| {
                let Some(location) = item
                    .item()
                    .and_downcast::<glib::BoxedAnyObject>()
                    .map(|object| object.borrow::<Place>().location.clone())
                else {
                    return;
                };
                places::forget(&location);
                refill();
            }
        ));
        row.append(&forget);

        item.set_child(Some(&row));
    });

    factory.connect_bind(|_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else { return };
        let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let place = object.borrow::<Place>();
        let Some(row) = item.child() else { return };

        let icon = row.first_child().and_downcast::<gtk::Image>();
        let text = icon.as_ref().and_then(|icon| icon.next_sibling());
        let when = text.as_ref().and_then(|text| text.next_sibling());
        let forget = row.last_child().and_downcast::<gtk::Button>();

        let name = place_name(&place.title);
        if let Some(icon) = icon {
            icon.set_icon_name(Some(place_icon(&place.location, &place.title)));
        }
        if let Some(text) = text {
            if let Some(label) = text.first_child().and_downcast::<gtk::Label>() {
                label.set_text(&name);
            }
            if let Some(label) = text.last_child().and_downcast::<gtk::Label>() {
                label.set_text(&place.title);
            }
        }
        if let Some(when) = when.and_downcast::<gtk::Label>() {
            when.set_text(&visit_time(place.last_visit()));
        }
        row.set_tooltip_text(Some(&tr!(
            "Visited {n} time" | "Visited {n} times" % place.visits
        )));
        if let Some(forget) = forget {
            let label = tr!("Remove \"{}\" from the history", name);
            forget.set_tooltip_text(Some(&label));
            forget.update_property(&[gtk::accessible::Property::Label(&label)]);
        }
    });

    factory
}

/// What a place is called on its own: its folder's name, or the server at a share's top.
fn place_name(title: &str) -> String {
    let trimmed = title.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(slash) if slash + 1 < trimmed.len() => trimmed[slash + 1..].to_owned(),
        // "/" over "/" says nothing; the volumes dropdown's name for it does.
        _ if trimmed.is_empty() => tr!("Filesystem root"),
        _ => trimmed.to_owned(),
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
    if inside_archive {
        "package-x-generic-symbolic"
    } else {
        "folder-symbolic"
    }
}

/// When a place was last visited, as briefly as is clear: the time today, "Yesterday", the
/// day this year, the date before that — all in the user's locale.
fn visit_time(at: i64) -> String {
    let (Ok(then), Ok(now)) = (
        glib::DateTime::from_unix_local(at),
        glib::DateTime::now_local(),
    ) else {
        return String::new();
    };
    let same_day = |a: &glib::DateTime, b: &glib::DateTime| {
        a.year() == b.year() && a.day_of_year() == b.day_of_year()
    };
    let format = if same_day(&then, &now) {
        "%R"
    } else if now
        .add_days(-1)
        .is_ok_and(|yesterday| same_day(&then, &yesterday))
    {
        return tr!("Yesterday");
    } else if then.year() == now.year() {
        "%-d %b"
    } else {
        "%x"
    };
    then.format(format).map(String::from).unwrap_or_default()
}
