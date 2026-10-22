// SPDX-License-Identifier: GPL-3.0-or-later

//! Dragging files out of the list and dropping them onto it: the panel's half.
//!
//! What goes out is a `GdkFileList` of the rows' files, as GIO knows them — a file on a
//! server is its `sftp://` file, as Nautilus hands it over — and GTK offers that as
//! `text/uri-list` and through the document portal, so the receiver reads the files itself.
//! Nothing here has to know where the drop landed: every row is a file that exists, an
//! archive's included (its FUSE path). That is the half of drag and drop Wayland has no
//! protocol for, and the reason File Roller dropped it: a file that does not exist yet has
//! to be made where the drop lands, and only X11's XDS ever said where that was.
//!
//! What comes in is a `GdkFileList` too, from this application or another. Where it goes is
//! decided here — a folder's row, ".." for the parent, anywhere else the panel's folder — and
//! what is done with it is the window's, through a callback: it owns copying and moving, as
//! it does for F5 and F6.
//!
//! Which action a drop takes is the source's and the compositor's to narrow down: Ctrl
//! leaves only copying, Shift only moving — GTK does that on X11, Mutter on Wayland. When
//! both remain, the setting decides ([`drop_action`]).

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::RefCell;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::utils;

use super::context_menu::Spot;
use super::FilePanel;

/// What a drop does with no key held: `copy` or `by-location`.
pub const DROP_ACTION_KEY: &str = "drop-action";
/// Whether a drop that copies opens the copy dialog first.
pub const DROP_ASKS_KEY: &str = "drop-asks";

/// The `drop-action` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropMode {
    /// Always copy, as Total Commander does.
    Copy,
    /// Move within one disk, copy onto another, as Nautilus does.
    ByLocation,
}

impl DropMode {
    /// In the order the preferences offer them.
    pub const ALL: [DropMode; 2] = [DropMode::Copy, DropMode::ByLocation];

    pub fn from_setting(value: &str) -> Self {
        match value {
            "by-location" => DropMode::ByLocation,
            _ => DropMode::Copy,
        }
    }

    pub fn setting(self) -> &'static str {
        match self {
            DropMode::Copy => "copy",
            DropMode::ByLocation => "by-location",
        }
    }
}

/// The class of a folder's row a drop would go into.
const DROP_INTO: &str = "drop-into";
/// The class of the list while a drop would go into the panel's folder.
const DROP_HERE: &str = "drop-here";

/// What a drop does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropAction {
    Copy,
    Move,
}

impl DropAction {
    fn as_gdk(self) -> gdk::DragAction {
        match self {
            DropAction::Copy => gdk::DragAction::COPY,
            DropAction::Move => gdk::DragAction::MOVE,
        }
    }
}

/// Reports a drop: the files, their names as rows show them, the folder they go to, and
/// what to do.
pub(super) type DropCallback = Box<dyn Fn(Vec<PathBuf>, Vec<String>, PathBuf, DropAction)>;

thread_local! {
    /// The rows a drag of ours carries, `(path, name)`, from its start to its end: a drop
    /// onto the other panel names them as the rows did — a title on Google Drive, where
    /// the path ends in an id.
    static DRAGGED: RefCell<Vec<(PathBuf, String)>> = const { RefCell::new(Vec::new()) };
}

/// The action a drop takes. `offered` is what is left after the source and the keys had
/// their say: one action is the one, both leave it to `mode`.
pub(super) fn drop_action(
    offered: gdk::DragAction,
    mode: DropMode,
    same_place: bool,
) -> Option<DropAction> {
    let copy = offered.contains(gdk::DragAction::COPY);
    let r#move = offered.contains(gdk::DragAction::MOVE);
    match (copy, r#move) {
        (true, false) => Some(DropAction::Copy),
        (false, true) => Some(DropAction::Move),
        (false, false) => None,
        (true, true) => Some(match mode {
            DropMode::ByLocation if same_place => DropAction::Move,
            _ => DropAction::Copy,
        }),
    }
}

/// Where a path lives, for telling whether a move stays on one disk: a gvfs mount by its
/// directory — every gvfs mount shares one `st_dev`, so the number says nothing there —
/// and anything else by the device, which needs a `stat`.
#[derive(Debug, PartialEq, Eq)]
enum Place<'a> {
    Mount(&'a std::ffi::OsStr),
    Local,
}

fn place_of<'a>(path: &'a Path, gvfs_root: Option<&Path>) -> Place<'a> {
    gvfs_root
        .and_then(|root| path.strip_prefix(root).ok())
        .and_then(|rest| rest.iter().next())
        .map_or(Place::Local, Place::Mount)
}

/// Whether `from` and `to` are on one disk, as far as a move goes. Asks no server: a
/// mount is told by its directory, and a local path by `lstat`, which is quick.
fn same_place(from: &Path, to: &Path) -> bool {
    let root = crate::remote::gvfs_root();
    match (
        place_of(from, root.as_deref()),
        place_of(to, root.as_deref()),
    ) {
        (Place::Mount(a), Place::Mount(b)) => a == b,
        (Place::Local, Place::Local) => {
            let device = |path: &Path| std::fs::symlink_metadata(path).map(|meta| meta.dev());
            matches!((device(from), device(to)), (Ok(a), Ok(b)) if a == b)
        }
        _ => false,
    }
}

/// The paths of the files a drop carries. A file with no path — `https://…` from a
/// browser — has nowhere to be copied from here, so it is left out.
fn paths_of(value: &glib::Value) -> Vec<PathBuf> {
    value
        .get::<gdk::FileList>()
        .map(|list| list.files().iter().filter_map(|file| file.path()).collect())
        .unwrap_or_default()
}

impl FilePanel {
    /// The list as a source of drags and a place for drops.
    pub(super) fn connect_dnd(&self) {
        let imp = self.imp();
        install_drop_css();

        let source = gtk::DragSource::new();
        source.set_actions(gdk::DragAction::COPY | gdk::DragAction::MOVE);
        source.connect_prepare(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            None,
            move |source, x, y| panel.drag_prepare(source, x, y)
        ));
        source.connect_drag_begin(|_, drag| drag_icon(drag));
        source.connect_drag_end(|_, _, _| DRAGGED.with_borrow_mut(Vec::clear));
        imp.column_view.add_controller(source);

        let target = gtk::DropTarget::new(
            gdk::FileList::static_type(),
            gdk::DragAction::COPY | gdk::DragAction::MOVE,
        );
        // Read as soon as the drag comes over the list, so that a place it may not go is
        // refused while it hovers, not after it was let go.
        target.set_preload(true);
        target.connect_motion(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |target, x, y| panel.drop_motion(target, x, y)
        ));
        target.connect_leave(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_| panel.mark_drop_place(None, false)
        ));
        target.connect_drop(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[upgrade_or]
            false,
            move |target, value, x, y| panel.drop_files(target, value, x, y)
        ));
        imp.column_view.add_controller(target);
    }

    /// Who carries a drop out: the window, which owns copying and moving.
    pub fn set_on_drop_callback<F>(&self, callback: F)
    where
        F: Fn(Vec<PathBuf>, Vec<String>, PathBuf, DropAction) + 'static,
    {
        *self.imp().on_drop_callback.borrow_mut() = Some(Box::new(callback));
    }

    /// A drag starting at `(x, y)`: the selection, if the row is in it, or else the row
    /// alone, selected — as a click would have — as in Nautilus and Total Commander. ".."
    /// and empty space start nothing.
    fn drag_prepare(
        &self,
        source: &gtk::DragSource,
        x: f64,
        y: f64,
    ) -> Option<gdk::ContentProvider> {
        let imp = self.imp();
        let Spot::Row(position) = self.spot_at(x, y) else {
            return None;
        };
        if self.is_parent_row(position) {
            return None;
        }
        if !imp.selection_model().is_selected(position) {
            imp.column_view.scroll_to(
                position,
                None,
                gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                None,
            );
        }
        let entries = self.get_selected_entries();
        if entries.is_empty() {
            return None;
        }
        // Nothing leaves an archive but as a copy: it is read-only.
        let actions = if entries
            .iter()
            .any(|entry| crate::archive::is_inside(&entry.path()))
        {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::COPY | gdk::DragAction::MOVE
        };
        source.set_actions(actions);

        let files: Vec<gio::File> = entries
            .iter()
            .map(|entry| gio::File::for_path(entry.path()))
            .collect();
        DRAGGED.with_borrow_mut(|dragged| {
            *dragged = entries
                .iter()
                .map(|entry| (entry.path(), entry.name()))
                .collect();
        });
        Some(gdk::ContentProvider::for_value(
            &gdk::FileList::from_array(&files).to_value(),
        ))
    }

    /// Where a drop at `(x, y)` puts the files, and the row to mark for it: a folder's row
    /// is that folder, ".." the parent, anything else the panel's own folder (no row).
    fn drop_place(&self, x: f64, y: f64) -> (PathBuf, Option<gtk::Widget>) {
        let into_row = match self.spot_at(x, y) {
            Spot::Row(position) => self
                .imp()
                .selection_model()
                .item(position)
                .and_downcast::<crate::file_entry::FileEntry>()
                .filter(|entry| entry.is_dir())
                .map(|entry| entry.path()),
            Spot::Empty | Spot::Elsewhere => None,
        };
        match into_row {
            Some(folder) => (folder, self.row_widget_at(x, y)),
            None => (self.current_path(), None),
        }
    }

    /// The action a drop of `sources` at `place` takes, or none where it may not go: into
    /// itself, where the files already are, into an archive.
    fn drop_decision(
        &self,
        target: &gtk::DropTarget,
        sources: &[PathBuf],
        place: &Path,
    ) -> Option<DropAction> {
        let offered = target.current_drop()?.actions();
        let mode = self
            .imp()
            .settings
            .get()
            .map_or(DropMode::Copy, |settings| {
                DropMode::from_setting(&settings.string(DROP_ACTION_KEY))
            });
        let same = sources
            .first()
            .is_some_and(|first| same_place(first, place));
        let action = drop_action(offered, mode, same)?;
        let blocked = utils::transfer_block_reason(sources, place).is_some()
            || crate::archive::transfer_block_reason(sources, place, action == DropAction::Move)
                .is_some();
        (!blocked).then_some(action)
    }

    fn drop_motion(&self, target: &gtk::DropTarget, x: f64, y: f64) -> gdk::DragAction {
        let (place, row) = self.drop_place(x, y);
        // Still being read: a copy, for now, until it is known what comes.
        let Some(value) = target.value() else {
            self.mark_drop_place(row.as_ref(), true);
            return gdk::DragAction::COPY;
        };
        let action = self.drop_decision(target, &paths_of(&value), &place);
        self.mark_drop_place(row.as_ref(), action.is_some());
        action.map_or(gdk::DragAction::empty(), DropAction::as_gdk)
    }

    fn drop_files(&self, target: &gtk::DropTarget, value: &glib::Value, x: f64, y: f64) -> bool {
        self.mark_drop_place(None, false);
        let sources = paths_of(value);
        if sources.is_empty() {
            return false;
        }
        let (place, _) = self.drop_place(x, y);
        let Some(action) = self.drop_decision(target, &sources, &place) else {
            return false;
        };
        let names = DRAGGED.with_borrow(|dragged| {
            sources
                .iter()
                .map(|path| {
                    dragged
                        .iter()
                        .find(|(dragged, _)| dragged == path)
                        .map(|(_, name)| name.clone())
                        .unwrap_or_else(|| {
                            path.file_name().map_or_else(String::new, |name| {
                                name.to_string_lossy().into_owned()
                            })
                        })
                })
                .collect()
        });
        if let Some(callback) = self.imp().on_drop_callback.borrow().as_ref() {
            callback(sources, names, place, action);
        }
        true
    }

    /// Marks where a drop would go: a folder's row, or — `row` being none — the list
    /// itself, whose folder it is. Nothing where it may not go (`accepted` false).
    ///
    /// Classes of our own rather than GTK's `:drop(active)`, which libadwaita draws nothing
    /// for on a list or a row, and which GTK sets and clears on the column view itself.
    fn mark_drop_place(&self, row: Option<&gtk::Widget>, accepted: bool) {
        let imp = self.imp();
        if let Some(previous) = imp.drop_row.take().and_then(|weak| weak.upgrade()) {
            previous.remove_css_class(DROP_INTO);
        }
        match row.filter(|_| accepted) {
            Some(row) => {
                row.add_css_class(DROP_INTO);
                imp.drop_row.replace(Some(row.downgrade()));
                imp.list_scroller.remove_css_class(DROP_HERE);
            }
            None if accepted => imp.list_scroller.add_css_class(DROP_HERE),
            None => imp.list_scroller.remove_css_class(DROP_HERE),
        }
    }
}

/// The picture under the pointer: the first row's icon and name, or how many there are.
fn drag_icon(drag: &gdk::Drag) {
    let (count, first) = DRAGGED.with_borrow(|dragged| (dragged.len(), dragged.first().cloned()));
    let Some((path, name)) = first else { return };
    let icon_name = utils::get_file_icon(Path::new(&name), path.is_dir(), false);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    // Dark and rounded whatever it passes over: a bare label is lost on a list of names.
    content.add_css_class("osd");
    content.add_css_class("drag-label");
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(32);
    content.append(&icon);
    let text = if count == 1 {
        name
    } else {
        tr!("{n} item" | "{n} items" % count)
    };
    content.append(&gtk::Label::new(Some(&text)));
    if let Ok(drag_icon) = gtk::DragIcon::for_drag(drag).downcast::<gtk::DragIcon>() {
        drag_icon.set_child(Some(&content));
    }
}

/// The marks of where a drop goes, and the picture that is dragged.
///
/// An outline, as a focus ring is drawn: over the contents rather than under them, where a
/// list's own background would hide it. The list is outlined in its scrolled window, so the
/// mark stays on screen whatever is scrolled.
fn install_drop_css() {
    static ONCE: std::sync::Once = std::sync::Once::new();

    ONCE.call_once(|| {
        let Some(display) = gdk::Display::default() else {
            return;
        };
        let provider = gtk::CssProvider::new();
        provider.load_from_string(
            "scrolledwindow.drop-here { outline: 2px solid @accent_bg_color; outline-offset: -2px; }
             columnview row.drop-into { background-color: alpha(@accent_bg_color, .25);
                                        outline: 2px solid @accent_bg_color; outline-offset: -2px; }
             .drag-label { padding: 6px 10px; border-radius: 8px; }",
        );
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: gdk::DragAction = gdk::DragAction::COPY.union(gdk::DragAction::MOVE);

    #[test]
    fn a_key_held_decides() {
        for mode in DropMode::ALL {
            for same in [true, false] {
                assert_eq!(
                    drop_action(gdk::DragAction::COPY, mode, same),
                    Some(DropAction::Copy)
                );
                assert_eq!(
                    drop_action(gdk::DragAction::MOVE, mode, same),
                    Some(DropAction::Move)
                );
            }
        }
    }

    #[test]
    fn with_no_key_the_setting_decides() {
        assert_eq!(
            drop_action(BOTH, DropMode::Copy, true),
            Some(DropAction::Copy)
        );
        assert_eq!(
            drop_action(BOTH, DropMode::Copy, false),
            Some(DropAction::Copy)
        );
        assert_eq!(
            drop_action(BOTH, DropMode::ByLocation, true),
            Some(DropAction::Move)
        );
        assert_eq!(
            drop_action(BOTH, DropMode::ByLocation, false),
            Some(DropAction::Copy)
        );
    }

    #[test]
    fn nothing_offered_is_no_drop() {
        assert_eq!(
            drop_action(gdk::DragAction::LINK, DropMode::Copy, true),
            None
        );
        assert_eq!(
            drop_action(gdk::DragAction::empty(), DropMode::ByLocation, true),
            None
        );
    }

    #[test]
    fn the_setting_reads_back_what_it_wrote() {
        for mode in DropMode::ALL {
            assert_eq!(DropMode::from_setting(mode.setting()), mode);
        }
        assert_eq!(DropMode::from_setting("nonsense"), DropMode::Copy);
    }

    #[test]
    fn a_gvfs_mount_is_told_by_its_directory() {
        let root = Path::new("/run/user/1000/gvfs");
        let sftp = Path::new("/run/user/1000/gvfs/sftp:host=a/home/u/f");
        let same_host = Path::new("/run/user/1000/gvfs/sftp:host=a/tmp");
        let other = Path::new("/run/user/1000/gvfs/sftp:host=b/tmp");
        assert_eq!(place_of(sftp, Some(root)), place_of(same_host, Some(root)));
        assert_ne!(place_of(sftp, Some(root)), place_of(other, Some(root)));
        assert_eq!(place_of(Path::new("/home/u"), Some(root)), Place::Local);
        assert_eq!(place_of(sftp, None), Place::Local);
    }

    #[test]
    fn local_paths_compare_by_device() {
        let dir = std::env::temp_dir();
        assert!(same_place(&dir, &dir));
        assert!(!same_place(&dir, Path::new("/no/such/place")));
    }
}
