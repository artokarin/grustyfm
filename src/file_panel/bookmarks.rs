// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's bookmarks: the standard directories plus the user's own, read from GTK's
//! bookmarks file — the one Nautilus writes — and read again whenever it changes.
//!
//! The menu is a **box of flat buttons**, as the network menu is, and for its reasons (see
//! [`super::connect`]): a `GtkListBoxRow` carries no accessible action and reports no
//! place on the screen, so nothing but a hand could pick one. Each button holds where it
//! leads, which also did away with finding that by the row's index.
//!
//! **A bookmark on a server that is not mounted is shown**, and picking it mounts it, as
//! typing its address would. It used to be left out without a word: its URI has no path
//! until gvfs mounts it, and a bookmark was a path or nothing.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::debug;

use super::FilePanel;
use crate::location::Target;

/// Where a bookmark leads.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Place {
    /// A folder with a path: this machine's, a share that is mounted, an administrator's.
    Path(PathBuf),
    /// An address with no path yet — a share not mounted, which going there mounts.
    Address(String),
}

/// A bookmark as the menu shows it.
struct Entry {
    bookmark: Bookmark,
    icon: &'static str,
    /// Its name is a share's, which may be an id: the title is asked for.
    ask_for_title: bool,
}

/// One bookmark as the menu and the path entry offer it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Bookmark {
    pub name: String,
    pub place: Place,
}

/// The user's bookmarks in GTK's file, `(uri, name)` each in the order written: a line is
/// a URI, a space and the name the user gave it, or the URI alone.
fn read_bookmarks_file(content: &str) -> Vec<(&str, Option<&str>)> {
    content
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.is_empty())
        .map(|line| match line.split_once(' ') {
            Some((uri, name)) if !name.trim().is_empty() => (uri, Some(name)),
            Some((uri, _)) => (uri, None),
            None => (line, None),
        })
        .collect()
}

/// What a bookmark with no name of its own is called: the last folder of its address, or
/// for a server's top the server as the network menu names it.
fn address_name(uri: &str) -> String {
    let path = glib::Uri::parse(uri, glib::UriFlags::NONE)
        .map(|parsed| parsed.path().to_string())
        .unwrap_or_default();
    match path.trim_end_matches('/').rsplit('/').next() {
        Some(last) if !last.is_empty() => glib::Uri::unescape_string(last, None::<&str>)
            .map_or_else(|| last.to_owned(), |name| name.to_string()),
        _ => crate::remote::server_label(uri),
    }
}

/// Where GTK keeps its bookmarks.
fn bookmarks_file() -> PathBuf {
    glib::user_config_dir().join("gtk-3.0/bookmarks")
}

impl FilePanel {
    /// Fills the bookmarks menu in, and keeps it filled in: the file is watched, so that a
    /// bookmark Nautilus adds shows here without a restart — it used to be read once.
    pub(super) fn connect_bookmarks_menu(&self) {
        let file = gio::File::for_path(bookmarks_file());
        match file.monitor_file(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
            Ok(monitor) => {
                monitor.connect_changed(glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |_, _, _, event| {
                        if !matches!(
                            event,
                            gio::FileMonitorEvent::AttributeChanged
                                | gio::FileMonitorEvent::PreUnmount
                        ) {
                            panel.rebuild_bookmarks_menu();
                        }
                    }
                ));
                self.imp().bookmarks_monitor.replace(Some(monitor));
            }
            Err(error) => debug!(error = %error, "The bookmarks file is not watched"),
        }
        self.rebuild_bookmarks_menu();
    }

    /// Builds the menu afresh from the standard places and the bookmarks file, and hands
    /// the path entry what it now holds.
    fn rebuild_bookmarks_menu(&self) {
        let list = &self.imp().bookmarks_list;
        while let Some(child) = list.first_child() {
            list.remove(&child);
        }

        let standard = Self::standard_bookmarks();
        let user = Self::user_bookmarks(&standard);
        let mut bookmarks = Vec::new();
        for Entry { bookmark, icon, ask_for_title } in standard.into_iter().chain(user) {
            let button = Self::menu_button(icon, &bookmark.name);
            button.set_tooltip_text(Some(&match &bookmark.place {
                Place::Path(path) => crate::utils::format_path_for_display(path),
                Place::Address(uri) => uri.clone(),
            }));
            if let (true, Place::Path(path)) = (ask_for_title, &bookmark.place) {
                Self::ask_for_title(&button, path);
            }
            button.connect_clicked(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[strong]
                bookmark,
                move |_| {
                    panel.imp().bookmarks_button.popdown();
                    panel.open_bookmark(&bookmark.place);
                }
            ));
            list.append(&button);
            bookmarks.push(bookmark);
        }
        self.imp().bookmarks.replace(bookmarks);
    }

    /// Goes where a bookmark leads — as typing it into the path entry goes, so the answer
    /// is asked off the main thread and one that leads nowhere is said: a bookmark on a
    /// folder since gone used to do nothing at all when picked.
    fn open_bookmark(&self, place: &Place) {
        match place {
            // As its address, which mounts `admin:///` first if nothing has yet.
            Place::Path(path) => match crate::admin::uri_of(path) {
                Some(address) => self.open_location(&address, crate::remote::Landing::Exactly),
                None => {
                    self.set_address_text(&crate::utils::format_path_for_display(path));
                    self.go_to(Target::Local(path.clone()));
                }
            },
            Place::Address(uri) => {
                self.set_address_text(uri);
                self.go_to(Target::Remote {
                    uri: uri.clone(),
                    landing: crate::remote::Landing::Exactly,
                });
            }
        }
    }

    /// The XDG special folders there are, with their icons.
    ///
    /// The names are spelled out rather than taken from the folder, because the path may
    /// well be in English on a system whose interface is not.
    fn standard_bookmarks() -> Vec<Entry> {
        [
            (
                glib::UserDirectory::Documents,
                tr!("user folder" => "Documents"),
                "folder-documents-symbolic",
            ),
            (
                glib::UserDirectory::Downloads,
                tr!("user folder" => "Downloads"),
                "folder-download-symbolic",
            ),
            (glib::UserDirectory::Music, tr!("user folder" => "Music"), "folder-music-symbolic"),
            (
                glib::UserDirectory::Pictures,
                tr!("user folder" => "Pictures"),
                "folder-pictures-symbolic",
            ),
            (glib::UserDirectory::Videos, tr!("user folder" => "Videos"), "folder-videos-symbolic"),
        ]
        .into_iter()
        .filter_map(|(kind, name, icon)| {
            let dir = glib::user_special_dir(kind).filter(|dir| crate::gfile::may_be_dir(dir))?;
            let bookmark = Bookmark { name, place: Place::Path(dir) };
            Some(Entry { bookmark, icon, ask_for_title: false })
        })
        .collect()
    }

    /// The bookmarks in GTK's file, in its order, a place already among `standard` or
    /// listed before left out.
    fn user_bookmarks(standard: &[Entry]) -> Vec<Entry> {
        let file = bookmarks_file();
        let content = match std::fs::read_to_string(&file) {
            Ok(content) => content,
            Err(error) => {
                debug!(path = %file.display(), error = %error, "No bookmarks file read");
                return Vec::new();
            }
        };

        let mut seen: Vec<Place> =
            standard.iter().map(|entry| entry.bookmark.place.clone()).collect();
        let mut bookmarks = Vec::new();
        for (uri, own_name) in read_bookmarks_file(&content) {
            // A path where there is one: `admin:///` has none (see `crate::admin`) and
            // stands in with one of ours; a share not mounted has none yet.
            let path = gio::File::for_uri(uri).path().or_else(|| {
                crate::admin::local_from_uri(uri).and_then(|local| crate::admin::path_of(&local))
            });
            let place = match path {
                Some(path) => Place::Path(path),
                None if uri.contains("://") => Place::Address(uri.to_owned()),
                // Not a URI at all: nothing leads anywhere from it.
                None => continue,
            };
            if seen.contains(&place) {
                continue;
            }
            seen.push(place.clone());

            let remote = match &place {
                Place::Path(path) => crate::remote::is_remote(path),
                Place::Address(_) => true,
            };
            let icon = if remote { "folder-remote-symbolic" } else { "folder-symbolic" };
            let (name, ask_for_title) = match (own_name, &place) {
                (Some(name), _) => (name.to_owned(), false),
                (None, Place::Address(uri)) => (address_name(uri), false),
                // On Google Drive the last component is an id, and the bookmarks file holds
                // no name unless the user gave one: the title is asked for once the button
                // is up. Not in an administrator's place, where the name is the title.
                (None, Place::Path(path)) => (
                    path.file_name()
                        .and_then(|name| name.to_str())
                        .map_or_else(|| tr!("Unknown folder"), str::to_owned),
                    remote && !crate::admin::is_admin(path),
                ),
            };
            bookmarks.push(Entry { bookmark: Bookmark { name, place }, icon, ask_for_title });
        }
        bookmarks
    }

    /// Names the button by the folder's title, asked without waiting: the menu is built on
    /// the main thread, and a share that does not answer must not hold it up. Until it
    /// answers, and if it never does, the button bears the folder's name.
    fn ask_for_title(button: &gtk::Button, path: &Path) {
        let button = button.downgrade();
        let file = crate::gfile::file(path);
        glib::spawn_future_local(async move {
            if let Ok(info) = file
                .query_info_future(
                    "standard::display-name",
                    gio::FileQueryInfoFlags::NONE,
                    glib::Priority::DEFAULT,
                )
                .await
                && let Some(button) = button.upgrade()
            {
                Self::name_menu_button(&button, &info.display_name());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bookmarks_file_is_read_line_by_line_with_or_without_a_name() {
        let content =
            "file:///home/u/Work Work things\nsftp://example-server/srv\n\nfile:///tmp \n";
        assert_eq!(
            read_bookmarks_file(content),
            [
                ("file:///home/u/Work", Some("Work things")),
                ("sftp://example-server/srv", None),
                ("file:///tmp", None),
            ]
        );
    }

    /// A share not mounted has no path to take a name from: the last folder of its
    /// address, unescaped, or the server at its top.
    #[test]
    fn an_address_is_named_by_its_last_folder_or_its_server() {
        assert_eq!(address_name("sftp://example-server/mnt/storage/"), "storage");
        assert_eq!(address_name("smb://nas/My%20Photos"), "My Photos");
        assert_eq!(
            address_name("sftp://example-server/"),
            crate::remote::server_label("sftp://example-server/")
        );
    }
}
