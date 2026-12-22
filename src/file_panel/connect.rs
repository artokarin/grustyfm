// SPDX-License-Identifier: GPL-3.0-or-later

//! The network menu and the dialog behind its last item.
//!
//! The menu is a `GtkMenuButton` over a **box of flat buttons**, and both halves of that
//! were forced by what can be driven from outside the process. A `GtkPopoverMenu` is the
//! obvious choice and wrong twice over: its items would have to come from a `GMenuModel`,
//! which cannot carry a list that changes as the user goes about, and in GTK 4.14 they
//! have no accessible name at all. A `GtkListBox` — what the bookmarks next to this used —
//! is no better for a different reason, measured here: its rows carry **no accessible
//! action and no coordinates** (extents come back at 0,0, exactly as the volumes dropdown
//! does), so nothing outside the application could ever activate one.
//!
//! A button is a button to everybody, with a name and a `click` action. It also does away
//! with the row-index bookkeeping: each button holds the address it opens.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{Box, Button, Image, Label, Orientation, Separator};
use std::path::Path;
use tr::tr;
use tracing::{debug, warn};

use crate::location::Target;
use crate::remote;

use super::FilePanel;

impl FilePanel {
    /// Fills the network menu in, and keeps it filled in.
    ///
    /// Rebuilt whenever the remembered servers change rather than when the menu opens.
    /// The list is shared — by both panels, and by any other window of the application —
    /// so the setting is the thing to follow; watching the popover would leave the other
    /// panel's menu showing yesterday's list until someone opened it.
    ///
    /// Called from `initialize` rather than from `setup`, because the settings do not
    /// exist yet when the panel is constructed.
    pub(super) fn connect_network_menu(&self) {
        if let Some(settings) = self.imp().settings.get() {
            settings.connect_changed(
                Some(remote::RECENT_KEY),
                glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_, _| panel.rebuild_network_menu()
                ),
            );
        }

        self.rebuild_network_menu();
    }

    /// Builds the menu: the remembered servers, then the way to reach a new one.
    fn rebuild_network_menu(&self) {
        let imp = self.imp();
        let list = &imp.network_list;

        while let Some(child) = list.first_child() {
            list.remove(&child);
        }

        let servers = match imp.settings.get() {
            Some(settings) => remote::recent_servers(settings),
            None => Vec::new(),
        };

        for uri in servers.iter() {
            let label = remote::server_label(uri);

            let open = Self::menu_button("folder-remote-symbolic", &label);
            open.set_hexpand(true);
            open.set_tooltip_text(Some(uri));
            open.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[strong]
                uri,
                move |_| {
                    panel.imp().network_button.popdown();
                    // The menu holds servers, not folders, so this is the same gesture as
                    // picking one in the volumes dropdown — and lands in the same place.
                    panel.open_location(&uri, remote::Landing::WhereTheServerStarts);
                }
            ));

            // The menu stays open: forgetting one address is rarely the only thing the
            // user came to do, and the row vanishing under the pointer is feedback enough.
            let forget = Self::forget_button(&label);
            forget.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[strong]
                uri,
                move |_| {
                    if let Some(settings) = panel.imp().settings.get() {
                        remote::forget_server(settings, &uri);
                    }
                }
            ));

            // A button cannot hold another one, so the row is a box of two.
            let row = Box::new(Orientation::Horizontal, 0);
            row.append(&open);
            row.append(&forget);
            list.append(&row);
        }

        if !servers.is_empty() {
            let separator = Separator::new(Orientation::Horizontal);
            separator.set_margin_top(3);
            separator.set_margin_bottom(3);
            list.append(&separator);
        }

        let connect = Self::menu_button("list-add-symbolic", &tr!("Connect to server…"));
        connect.connect_clicked(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| {
                panel.imp().network_button.popdown();
                panel.show_connect_dialog();
            }
        ));
        list.append(&connect);
    }

    /// One item of the menu — or of the bookmarks' — an icon and a label, in a button that
    /// does not look like one.
    pub(super) fn menu_button(icon_name: &str, text: &str) -> Button {
        let content = Box::new(Orientation::Horizontal, 6);

        let icon = Image::from_icon_name(icon_name);
        icon.set_pixel_size(16);

        let label = Label::new(Some(text));
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);
        // In the text's weight, as a menu's items are: a button's label is bold.
        label.add_css_class("body");

        content.append(&icon);
        content.append(&label);

        let button = Button::new();
        button.set_child(Some(&content));
        button.set_has_frame(false);
        button.add_css_class("flat");
        // The label carries the name a test looks the item up by; without this the
        // button would be named after its whole child tree or not at all.
        button.update_property(&[gtk::accessible::Property::Label(text)]);

        button
    }

    /// Gives an item of [`Self::menu_button`]'s another label, and the name with it.
    pub(super) fn name_menu_button(button: &Button, text: &str) {
        if let Some(label) =
            button.child().and_then(|content| content.last_child()).and_downcast::<Label>()
        {
            label.set_text(text);
        }
        button.update_property(&[gtk::accessible::Property::Label(text)]);
    }

    /// The button that drops a server from the list.
    ///
    /// Named after the server it would forget, and not just "×": there is one of these per
    /// row, and a name that does not say which row it belongs to is no name at all — for a
    /// screen reader or for a test.
    fn forget_button(server: &str) -> Button {
        let name = tr!("Forget the server \"{}\"", server);

        let button = Button::from_icon_name("window-close-symbolic");
        button.set_has_frame(false);
        button.add_css_class("flat");
        button.set_valign(gtk::Align::Center);
        button.set_tooltip_text(Some(&name));
        button.update_property(&[gtk::accessible::Property::Label(&name)]);

        button
    }

    /// Remembers the server a path is on, if it is on one.
    ///
    /// Called from the single funnel every navigation goes through, so the menu fills
    /// itself in whichever way the user got there — this menu, the path entry, or the
    /// volumes dropdown. What is remembered is the share, not the folder inside it: one
    /// entry per server instead of a dozen near-identical addresses.
    pub(super) fn remember_if_remote(&self, path: &Path) {
        let Some(settings) = self.imp().settings.get() else {
            return;
        };
        let Some(server) = remote::server_of(path) else {
            return;
        };

        remote::remember_server(settings, &server);
    }

    /// Mounts a location if it is not mounted yet, and goes there.
    ///
    /// `landing` is what separates the two ways in: an address the user wrote out is
    /// honoured to the letter, while picking a server from the menu means the server, and
    /// the server decides where that starts. See [`remote::Landing`].
    ///
    /// For a server picked from the menu. An address typed into the path entry goes
    /// through `mount_typed` in [`super::address`], because it may name a file and because
    /// a failure there leaves the text in place to be corrected.
    ///
    /// A server that answers once the user has gone elsewhere in the panel stays mounted, and
    /// the panel stays where it is.
    pub(super) fn open_location(&self, uri: &str, landing: remote::Landing) {
        let window = self.root().and_downcast::<gtk::Window>();
        let generation = self.next_address_generation();
        self.wait_for_mount(generation);

        // Straight away, with no delay behind it: reaching a server is the one thing here
        // that is known to take seconds, and until it answers there is nothing at all to
        // look at. The read that follows manages the spinner from then on.
        self.set_loading(true);

        remote::open(
            uri,
            window.as_ref(),
            landing,
            glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |result| {
                    let wanted = panel.mount_answered(generation);
                    match result {
                        Ok(path) if wanted => {
                            panel.navigate_to(&path);
                            // The user asked to be taken somewhere, so put them there: focus
                            // is otherwise left on the menu button they clicked, and the
                            // arrow keys go nowhere until the list is clicked.
                            panel.take_keyboard_if_not_in_the_other_panel();
                        }
                        Ok(_) => debug!("The server is mounted, and the panel has gone elsewhere"),
                        Err(error) => {
                            if let Some(message) = error.message() {
                                panel.report_error(&message);
                            }
                        }
                    }
                }
            ),
        );
    }

    /// Asks for an address and connects to it.
    ///
    /// Nothing here knows about passwords or host keys: `gtk::MountOperation` puts those
    /// questions to the user itself, and gvfsd remembers the answers. All this dialog
    /// collects is where to go.
    pub(super) fn show_connect_dialog(&self) {
        let parent = self.root().and_downcast::<gtk::Window>();

        let dialog = gtk::Window::builder()
            .title(tr!("Connect to a server"))
            .modal(true)
            .default_width(420)
            .resizable(false)
            .build();
        if let Some(parent) = parent.as_ref() {
            dialog.set_transient_for(Some(parent));
        }

        let main_box = crate::ui::content_box();

        let label = Label::new(Some(&tr!("Address of the server:")));
        label.set_halign(gtk::Align::Start);
        main_box.append(&label);

        let entry = gtk::Entry::new();
        entry.set_hexpand(true);
        entry.set_activates_default(true);
        // An example rather than an explanation: the shape of the answer is the whole
        // thing that has to be conveyed, and one line of it says more than a paragraph.
        entry.set_placeholder_text(Some("sftp://server/folder"));
        main_box.append(&entry);

        let error_label = Label::new(None);
        error_label.set_halign(gtk::Align::Start);
        error_label.set_wrap(true);
        error_label.set_visible(false);
        error_label.add_css_class("error");
        main_box.append(&error_label);

        let button_box = crate::ui::button_row();

        let spinner = gtk::Spinner::new();
        spinner.set_visible(false);

        let cancel_button = gtk::Button::with_label(&tr!("Cancel"));
        let connect_button = gtk::Button::with_label(&tr!("Connect"));
        connect_button.add_css_class("suggested-action");

        button_box.append(&spinner);
        button_box.append(&cancel_button);
        button_box.append(&connect_button);
        main_box.append(&button_box);

        dialog.set_child(Some(&main_box));

        cancel_button.connect_clicked(glib::clone!(
            #[weak]
            dialog,
            move |_| dialog.close()
        ));

        let connect = glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            dialog,
            #[weak]
            entry,
            #[weak]
            error_label,
            #[weak]
            spinner,
            #[weak]
            connect_button,
            move || {
                let typed = entry.text().trim().to_string();
                if typed.is_empty() {
                    return;
                }

                let (uri, landing) = match panel.interpret_typed(&typed) {
                    None => return,
                    // An address written out is taken at its word, `sftp://host/`
                    // included; only `host:` alone asks for the server as such.
                    Some(Target::Remote { uri, landing }) => (uri, landing),
                    // A path, not an address. Going there is still the friendliest
                    // reading of what was typed, and it costs nothing.
                    Some(Target::Local(path)) => {
                        panel.navigate_to(&path);
                        dialog.close();
                        return;
                    }
                };

                // Mounting sftp can take seconds, and until it answers there is nothing
                // to see but a window that ignores its own button.
                error_label.set_visible(false);
                connect_button.set_sensitive(false);
                entry.set_sensitive(false);
                spinner.set_visible(true);
                spinner.start();

                // Closed while the server is being reached, the window leaves the panel free
                // to go elsewhere.
                let generation = panel.next_address_generation();
                let dialog_window = dialog.clone().upcast::<gtk::Window>();
                remote::open(
                    &uri,
                    Some(&dialog_window),
                    landing,
                    glib::clone!(
                        // Strong, every one of them, and that is the fix rather than an
                        // oversight. These used to be `#[weak]`: closing the window while
                        // the mount was still running made every upgrade fail, and
                        // `glib::clone!` then skips the body entirely — navigation
                        // included. The share finished mounting in gvfs, the panel never
                        // went there, and nobody was told. Nothing owns this closure but
                        // the one-shot future behind `remote::open`, so a strong capture
                        // closes no cycle; it is dropped the moment the callback returns.
                        #[strong]
                        panel,
                        #[strong]
                        dialog,
                        #[strong]
                        entry,
                        #[strong]
                        error_label,
                        #[strong]
                        spinner,
                        #[strong]
                        connect_button,
                        move |result| {
                            spinner.stop();
                            spinner.set_visible(false);
                            connect_button.set_sensitive(true);
                            entry.set_sensitive(true);

                            match result {
                                Ok(path) => {
                                    if panel.is_current_address(generation) {
                                        panel.navigate_to(&path);
                                    }
                                    dialog.close();
                                }
                                // The window stays open on failure: the address is
                                // usually nearly right, and retyping it from nothing
                                // would be a poor answer to a typo. Once the user has
                                // closed it themselves there is nowhere in it to write,
                                // so the panel says it instead of nobody saying it.
                                Err(error) => match error.message() {
                                    Some(message) if dialog.is_visible() => {
                                        error_label.set_text(&message);
                                        error_label.set_visible(true);
                                    }
                                    Some(message) => panel.report_error(&message),
                                    None => warn!("The user cancelled the connection"),
                                },
                            }
                        }
                    ),
                );
            }
        );

        connect_button.connect_clicked(glib::clone!(
            #[strong]
            connect,
            move |_| connect()
        ));
        entry.connect_activate(move |_| connect());

        dialog.present();
        entry.grab_focus();
    }
}
