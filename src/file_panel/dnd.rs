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
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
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
/// Whether a drop that moves opens the move dialog first.
pub const DROP_MOVE_ASKS_KEY: &str = "drop-move-asks";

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

/// A drop waiting for the menu's answer: the files, their names, where they go.
pub(super) type PendingDrop = (Vec<PathBuf>, Vec<String>, PathBuf);

/// What a drop at some place comes to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Decision {
    Act(DropAction),
    /// A menu asks: dragged with the right button. Either may be ruled out there.
    Ask {
        copy: bool,
        r#move: bool,
    },
}

thread_local! {
    /// The rows a drag of ours carries, `(path, name, is a folder)`, from its start to its
    /// end: a drop onto the other panel names them as the rows did — a title on Google
    /// Drive, where the path ends in an id — and the picture under the pointer is drawn
    /// from what the row knew, with no `stat` of a path that may have none.
    static DRAGGED: RefCell<Vec<(PathBuf, String, bool)>> = const { RefCell::new(Vec::new()) };
    /// A drag of ours under way with the right button, which asks: whether it may move.
    static ASKING: Cell<Option<bool>> = const { Cell::new(None) };
    /// What the disk said of the places the drag under way went over.
    static HOVERED: RefCell<Hovered> = RefCell::new(Hovered::default());
}

/// What a place comes to for the files a drag carries, as far as the disk has to be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaceFacts {
    /// Refused whatever the action: where the files already are, or into one of them —
    /// three calls and more a file, each a round trip on a server. A hover asks it off the
    /// main thread, once a place for as long as the drag lasts ([`hover_facts`]); it used to
    /// be asked again at every move of the pointer, and the drag stood still.
    blocked: bool,
    /// On the first file's disk: what `by-location` moves within. Two `lstat`s whatever the
    /// number of files, asked at once, once a place: the action a hover shows is what the
    /// drop takes — on Wayland the compositor settles it while the pointer moves — and a
    /// hover that showed a copy while the disk was asked made a quick drop copy what it
    /// should have moved.
    same: bool,
}

impl PlaceFacts {
    /// Blocking: on a server, a round trip or more a file.
    fn look(sources: &[PathBuf], place: &Path) -> Self {
        PlaceFacts {
            blocked: utils::transfer_block_reason(sources, place).is_some(),
            same: same_as_the_first(sources, place),
        }
    }
}

fn same_as_the_first(sources: &[PathBuf], place: &Path) -> bool {
    sources.first().is_some_and(|first| same_place(first, place))
}

/// What a place a drag has been over came to: `blocked` is `None` while it is looked at.
#[derive(Debug, Clone, Copy)]
struct Seen {
    blocked: Option<bool>,
    same: bool,
}

/// The places a drag has been over, and what each came to.
#[derive(Default)]
struct Hovered {
    /// The drag they are for, by its `gdk::Drop`, held weakly: once it is gone, a new one
    /// at the same address is still another drag.
    drop: glib::WeakRef<gdk::Drop>,
    places: HashMap<PathBuf, Seen>,
}

/// What `place` comes to for `drop`, the drag carrying `sources`. Asked of a place for the
/// first time, `same` is found out at once and `blocked` off the main thread; until that
/// answers, the place is taken for open, as a drag is while what it carries is still being
/// read, and the move of the pointer after the answer shows it.
fn hover_facts(drop: &gdk::Drop, sources: &[PathBuf], place: &Path) -> PlaceFacts {
    let seen = HOVERED.with_borrow_mut(|hovered| {
        if hovered.drop.upgrade().as_ref() != Some(drop) {
            hovered.drop.set(Some(drop));
            hovered.places.clear();
        }
        hovered.places.get(place).copied()
    });
    let seen = seen.unwrap_or_else(|| {
        let seen = Seen { blocked: None, same: same_as_the_first(sources, place) };
        HOVERED.with_borrow_mut(|hovered| hovered.places.insert(place.to_path_buf(), seen));
        let (sources, looked_at) = (sources.to_vec(), place.to_path_buf());
        let place = place.to_path_buf();
        let asked_for = drop.downgrade();
        glib::spawn_future_local(async move {
            let looked =
                gio::spawn_blocking(move || utils::transfer_block_reason(&sources, &looked_at).is_some());
            let Ok(blocked) = looked.await else { return };
            HOVERED.with_borrow_mut(|hovered| {
                // Not if another drag has begun meanwhile.
                if asked_for.upgrade().is_some_and(|drop| hovered.drop.upgrade() == Some(drop)) {
                    if let Some(seen) = hovered.places.get_mut(&place) {
                        seen.blocked = Some(blocked);
                    }
                }
            });
        });
        seen
    });
    PlaceFacts { blocked: seen.blocked.unwrap_or(false), same: seen.same }
}

/// What `place` came to for `drop`, if the disk has answered.
fn known_facts(drop: &gdk::Drop, place: &Path) -> Option<PlaceFacts> {
    HOVERED.with_borrow(|hovered| {
        if hovered.drop.upgrade().as_ref() != Some(drop) {
            return None;
        }
        let seen = hovered.places.get(place)?;
        Some(PlaceFacts { blocked: seen.blocked?, same: seen.same })
    })
}

/// Whether a drop asks what to do, and then whether moving is on offer. A drag of ours with
/// the right button asks — decided by that, not by `offered`: over X11's XDND a source
/// offers one suggested action at a time, a copy unless a key is held, and asking never
/// shows. Another application's drag asks when asking is all it offers.
fn asks(offered: gdk::DragAction, ours: Option<bool>) -> Option<bool> {
    let acts = offered.intersects(gdk::DragAction::COPY | gdk::DragAction::MOVE);
    ours.or_else(|| (offered.contains(gdk::DragAction::ASK) && !acts).then_some(true))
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
/// browser — has nowhere to be copied from here, so it is left out; an `admin://` one
/// has the place that stands in for it.
fn paths_of(value: &glib::Value) -> Vec<PathBuf> {
    value
        .get::<gdk::FileList>()
        .map(|list| list.files().iter().filter_map(crate::gfile::path_of).collect())
        .unwrap_or_default()
}

impl FilePanel {
    /// The list as a source of drags and a place for drops.
    pub(super) fn connect_dnd(&self) {
        let imp = self.imp();
        install_drop_css();

        // The left button drags; the right one too, and asks on the drop what to do.
        for button in [gdk::BUTTON_PRIMARY, gdk::BUTTON_SECONDARY] {
            let asking = button == gdk::BUTTON_SECONDARY;
            let source = gtk::DragSource::new();
            source.set_button(button);
            source.connect_prepare(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                #[upgrade_or]
                None,
                move |source, x, y| panel.drag_prepare(source, x, y, asking)
            ));
            source.connect_drag_begin(|_, drag| drag_icon(drag));
            source.connect_drag_end(|_, _, _| {
                DRAGGED.with_borrow_mut(Vec::clear);
                ASKING.set(None);
            });
            imp.column_view.add_controller(source);
        }
        self.install_drop_menu_actions();

        let target = gtk::DropTarget::new(
            gdk::FileList::static_type(),
            gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::ASK,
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

    /// A drag starting at `(x, y)`: the marks, if the row is marked, or else the row alone,
    /// the marks left as they are — as its menu would be about. The cursor goes to the row,
    /// as a click would have put it. ".." and empty space start nothing. `asking`: the
    /// right button's, whose drop asks.
    fn drag_prepare(
        &self,
        source: &gtk::DragSource,
        x: f64,
        y: f64,
        asking: bool,
    ) -> Option<gdk::ContentProvider> {
        let imp = self.imp();
        let Spot::Row(position) = self.spot_at(x, y) else {
            return None;
        };
        if self.is_parent_row(position) {
            return None;
        }
        // In Nautilus's way: the selection, if the row is in it, or else the row alone,
        // selected.
        let nautilus = self.selection_style() == super::SelectionStyle::Selection;
        if !nautilus || !imp.multi_model().is_selected(position) {
            imp.column_view.scroll_to(
                position,
                None,
                gtk::ListScrollFlags::FOCUS | gtk::ListScrollFlags::SELECT,
                None,
            );
        }
        let entries = match self.row_at(position) {
            _ if nautilus => self.selected_entries(),
            Some(row) if row.marked() => self.marked_entries(),
            row => row.into_iter().collect(),
        };
        if entries.is_empty() {
            return None;
        }
        // Nothing leaves the wastebasket but by being put back.
        if entries.iter().any(|entry| crate::trash::is_inside(&entry.path())) {
            return None;
        }
        // Nothing leaves an archive but as a copy: it is read-only.
        let mut actions = if entries
            .iter()
            .any(|entry| crate::archive::is_inside(&entry.path()))
        {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::COPY | gdk::DragAction::MOVE
        };
        if asking {
            actions |= gdk::DragAction::ASK;
        }
        source.set_actions(actions);
        ASKING.set(asking.then_some(actions.contains(gdk::DragAction::MOVE)));

        let files: Vec<gio::File> = entries
            .iter()
            .map(|entry| crate::gfile::file(&entry.path()))
            .collect();
        DRAGGED.with_borrow_mut(|dragged| {
            *dragged = entries
                .iter()
                .map(|entry| (entry.path(), entry.name(), entry.is_dir()))
                .collect();
        });
        Some(gdk::ContentProvider::for_value(
            &gdk::FileList::from_array(&files).to_value(),
        ))
    }

    /// Where a drop at `(x, y)` puts the files, and the row to mark for it: a folder's row
    /// is that folder, ".." the parent, anything else the panel's own folder (no row) —
    /// unless the list holds the results of a search, which are no folder: nowhere, then.
    fn drop_place(&self, x: f64, y: f64) -> Option<(PathBuf, Option<gtk::Widget>)> {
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
            Some(folder) => Some((folder, self.row_widget_at(x, y))),
            None if self.showing_results() => None,
            None => Some((self.current_path(), None)),
        }
    }

    /// What a drop of `sources` at `place` comes to, or nothing where it may not go: into
    /// itself, where the files already are, into an archive. `facts` is what the disk says
    /// of the place; the rest is told by the paths alone.
    fn drop_decision(
        &self,
        target: &gtk::DropTarget,
        sources: &[PathBuf],
        place: &Path,
        facts: PlaceFacts,
    ) -> Option<Decision> {
        let offered = target.current_drop()?.actions();
        let allowed = |action: DropAction| {
            !facts.blocked
                && crate::trash::transfer_block(sources, place).is_none()
                && crate::archive::transfer_block_reason(sources, place, action == DropAction::Move)
                    .is_none()
        };
        if let Some(may_move) = asks(offered, ASKING.get()) {
            let copy = allowed(DropAction::Copy);
            let r#move = may_move && allowed(DropAction::Move);
            return (copy || r#move).then_some(Decision::Ask { copy, r#move });
        }
        let mode = self
            .imp()
            .settings
            .get()
            .map_or(DropMode::Copy, |settings| {
                DropMode::from_setting(&settings.string(DROP_ACTION_KEY))
            });
        let action = drop_action(offered, mode, facts.same)?;
        allowed(action).then_some(Decision::Act(action))
    }

    fn drop_motion(&self, target: &gtk::DropTarget, x: f64, y: f64) -> gdk::DragAction {
        let Some((place, row)) = self.drop_place(x, y) else {
            self.mark_drop_place(None, false);
            return gdk::DragAction::empty();
        };
        let action = self.hover_action(target, &place);
        self.mark_drop_place(row.as_ref(), !action.is_empty());
        action
    }

    /// The action a drag over `target` would take at `place`, to show while it hovers: a
    /// copy, for now, while what it carries is still being read; none where it may not go.
    /// Nothing here waits on the disk ([`hover_facts`]).
    fn hover_action(&self, target: &gtk::DropTarget, place: &Path) -> gdk::DragAction {
        let Some(value) = target.value() else {
            return gdk::DragAction::COPY;
        };
        let sources = paths_of(&value);
        let facts = match target.current_drop() {
            Some(drop) => hover_facts(&drop, &sources, place),
            None => PlaceFacts { blocked: false, same: same_as_the_first(&sources, place) },
        };
        match self.drop_decision(target, &sources, place, facts) {
            Some(Decision::Act(action)) => action.as_gdk(),
            Some(Decision::Ask { .. }) => gdk::DragAction::ASK,
            None => gdk::DragAction::empty(),
        }
    }

    fn drop_files(&self, target: &gtk::DropTarget, value: &glib::Value, x: f64, y: f64) -> bool {
        self.mark_drop_place(None, false);
        let Some((place, _)) = self.drop_place(x, y) else {
            return false;
        };
        self.deliver_drop(target, value, place, (x, y))
    }

    /// A breadcrumb as a place for drops: into its folder, the button marked while a drop
    /// would go there.
    pub(super) fn crumb_drop_target(
        &self,
        button: &gtk::Button,
        place: PathBuf,
    ) -> gtk::DropTarget {
        let target = gtk::DropTarget::new(
            gdk::FileList::static_type(),
            gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::ASK,
        );
        target.set_preload(true);
        target.connect_motion(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            button,
            #[strong]
            place,
            #[upgrade_or]
            gdk::DragAction::empty(),
            move |target, _, _| {
                let action = panel.hover_action(target, &place);
                if action.is_empty() {
                    button.remove_css_class(DROP_INTO);
                } else {
                    button.add_css_class(DROP_INTO);
                }
                action
            }
        ));
        target.connect_leave(glib::clone!(
            #[weak]
            button,
            move |_| button.remove_css_class(DROP_INTO)
        ));
        target.connect_drop(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            #[weak]
            button,
            #[strong]
            place,
            #[upgrade_or]
            false,
            move |target, value, _, _| {
                button.remove_css_class(DROP_INTO);
                // Under the button, should the drop ask: the menu's point is the list's.
                let column_view = panel.imp().column_view.get();
                let at = button
                    .compute_bounds(&column_view)
                    .map_or((0.0, 0.0), |bounds| {
                        (
                            f64::from(bounds.x() + bounds.width() / 2.0),
                            f64::from(bounds.y() + bounds.height()),
                        )
                    });
                panel.deliver_drop(target, value, place.clone(), at)
            }
        ));
        target
    }

    /// Carries a drop of `value` into `place` out, or asks at `at` (in the column view's
    /// coordinates) what to do with it.
    fn deliver_drop(
        &self,
        target: &gtk::DropTarget,
        value: &glib::Value,
        place: PathBuf,
        at: (f64, f64),
    ) -> bool {
        let sources = paths_of(value);
        if sources.is_empty() {
            return false;
        }
        // What the hover found out, or, let go before the disk answered, asked now: once.
        let facts = target
            .current_drop()
            .and_then(|drop| known_facts(&drop, &place))
            .unwrap_or_else(|| PlaceFacts::look(&sources, &place));
        let Some(decision) = self.drop_decision(target, &sources, &place, facts) else {
            return false;
        };
        let names = DRAGGED.with_borrow(|dragged| {
            sources
                .iter()
                .map(|path| {
                    dragged
                        .iter()
                        .find(|(dragged, ..)| dragged == path)
                        .map(|(_, name, _)| name.clone())
                        .unwrap_or_else(|| {
                            path.file_name().map_or_else(String::new, |name| {
                                name.to_string_lossy().into_owned()
                            })
                        })
                })
                .collect()
        });
        match decision {
            Decision::Act(action) => self.carry_out_drop(sources, names, place, action),
            Decision::Ask { copy, r#move } => {
                self.imp()
                    .pending_drop
                    .replace(Some((sources, names, place)));
                self.ask_about_drop(copy, r#move, at.0, at.1);
            }
        }
        true
    }

    fn carry_out_drop(
        &self,
        sources: Vec<PathBuf>,
        names: Vec<String>,
        place: PathBuf,
        action: DropAction,
    ) {
        if let Some(callback) = self.imp().on_drop_callback.borrow().as_ref() {
            callback(sources, names, place, action);
        }
    }

    /// The menu's actions: `dnd.copy` and `dnd.move` carry the waiting drop out, `dnd.cancel`
    /// forgets it. On the panel, which the menu's popover hangs from.
    fn install_drop_menu_actions(&self) {
        let group = gio::SimpleActionGroup::new();
        for (name, action) in [
            ("copy", Some(DropAction::Copy)),
            ("move", Some(DropAction::Move)),
            ("cancel", None),
        ] {
            let entry = gio::SimpleAction::new(name, None);
            entry.connect_activate(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, _| {
                    let pending = panel.imp().pending_drop.take();
                    if let (Some((sources, names, place)), Some(action)) = (pending, action) {
                        panel.carry_out_drop(sources, names, place, action);
                    }
                }
            ));
            group.add_action(&entry);
        }
        self.insert_action_group("dnd", Some(&group));
        let _ = self.imp().drop_actions.set(group);
    }

    /// Asks at `(x, y)` whether to copy or to move what was dropped there, as Total
    /// Commander and Nautilus once did for the right button. What may not happen there is
    /// greyed.
    fn ask_about_drop(&self, copy: bool, r#move: bool, x: f64, y: f64) {
        if let Some(group) = self.imp().drop_actions.get() {
            for (name, enabled) in [("copy", copy), ("move", r#move)] {
                if let Some(action) = group
                    .lookup_action(name)
                    .and_downcast::<gio::SimpleAction>()
                {
                    action.set_enabled(enabled);
                }
            }
        }
        let menu = gio::Menu::new();
        let choices = gio::Menu::new();
        choices.append(Some(&tr!("Copy here")), Some("dnd.copy"));
        choices.append(Some(&tr!("Move here")), Some("dnd.move"));
        menu.append_section(None, &choices);
        let cancel = gio::Menu::new();
        cancel.append(Some(&tr!("Cancel")), Some("dnd.cancel"));
        menu.append_section(None, &cancel);
        self.popup_context_menu(
            menu.upcast_ref(),
            gdk::Rectangle::new(x as i32, y as i32, 1, 1),
        );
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
    let Some((_, name, is_dir)) = first else { return };
    let icon_name = utils::get_file_icon(Path::new(&name), is_dir, false);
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
             columnview row.drop-into, .path-bar button.drop-into {
                 background-color: alpha(@accent_bg_color, .25);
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
    fn a_right_button_drag_of_ours_asks_whatever_comes_through() {
        // XDND brings one suggested action: a copy.
        assert_eq!(asks(gdk::DragAction::COPY, Some(true)), Some(true));
        assert_eq!(
            asks(gdk::DragAction::COPY, Some(false)),
            Some(false),
            "out of an archive"
        );
        assert_eq!(
            asks(BOTH | gdk::DragAction::ASK, None),
            None,
            "the left button acts"
        );
        assert_eq!(
            asks(gdk::DragAction::ASK, None),
            Some(true),
            "a source that only asks"
        );
        assert_eq!(
            asks(gdk::DragAction::COPY | gdk::DragAction::ASK, None),
            None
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

    /// What the disk has to be asked about a place: where the files already are and into
    /// one of them is refused, a folder beside them is not; and whether it is on their disk.
    #[test]
    fn a_place_is_refused_where_the_files_are_and_inside_them() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("folder");
        std::fs::create_dir_all(folder.join("inside")).unwrap();
        let beside = tmp.path().join("beside");
        std::fs::create_dir(&beside).unwrap();
        let sources = [folder.clone()];

        assert_eq!(
            PlaceFacts::look(&sources, tmp.path()),
            PlaceFacts { blocked: true, same: true },
            "where it already is"
        );
        assert!(PlaceFacts::look(&sources, &folder.join("inside")).blocked, "into itself");
        assert_eq!(PlaceFacts::look(&sources, &beside), PlaceFacts { blocked: false, same: true });
        assert!(!PlaceFacts::look(&sources, Path::new("/no/such/place")).same);
    }
}
