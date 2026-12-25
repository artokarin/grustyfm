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
//!
//! What another program is told of its drag is never that its files were moved
//! ([`answer_a_copy`]).

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{gdk, gio, glib};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use tr::tr;

use crate::file_entry::Named;
use crate::{gfile, mounts, utils};

use super::FilePanel;
use super::context_menu::Spot;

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

/// Reports a drop: the files, the folder they go to, and what to do.
pub(super) type DropCallback = Box<dyn Fn(Vec<Named>, PathBuf, DropAction)>;

/// A drop waiting for the menu's answer: the files, and where they go.
pub(super) type PendingDrop = (Vec<Named>, PathBuf);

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
    /// The rows a drag of ours carries, each with whether it is drawn as a folder, from its
    /// start to its end: a drop onto the other panel names them as the rows did — a title on
    /// Google Drive, where the path ends in an id — and the picture under the pointer is drawn
    /// from what the row knew, with no `stat` of a path that may have none.
    static DRAGGED: RefCell<Vec<(Named, bool)>> = const { RefCell::new(Vec::new()) };
    /// A drag of ours under way with the right button, which asks: whether it may move.
    static ASKING: Cell<Option<bool>> = const { Cell::new(None) };
    /// What the disk said of the places the drag under way went over.
    static HOVERED: RefCell<Hovered> = RefCell::new(Hovered::default());
}

/// What a place comes to for the files a drag carries, as far as the disk has to be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaceFacts {
    /// Refused whatever the action: where the files already are, or into one of them — a few
    /// calls, each a round trip on a server, and one more for every file of another program's
    /// ([`utils::transfer_block_reason`]). A hover asks it off the main thread, once a place for as long as the drag lasts ([`hover_facts`]); it used to
    /// be asked again at every move of the pointer, and the drag stood still.
    blocked: bool,
    /// On the first file's disk: what `by-location` moves within. Two `stat`s whatever the
    /// number of files, and none far away ([`same_place`]), asked at once, once a place: the
    /// action a hover shows is what the drop takes — on Wayland the compositor settles it
    /// while the pointer moves — and a hover that showed a copy while the disk was asked made
    /// a quick drop copy what it should have moved.
    same: bool,
}

impl PlaceFacts {
    /// What is known with nothing asked of a server: a place is open until the disk has said
    /// otherwise.
    fn at_once(sources: &[PathBuf], place: &Path) -> Self {
        PlaceFacts { blocked: false, same: same_as_the_first(sources, place) }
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
    /// What its source offers, as far as it has shown ([`offered_to_a_hover`]).
    offered: Option<gdk::DragAction>,
    /// Calls off what is still asked for that drag.
    asking: gio::Cancellable,
    places: HashMap<PathBuf, Seen>,
}

impl Hovered {
    /// Makes this about `drop`: what was asked for the drag before it is of no use, and not
    /// left waiting for a server.
    fn turn_to(&mut self, drop: &gdk::Drop) {
        if self.drop.upgrade().as_ref() == Some(drop) {
            return;
        }
        self.asking.cancel();
        self.drop.set(Some(drop));
        self.offered = None;
        self.asking = gio::Cancellable::new();
        self.places.clear();
        // Nor once this one is over, let go or taken elsewhere: with the last reference to it.
        drop.add_weak_ref_notify_local(glib::clone!(
            #[strong(rename_to = asking)]
            self.asking,
            move || asking.cancel()
        ));
    }
}

/// What a hover chooses from: all that the source of `drop` offers, whatever was answered so far.
///
/// On X11 the drop itself says so at every moment, less what the keys rule out. On Wayland it does
/// until the first answer: what it says from then on is what the compositor made of that answer,
/// a single action. Taken for all there was, the action of the first place stayed for the rest of
/// the drag: a file led over its own disk and let go on another was moved there, and one of
/// another program's was only ever copied, a copy being the answer while its drag is still being
/// read. So what it has shown is put together, all of it being shown whenever nothing is
/// answered. The keys are none of a hover's business there: the compositor puts them before our
/// answer, and what it came to is what the drop goes by.
fn offered_to_a_hover(drop: &gdk::Drop) -> gdk::DragAction {
    let shown = drop.actions();
    if !drop.display().backend().is_wayland() {
        return shown;
    }
    HOVERED.with_borrow_mut(|hovered| {
        hovered.turn_to(drop);
        *hovered.offered.insert(hovered.offered.map_or(shown, |before| before | shown))
    })
}

/// What `place` comes to for `drop`, the drag carrying `sources`. Asked of a place for the
/// first time, `same` is found out at once and `blocked` off the main thread; until that
/// answers, the place is taken for open, as a drag is while what it carries is still being
/// read, and the move of the pointer after the answer shows it.
fn hover_facts(drop: &gdk::Drop, sources: &[PathBuf], place: &Path) -> PlaceFacts {
    let (seen, asking) = HOVERED.with_borrow_mut(|hovered| {
        hovered.turn_to(drop);
        (hovered.places.get(place).copied(), hovered.asking.clone())
    });
    let seen = seen.unwrap_or_else(|| {
        let seen = Seen { blocked: None, same: same_as_the_first(sources, place) };
        HOVERED.with_borrow_mut(|hovered| hovered.places.insert(place.to_path_buf(), seen));
        let (sources, looked_at) = (as_dragged(sources.to_vec()), place.to_path_buf());
        let place = place.to_path_buf();
        let asked_for = drop.downgrade();
        glib::spawn_future_local(async move {
            let looked = gio::spawn_blocking(move || {
                utils::transfer_block_reason(&sources, &looked_at, &asking).is_some()
            });
            let Ok(blocked) = looked.await else { return };
            HOVERED.with_borrow_mut(|hovered| {
                // Not if another drag has begun meanwhile.
                if asked_for.upgrade().is_some_and(|drop| hovered.drop.upgrade() == Some(drop))
                    && let Some(seen) = hovered.places.get_mut(&place)
                {
                    seen.blocked = Some(blocked);
                }
            });
        });
        seen
    });
    PlaceFacts { blocked: seen.blocked.unwrap_or(false), same: seen.same }
}

/// What a drop at `place` goes by: what the hover found out, or what is known at once. One let
/// go before the disk has answered goes on as open: whoever carries it out looks at that before
/// anything is written — a transfer with no dialog together with its items
/// ([`crate::transfer_look`]), the dialog as it judges its path. Asked here, on the main thread,
/// a quick drop onto a server that had stopped answering froze the window.
fn drop_facts(drop: &gdk::Drop, sources: &[PathBuf], place: &Path) -> PlaceFacts {
    let seen = HOVERED.with_borrow(|hovered| {
        if hovered.drop.upgrade().as_ref() != Some(drop) {
            return None;
        }
        hovered.places.get(place).copied()
    });
    match seen {
        Some(seen) => PlaceFacts { blocked: seen.blocked.unwrap_or(false), same: seen.same },
        None => PlaceFacts::at_once(sources, place),
    }
}

/// What a drop onto a panel may do.
fn taken() -> gdk::DragAction {
    gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::ASK
}

/// Where files may be dropped: read as soon as the drag comes over it, so that a place it may not
/// go is refused while it hovers, not after it was let go. `hover` marks the place at a point and
/// says what a drop there would do.
fn drop_target(
    hover: impl Fn(&gtk::DropTarget, f64, f64) -> gdk::DragAction + 'static,
) -> gtk::DropTarget {
    let target = gtk::DropTarget::new(gdk::FileList::static_type(), taken());
    target.set_preload(true);
    let hover = Rc::new(hover);
    // Where the drag was answered last, while it is here.
    let answered = Rc::new(Cell::new(None));
    let over = glib::clone!(
        #[strong]
        hover,
        #[strong]
        answered,
        move |target: &gtk::DropTarget, x: f64, y: f64| {
            answered.set(Some((x, y)));
            hover(target, x, y)
        }
    );
    // As it comes in, too: GTK's own answer to that is a copy, wherever it is.
    target.connect_enter(over.clone());
    target.connect_motion(over);
    // What another program's drag carries has just been read: answered anew, for the pointer may
    // not move again before it lets go.
    target.connect_value_notify(glib::clone!(
        #[strong]
        answered,
        move |target| {
            let (Some(drop), Some((x, y))) = (target.current_drop(), answered.get()) else {
                return;
            };
            if target.value().is_some() {
                let action = hover(target, x, y);
                let any_of = if action.is_empty() { action } else { target.actions() };
                drop.status(any_of, action);
            }
        }
    ));
    target.connect_current_drop_notify(move |target| {
        answered.set(None);
        // What [`answer_a_copy`] left for one drop is over with it.
        target.set_actions(taken());
    });
    target
}

/// Has the program whose files `drop` brings to `target` told that they were copied, whatever is
/// done with them.
///
/// Told of a move, a source deletes what it gave: that is what GTK has it do (`drag-end`, with
/// `delete_data`), for whoever took the files has them by then. Here the move is only begun by
/// then, and may wait for the F6 dialog's answer: tried with such a source, the file was gone
/// from both places — on X11 before anybody had said "Move". The files are moved by us, as every
/// file manager moves those it is given by name, and nothing is left for the source to delete.
///
/// It is told twice, for a source goes by the one or by the other (GTK 4.14 and 4.20 alike). By
/// the answer, on Wayland: GTK gives it as the drop's handler returns, as the action that both
/// `target` and the drag allow (`gtk_drop_target_do_drop`). By the last thing said while the drag
/// was still under way, on X11, whatever the answer. Where the drag allows moving alone, Shift
/// being held, there is nothing to say but "no": the source takes the drag for one called off,
/// and leaves its files be.
fn answer_a_copy(target: &gtk::DropTarget, drop: &gdk::Drop) {
    drop.status(gdk::DragAction::COPY, gdk::DragAction::COPY);
    target.set_actions(gdk::DragAction::COPY);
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

/// The gvfs mount `path` lies in, by its directory.
fn gvfs_mount<'a>(path: &'a Path, gvfs_root: &Path) -> Option<&'a std::ffi::OsStr> {
    path.strip_prefix(gvfs_root).ok()?.iter().next()
}

/// Whether the file `from` and the folder `to` are on one disk, as far as a move goes.
///
/// Asks nothing of a far away place, for the main thread asks this: it is told by where it is
/// mounted — a gvfs mount by its directory, all of them sharing one `st_dev`, so the number
/// would say nothing there either. On this machine the device tells: of the file itself, a link
/// moving as one, and of what `to` leads to, which is where the files go.
fn same_place(from: &Path, to: &Path) -> bool {
    let root = crate::remote::gvfs_root();
    match (gvfs_mount(from, &root), gvfs_mount(to, &root)) {
        (Some(a), Some(b)) => return a == b,
        (None, None) => {}
        _ => return false,
    }
    match (mounts::far_point(from, false), mounts::far_point(to, true)) {
        (Some(a), Some(b)) => a == b,
        (None, None) => {
            let (from, to) = (from.symlink_metadata(), to.metadata());
            matches!((from, to), (Ok(from), Ok(to)) if from.dev() == to.dev())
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
        .map(|list| list.files().iter().filter_map(gfile::path_of).collect())
        .unwrap_or_default()
}

/// The files a drop carries, by the rows they were dragged from, if those are of ours.
fn as_dragged(files: Vec<PathBuf>) -> Vec<Named> {
    DRAGGED.with_borrow(|dragged| {
        let rows: HashMap<&Path, &Named> =
            dragged.iter().map(|(row, _)| (row.path.as_path(), row)).collect();
        files
            .into_iter()
            .map(|path| match rows.get(path.as_path()) {
                Some(&row) => row.clone(),
                None => Named::by_path(path),
            })
            .collect()
    })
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

        let target = drop_target(glib::clone!(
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
        F: Fn(Vec<Named>, PathBuf, DropAction) + 'static,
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
        let mut actions = if entries.iter().any(|entry| crate::archive::is_inside(&entry.path())) {
            gdk::DragAction::COPY
        } else {
            gdk::DragAction::COPY | gdk::DragAction::MOVE
        };
        if asking {
            actions |= gdk::DragAction::ASK;
        }
        source.set_actions(actions);
        ASKING.set(asking.then_some(actions.contains(gdk::DragAction::MOVE)));

        let files: Vec<gio::File> =
            entries.iter().map(|entry| gfile::file(&entry.path())).collect();
        DRAGGED.set(entries.iter().map(|entry| (Named::from(entry), entry.is_dir())).collect());
        Some(gdk::ContentProvider::for_value(&gdk::FileList::from_array(&files).to_value()))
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
    /// itself, where the files already are, into an archive. `offered` is the actions there are
    /// to choose from, `facts` what the disk says of the place; the rest is told by the paths
    /// alone.
    fn drop_decision(
        &self,
        offered: gdk::DragAction,
        sources: &[PathBuf],
        place: &Path,
        facts: PlaceFacts,
    ) -> Option<Decision> {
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
        let mode = self.imp().settings.get().map_or(DropMode::Copy, |settings| {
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
        let Some(drop) = target.current_drop() else {
            return gdk::DragAction::empty();
        };
        // Before anything is answered, this being all that shows it.
        let offered = offered_to_a_hover(&drop);
        let Some(value) = target.value() else {
            return gdk::DragAction::COPY;
        };
        let sources = paths_of(&value);
        let facts = hover_facts(&drop, &sources, place);
        match self.drop_decision(offered, &sources, place, facts) {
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
        let target = drop_target(glib::clone!(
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
                let at = button.compute_bounds(&column_view).map_or((0.0, 0.0), |bounds| {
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
        let Some(drop) = target.current_drop() else {
            return false;
        };
        let facts = drop_facts(&drop, &sources, &place);
        let Some(decision) = self.drop_decision(drop.actions(), &sources, &place, facts) else {
            return false;
        };
        // Our own drags delete nothing as they end, and are told what was done.
        if drop.drag().is_none() {
            answer_a_copy(target, &drop);
        }
        let files = as_dragged(sources);
        match decision {
            Decision::Act(action) => self.carry_out_drop(files, place, action),
            Decision::Ask { copy, r#move } => {
                self.imp().pending_drop.replace(Some((files, place)));
                self.ask_about_drop(copy, r#move, at.0, at.1);
            }
        }
        true
    }

    fn carry_out_drop(&self, files: Vec<Named>, place: PathBuf, action: DropAction) {
        if let Some(callback) = self.imp().on_drop_callback.borrow().as_ref() {
            callback(files, place, action);
        }
    }

    /// The menu's actions: `dnd.copy` and `dnd.move` carry the waiting drop out, `dnd.cancel`
    /// forgets it. On the panel, which the menu's popover hangs from.
    fn install_drop_menu_actions(&self) {
        let group = gio::SimpleActionGroup::new();
        for (name, action) in
            [("copy", Some(DropAction::Copy)), ("move", Some(DropAction::Move)), ("cancel", None)]
        {
            let entry = gio::SimpleAction::new(name, None);
            entry.connect_activate(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |_, _| {
                    let pending = panel.imp().pending_drop.take();
                    if let (Some((files, place)), Some(action)) = (pending, action) {
                        panel.carry_out_drop(files, place, action);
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
                if let Some(action) = group.lookup_action(name).and_downcast::<gio::SimpleAction>()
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
        self.popup_context_menu(menu.upcast_ref(), gdk::Rectangle::new(x as i32, y as i32, 1, 1));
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
    let Some((Named { name, .. }, is_dir)) = first else { return };
    let icon_name = utils::get_file_icon(Path::new(&name), is_dir, false);
    let content = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    // Dark and rounded whatever it passes over: a bare label is lost on a list of names.
    content.add_css_class("osd");
    content.add_css_class("drag-label");
    let icon = gtk::Image::from_icon_name(icon_name);
    icon.set_pixel_size(32);
    content.append(&icon);
    let text = if count == 1 { name } else { tr!("{n} item" | "{n} items" % count) };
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
                assert_eq!(drop_action(gdk::DragAction::COPY, mode, same), Some(DropAction::Copy));
                assert_eq!(drop_action(gdk::DragAction::MOVE, mode, same), Some(DropAction::Move));
            }
        }
    }

    #[test]
    fn with_no_key_the_setting_decides() {
        assert_eq!(drop_action(BOTH, DropMode::Copy, true), Some(DropAction::Copy));
        assert_eq!(drop_action(BOTH, DropMode::Copy, false), Some(DropAction::Copy));
        assert_eq!(drop_action(BOTH, DropMode::ByLocation, true), Some(DropAction::Move));
        assert_eq!(drop_action(BOTH, DropMode::ByLocation, false), Some(DropAction::Copy));
    }

    #[test]
    fn a_right_button_drag_of_ours_asks_whatever_comes_through() {
        // XDND brings one suggested action: a copy.
        assert_eq!(asks(gdk::DragAction::COPY, Some(true)), Some(true));
        assert_eq!(asks(gdk::DragAction::COPY, Some(false)), Some(false), "out of an archive");
        assert_eq!(asks(BOTH | gdk::DragAction::ASK, None), None, "the left button acts");
        assert_eq!(asks(gdk::DragAction::ASK, None), Some(true), "a source that only asks");
        assert_eq!(asks(gdk::DragAction::COPY | gdk::DragAction::ASK, None), None);
    }

    #[test]
    fn nothing_offered_is_no_drop() {
        assert_eq!(drop_action(gdk::DragAction::LINK, DropMode::Copy, true), None);
        assert_eq!(drop_action(gdk::DragAction::empty(), DropMode::ByLocation, true), None);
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
        assert_eq!(gvfs_mount(sftp, root), gvfs_mount(same_host, root));
        assert_ne!(gvfs_mount(sftp, root), gvfs_mount(other, root));
        assert_eq!(gvfs_mount(Path::new("/home/u"), root), None);
    }

    #[test]
    fn local_paths_compare_by_device() {
        let dir = std::env::temp_dir();
        assert!(same_place(&dir, &dir));
        assert!(!same_place(&dir, Path::new("/no/such/place")));
    }

    /// A far away place is told by where it is mounted, and nothing in it is asked: what is said
    /// here of files that are not there, their device could not have said.
    #[test]
    fn a_far_place_is_told_by_its_mount_point() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (here, server) = (tmp.path().join("here"), tmp.path().join("server"));
        std::fs::create_dir(&here).unwrap();
        std::fs::create_dir(&server).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&server, &link).unwrap();
        let _far = mounts::pretended::mounted_at(&server);

        assert!(same_place(&server.join("not/there"), &server.join("nor/this")));
        assert!(!same_place(&server.join("not/there"), &here));
        assert!(!same_place(&here, &server));
        // Files go where a link to a folder leads; the link moves as the file it is.
        assert!(!same_place(&here, &link));
        assert!(same_place(&server.join("not/there"), &link));
        assert!(same_place(&link, &here));
    }

    /// Let go before the disk has answered, a drop goes on: the files' own folder is refused by
    /// the one who carries it out.
    #[test]
    fn a_place_is_open_until_the_disk_says_otherwise() {
        let tmp = tempfile::TempDir::new().unwrap();
        let folder = tmp.path().join("folder");
        std::fs::create_dir(&folder).unwrap();
        assert_eq!(
            PlaceFacts::at_once(&[folder], tmp.path()),
            PlaceFacts { blocked: false, same: true }
        );
    }
}
