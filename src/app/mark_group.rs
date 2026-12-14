// SPDX-License-Identifier: GPL-3.0-or-later

//! Marking a group of rows by their names — Total Commander's Num+, Num− and Num*, and
//! Midnight Commander's `+`, `\` and `*`. Num+ and Num− ask for masks or a regular
//! expression in a small dialog that counts the rows it would take as it is typed; Num*
//! turns the marks over at once. The rows are the active panel's; what a pattern means is
//! [`name_pattern`](crate::name_pattern).

use glib::subclass::prelude::*;
use gtk::glib;
use gtk::prelude::*;
use std::rc::Rc;
use tr::tr;

use crate::file_panel::FilePanel;
use crate::name_pattern::Pattern;
use crate::ui;

use super::AppWindow;

/// Whether the field is read as a regular expression rather than as masks.
pub const REGEX_KEY: &str = "mark-pattern-regex";
/// Whether `A` and `a` are told apart.
pub const CASE_SENSITIVE_KEY: &str = "mark-pattern-case-sensitive";
/// Whether a group leaves the folders out — Num* too.
pub const FILES_ONLY_KEY: &str = "mark-pattern-files-only";

struct Dialog {
    window: glib::WeakRef<gtk::Window>,
    /// The panel that was active when the dialog opened: the one it marks in.
    panel: glib::WeakRef<FilePanel>,
    /// Num+ or Num−.
    mark: bool,
    prompt: gtk::Label,
    entry: gtk::Entry,
    verdict: gtk::Label,
    go: gtk::Button,
    regex: gtk::Switch,
    case_sensitive: gtk::Switch,
    files_only: gtk::Switch,
}

impl AppWindow {
    /// Num+ and its menu item.
    pub(super) fn mark_group(&self) {
        self.show_mark_group_dialog(true);
    }

    /// Num− and its menu item.
    pub(super) fn unmark_group(&self) {
        self.show_mark_group_dialog(false);
    }

    /// Num* and its menu item: no dialog, with the folders left alone if the dialog's
    /// switch says so.
    pub(super) fn invert_marks(&self) {
        let files_only =
            self.imp().settings.get().is_some_and(|settings| settings.boolean(FILES_ONLY_KEY));
        self.active_panel().invert_marks(files_only);
    }

    fn show_mark_group_dialog(&self, mark: bool) {
        let Some(settings) = self.imp().settings.get().cloned() else { return };
        let panel = self.active_panel();
        let title = if mark { tr!("Mark by Pattern") } else { tr!("Unmark by Pattern") };
        let window = ui::dialog_window(self, &title, 420, -1);
        let content = ui::content_box();

        let prompt = gtk::Label::new(None);
        prompt.set_halign(gtk::Align::Start);
        content.append(&prompt);

        let entry = gtk::Entry::new();
        entry.set_activates_default(true);
        entry.update_relation(&[gtk::accessible::Relation::LabelledBy(&[prompt.upcast_ref()])]);
        entry.set_text(&self.imp().last_mark_pattern.borrow());
        content.append(&entry);

        let verdict = gtk::Label::new(None);
        verdict.set_halign(gtk::Align::Start);
        verdict.set_xalign(0.0);
        verdict.set_wrap(true);
        verdict.add_css_class("caption");
        content.append(&verdict);

        let switches = gtk::Box::new(gtk::Orientation::Vertical, 8);
        switches.set_margin_top(4);
        let regex = switch_row(&switches, &tr!("Regular expression"));
        let case_sensitive = switch_row(&switches, &tr!("Match case"));
        let files_only = switch_row(&switches, &tr!("Files only"));
        content.append(&switches);
        // Kept for the next time, as soon as they are flipped.
        for (key, switch) in [
            (REGEX_KEY, &regex),
            (CASE_SENSITIVE_KEY, &case_sensitive),
            (FILES_ONLY_KEY, &files_only),
        ] {
            settings.bind(key, switch, "active").build();
        }

        let buttons = ui::button_row();
        let cancel = gtk::Button::with_label(&tr!("Cancel"));
        let go = gtk::Button::with_label(&if mark { tr!("Mark") } else { tr!("Unmark") });
        go.add_css_class("suggested-action");
        buttons.append(&cancel);
        buttons.append(&go);
        content.append(&buttons);

        window.set_child(Some(&content));
        window.set_default_widget(Some(&go));
        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("window.close")),
        ));
        window.add_controller(escape);

        let dialog = Rc::new(Dialog {
            window: window.downgrade(),
            panel: panel.downgrade(),
            mark,
            prompt,
            entry: entry.clone(),
            verdict,
            go: go.clone(),
            regex: regex.clone(),
            case_sensitive: case_sensitive.clone(),
            files_only: files_only.clone(),
        });

        entry.connect_changed(glib::clone!(
            #[strong]
            dialog,
            move |_| dialog.show()
        ));
        for switch in [&regex, &case_sensitive, &files_only] {
            switch.connect_active_notify(glib::clone!(
                #[strong]
                dialog,
                move |_| dialog.show()
            ));
        }
        go.connect_clicked(glib::clone!(
            #[weak(rename_to = app_window)]
            self,
            #[strong]
            dialog,
            move |_| dialog.go(&app_window)
        ));
        cancel.connect_clicked(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));

        dialog.show();
        window.present();
        // The last pattern selected: typing replaces it, Enter takes it again.
        entry.grab_focus();
        entry.select_region(0, -1);
    }
}

/// A label and a switch after it, as the copy dialog lays its options out. The label names
/// the switch for a screen reader; without it a switch is named by its tooltip, and has
/// none here.
fn switch_row(parent: &gtk::Box, title: &str) -> gtk::Switch {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
    let label = gtk::Label::new(Some(title));
    label.set_halign(gtk::Align::Start);
    label.set_hexpand(true);
    let switch = gtk::Switch::new();
    switch.set_valign(gtk::Align::Center);
    switch.update_relation(&[gtk::accessible::Relation::LabelledBy(&[label.upcast_ref()])]);
    row.append(&label);
    row.append(&switch);
    parent.append(&row);
    switch
}

impl Dialog {
    /// The pattern the field and the switches make: `Ok(None)` while the field is blank.
    fn pattern(&self) -> Result<Option<Pattern>, String> {
        Pattern::new(&self.entry.text(), self.regex.is_active(), self.case_sensitive.is_active())
    }

    /// What the field holds, said under it — how many rows it takes, or what is wrong with
    /// it — and the button greyed while it would do nothing.
    fn show(&self) {
        let regex = self.regex.is_active();
        self.prompt.set_text(&if regex {
            tr!("Regular expression, found anywhere in the name:")
        } else {
            tr!("Masks, separated by semicolons:")
        });
        self.entry.set_placeholder_text(Some(if regex {
            r"^IMG_\d+\.jpe?g$"
        } else {
            "*.txt; *.md"
        }));

        let (text, wrong, count) = match self.pattern() {
            Err(wrong) => (tr!("Not a valid regular expression: {}", wrong), true, 0),
            Ok(None) => (String::new(), false, 0),
            Ok(Some(pattern)) => {
                let count = self
                    .panel
                    .upgrade()
                    .map_or(0, |panel| panel.count_group(&pattern, self.files_only.is_active()));
                let text = if count == 0 {
                    tr!("No name fits")
                } else {
                    tr!("{n} name fits" | "{n} names fit" % count)
                };
                (text, false, count)
            }
        };
        self.verdict.set_text(&text);
        self.verdict.set_visible(!text.is_empty());
        if wrong {
            self.verdict.remove_css_class("dim-label");
            self.verdict.add_css_class("error");
        } else {
            self.verdict.remove_css_class("error");
            self.verdict.add_css_class("dim-label");
        }
        self.go.set_sensitive(count > 0);
    }

    /// The button, or Enter: the window closes, and the panel marks the group — the
    /// pattern read again, the rows being what they are now.
    fn go(&self, app_window: &AppWindow) {
        let Ok(Some(pattern)) = self.pattern() else { return };
        *app_window.imp().last_mark_pattern.borrow_mut() = self.entry.text().to_string();
        if let Some(window) = self.window.upgrade() {
            window.close();
        }
        if let Some(panel) = self.panel.upgrade() {
            panel.mark_group(&pattern, self.files_only.is_active(), self.mark);
        }
    }
}
