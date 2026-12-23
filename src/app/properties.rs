// SPDX-License-Identifier: GPL-3.0-or-later

//! The properties window: what is known about the selected rows, or about the folder the
//! panel stands in, with the size of a folder counted while the window is open.
//!
//! Almost all of it is already in the rows ([`EntryData`]), read with the listing, so the
//! window comes up at once and asks nothing of the disk. Three things are asked for after
//! it is up: where a link points, how much space the disk has left, and how much there is
//! under a folder — the last one walked by [`crate::folder_size`] on a thread of its own
//! and shown growing, and stopped when the window closes. Only the folder the panel stands in
//! has no row, and its entry is read off the main thread before the window opens.
//!
//! Not modal, as in Nautilus: several can be open, and the panels stay usable meanwhile.

use adw::prelude::*;
use gtk::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;
use tr::tr;

use super::AppWindow;
use crate::file_entry::EntryData;
use crate::file_panel::columns;
use crate::folder_size::{self, Tally};
use crate::utils;

/// How often the count is read while a folder is being walked: as the progress window.
const COUNT_REFRESH: Duration = Duration::from_millis(100);

impl AppWindow {
    /// The properties of what the operations would take — the marks, or the row under the
    /// cursor — or of the folder, the cursor being on "..".
    pub(super) fn show_properties(&self) {
        let panel = self.active_panel();
        let entries = panel.targets();
        if !entries.is_empty() {
            let items = entries
                .iter()
                .map(|entry| {
                    // The type learnt from the contents, which the row keeps beside its data.
                    let mut data = entry.data().clone();
                    data.details.content_type = entry.content_type().map(String::from);
                    data
                })
                .collect();
            self.present_properties(items);
            return;
        }

        self.read_properties(vec![panel.current_path()], |error| {
            tr!("Could not read the folder: {}", error)
        });
    }

    /// The properties window for `paths`, which no row stands for: each is read first, off the
    /// main thread. `failed` says why it did not come up.
    pub(super) fn read_properties(
        &self,
        paths: Vec<PathBuf>,
        failed: impl FnOnce(&std::io::Error) -> String + 'static,
    ) {
        let read = move |cancellable: &gio::Cancellable| -> std::io::Result<Vec<EntryData>> {
            paths.iter().map(|path| crate::file_panel::entry_of(path, cancellable)).collect()
        };
        let window = self.clone();
        self.look_aside(tr!("Reading the properties..."), read, move |read| match read {
            Some(Ok(items)) => window.present_properties(items),
            Some(Err(error)) => window.show_toast(&failed(&error)),
            None => {}
        });
    }

    pub(super) fn present_properties(&self, items: Vec<EntryData>) {
        let title = match items.as_slice() {
            [one] => tr!("Properties of \"{}\"", one.name),
            several => tr!("Properties of {n} item" | "Properties of {n} items" % several.len()),
        };
        let window = adw::Window::builder()
            .transient_for(self)
            .title(&title)
            .default_width(460)
            .default_height(640)
            .build();

        let page = adw::PreferencesPage::new();
        page.add(&header(&items));
        let rows = adw::PreferencesGroup::new();
        page.add(&rows);
        let toasts = adw::ToastOverlay::new();
        // Whatever is still being asked for stops when the window goes.
        let cancellable = gio::Cancellable::new();
        window.connect_close_request(glib::clone!(
            #[strong]
            cancellable,
            move |_| {
                cancellable.cancel();
                glib::Propagation::Proceed
            }
        ));

        // Permissions, owner and group, changeable — or, for a link alone, nothing to change.
        let editor = super::permissions::groups(self, &window, &toasts, &items, &cancellable);

        match items.as_slice() {
            [one] => fill_one(&rows, one, &cancellable, editor.is_none()),
            several => fill_several(&rows, several, &cancellable),
        }
        if let Some((ownership, access)) = editor {
            page.add(&ownership);
            page.add(&access);
        }

        toasts.set_child(Some(&page));
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&adw::HeaderBar::new());
        toolbar.set_content(Some(&toasts));
        window.set_content(Some(&toolbar));

        let escape = gtk::ShortcutController::new();
        escape.add_shortcut(gtk::Shortcut::new(
            gtk::ShortcutTrigger::parse_string("Escape"),
            Some(gtk::NamedAction::new("window.close")),
        ));
        window.add_controller(escape);
        window.present();
    }
}

/// The top of the window: an icon, the name, and what kind of thing it is.
fn header(items: &[EntryData]) -> adw::PreferencesGroup {
    let (icon, name, kind) = match items {
        [one] => (icon_of(one), one.name.clone(), describe_kind(one)),
        several => (
            gio::ThemedIcon::new("edit-select-all-symbolic").upcast(),
            tr!("{n} item" | "{n} items" % several.len()),
            String::new(),
        ),
    };

    let image = gtk::Image::from_gicon(&icon);
    image.set_pixel_size(64);
    let title = gtk::Label::builder()
        .label(utils::sanitize_string_for_gtk(&name))
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .justify(gtk::Justification::Center)
        .build();
    title.add_css_class("title-2");
    let subtitle = gtk::Label::new(Some(&kind));
    subtitle.add_css_class("dim-label");
    subtitle.set_visible(!kind.is_empty());

    let column = gtk::Box::new(gtk::Orientation::Vertical, 6);
    column.set_margin_bottom(6);
    column.append(&image);
    column.append(&title);
    column.append(&subtitle);

    let group = adw::PreferencesGroup::new();
    group.add(&column);
    group
}

fn icon_of(item: &EntryData) -> gio::Icon {
    if item.is_dir {
        return gio::ThemedIcon::new("folder").upcast();
    }
    if item.is_broken {
        return gio::ThemedIcon::new("emblem-unreadable").upcast();
    }
    match &item.details.content_type {
        Some(content_type) => gio::content_type_get_icon(content_type),
        None => gio::ThemedIcon::new("text-x-generic").upcast(),
    }
}

/// "Folder", "Plain text document", "Broken link": the type in words.
fn describe_kind(item: &EntryData) -> String {
    if item.is_broken {
        return tr!("Broken link");
    }
    let content_type = content_type_of(item);
    gio::content_type_get_description(&content_type).to_string()
}

fn content_type_of(item: &EntryData) -> String {
    if item.is_dir {
        "inode/directory".to_string()
    } else {
        item.details.content_type.clone().unwrap_or_else(|| "application/octet-stream".to_string())
    }
}

/// A line of the window: what, and its value, which can be selected and copied — and is shown
/// as it is: a row reads its text as markup unless told not to, and the location of a file in
/// `R&D` was empty.
fn property(title: &str, value: &str) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .use_markup(false)
        .title(title)
        .subtitle(utils::sanitize_string_for_gtk(value))
        .subtitle_selectable(true)
        .build();
    // libadwaita's style for exactly this: the value in front, its name small above it.
    row.add_css_class("property");
    row
}

/// The rows about one item. `access` asks for its owner, group and permissions too, where
/// the editor will not show them.
fn fill_one(
    rows: &adw::PreferencesGroup,
    item: &EntryData,
    cancellable: &gio::Cancellable,
    access: bool,
) {
    let details = &item.details;

    if !item.is_broken {
        rows.add(&property(
            &tr!("Type"),
            &format!("{} ({})", describe_kind(item), content_type_of(item)),
        ));
    }
    if item.is_dir {
        rows.add(&counting_row(vec![item.path.clone()], false, cancellable));
    } else if let Some(size) = details.size {
        rows.add(&property(&tr!("Size"), &size_with_bytes(size)));
    }
    if let Some(parent) = item.path.parent() {
        rows.add(&property(&tr!("Location"), &utils::format_path_for_display(parent)));
    }
    if item.is_symlink {
        rows.add(&link_target_row(&item.path, cancellable));
    }

    let now = glib::DateTime::now_local().ok();
    for (title, at) in [
        (tr!("Modified"), details.modified),
        (tr!("Accessed"), details.accessed),
        (tr!("Created"), details.created),
    ] {
        if let (Some(at), Some(now)) = (at, now.as_ref()) {
            rows.add(&property(&title, &columns::format_date(at, now, true)));
        }
    }

    if let Some(owner) = details.owner.as_ref().filter(|_| access) {
        rows.add(&property(&tr!("Owner"), owner));
    }
    if let Some(group) = details.group.as_ref().filter(|_| access) {
        rows.add(&property(&tr!("Group"), group));
    }
    if let Some(mode) = details.mode.filter(|_| access) {
        rows.add(&property(
            &tr!("Permissions"),
            &format!(
                "{} ({})",
                columns::permissions(mode, item.is_dir),
                columns::permission_digits(mode)
            ),
        ));
    }

    if !item.is_dir
        && !item.is_broken
        && let Some(application) = gio::AppInfo::default_for_type(&content_type_of(item), false)
    {
        rows.add(&property(&tr!("Opens with"), &application.name()));
    }
    if item.is_dir {
        rows.add(&free_space_row(&item.path, cancellable));
    }
}

fn fill_several(rows: &adw::PreferencesGroup, items: &[EntryData], cancellable: &gio::Cancellable) {
    let paths: Vec<PathBuf> = items.iter().map(|item| item.path.clone()).collect();
    let location = folder_of_all(&paths).map(utils::format_path_for_display);
    rows.add(&counting_row(paths, true, cancellable));
    if let Some(location) = location {
        rows.add(&property(&tr!("Location"), &location));
    }
}

/// The folder all of `paths` are in, where there is one: the results of a search and the
/// recent files come from many, and the first one's was shown as everyone's.
fn folder_of_all(paths: &[PathBuf]) -> Option<&Path> {
    let folder = paths.first()?.parent()?;
    paths.iter().all(|path| path.parent() == Some(folder)).then_some(folder)
}

/// "5.9 MB (5,871,234 bytes)": the size as the list shows it, and to the byte.
fn size_with_bytes(size: u64) -> String {
    utils::format_file_size_in_full(size)
}

/// What is under `roots`, counted as the window watches. See [`folder_size::count`].
fn counting_row(
    roots: Vec<PathBuf>,
    count_roots: bool,
    cancellable: &gio::Cancellable,
) -> adw::ActionRow {
    let row = property(&tr!("Contents"), &tr!("Counting…"));
    let tally = Arc::new(Tally::default());

    let walker = Arc::clone(&tally);
    let walk_cancellable = cancellable.clone();
    // A thread of its own: a tree on a server takes minutes, and several windows may count
    // at once — on the shared pool they would leave no thread to read a folder with.
    crate::thread_pool::spawn_own("count", move || {
        folder_size::count(&roots, count_roots, &walker, &walk_cancellable);
    });

    glib::timeout_add_local(
        COUNT_REFRESH,
        glib::clone!(
            #[weak]
            row,
            #[upgrade_or]
            glib::ControlFlow::Break,
            move || {
                let done = tally.done.load(Ordering::Acquire);
                row.set_subtitle(&describe_tally(&tally, done));
                if done { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
            }
        ),
    );
    row
}

/// "12 items, 3.4 MB", with an ellipsis while the count goes on, and a word on what could
/// not be read.
fn describe_tally(tally: &Tally, done: bool) -> String {
    let items = tally.items();
    let mut text = format!(
        "{}, {}",
        tr!("{n} item" | "{n} items" % items),
        utils::format_file_size(tally.bytes.load(Ordering::Relaxed))
    );
    if !done {
        text.push('…');
    }
    if tally.unreadable.load(Ordering::Relaxed) > 0 {
        text = tr!("{} — not every folder could be read", text);
    }
    text
}

/// Where a link points, as stored in it — asked after the window is up.
fn link_target_row(path: &Path, cancellable: &gio::Cancellable) -> adw::ActionRow {
    let row = property(&tr!("Link to"), "");
    let file = crate::gfile::file(path);
    let cancellable = cancellable.clone();
    glib::spawn_future_local(glib::clone!(
        #[weak]
        row,
        async move {
            let info = file
                .query_info_future(
                    "standard::symlink-target",
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    glib::Priority::DEFAULT,
                )
                .await;
            if cancellable.is_cancelled() {
                return;
            }
            match info.ok().and_then(|info| info.symlink_target()) {
                Some(target) => {
                    row.set_subtitle(&utils::sanitize_string_for_gtk(&target.to_string_lossy()))
                }
                None => row.set_visible(false),
            }
        }
    ));
    row
}

/// How much the disk the folder is on has left.
fn free_space_row(path: &Path, cancellable: &gio::Cancellable) -> adw::ActionRow {
    let row = property(&tr!("Free space"), "");
    row.set_visible(false);
    let file = crate::gfile::file(path);
    let cancellable = cancellable.clone();
    glib::spawn_future_local(glib::clone!(
        #[weak]
        row,
        async move {
            let info = file
                .query_filesystem_info_future(
                    "filesystem::free,filesystem::size",
                    glib::Priority::DEFAULT,
                )
                .await;
            if cancellable.is_cancelled() {
                return;
            }
            let Ok(info) = info else { return };
            if !info.has_attribute("filesystem::free") || !info.has_attribute("filesystem::size") {
                return;
            }
            row.set_subtitle(&tr!(
                "{} of {}",
                utils::format_file_size(info.attribute_uint64("filesystem::free")),
                utils::format_file_size(info.attribute_uint64("filesystem::size"))
            ));
            row.set_visible(true);
        }
    ));
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_location_is_shared_or_not_shown() {
        let paths = |paths: &[&str]| paths.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(folder_of_all(&paths(&["/a/b/1", "/a/b/2"])), Some(Path::new("/a/b")));
        assert_eq!(folder_of_all(&paths(&["/a/b/1", "/a/c/2"])), None);
        // One inside the other's folder is not beside it.
        assert_eq!(folder_of_all(&paths(&["/a/1", "/a/b/2"])), None);
        assert_eq!(folder_of_all(&[]), None);
    }
}
