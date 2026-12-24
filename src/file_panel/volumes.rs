// SPDX-License-Identifier: GPL-3.0-or-later

//! The panel's volume list: the model, row rendering, mounting and ejecting.

use glib::subclass::prelude::*;
use gtk::prelude::*;
use gtk::{Box, Button, Image, Label, Orientation, Separator, Spinner};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::{Cell, OnceCell, RefCell};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use tr::tr;
use tracing::{debug, error, info, warn};

use super::FilePanel;
use super::mount_state::MountState;

/// One of the places above the drives in the dropdown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Standard {
    /// The recent files: a list, not a folder.
    Recent,
    #[default]
    Home,
    Desktop,
    /// The wastebasket, standing at [`crate::trash::root`].
    Wastebasket,
    Root,
}

impl Standard {
    fn name(self) -> String {
        match self {
            Standard::Recent => tr!("Recent"),
            Standard::Home => tr!("Home folder"),
            Standard::Desktop => tr!("Desktop"),
            Standard::Wastebasket => tr!("Wastebasket"),
            Standard::Root => tr!("Filesystem root"),
        }
    }

    fn icon(self) -> &'static str {
        match self {
            Standard::Recent => "document-open-recent-symbolic",
            Standard::Home => "user-home-symbolic",
            Standard::Desktop => "user-desktop-symbolic",
            Standard::Wastebasket => crate::trash::ICON,
            Standard::Root => "drive-harddisk-system-symbolic",
        }
    }
}

/// The places above the drives, in Nautilus's order, each with where it leads — the recent
/// files lead to no folder. The desktop only where it is a folder of its own: with none set
/// up, GLib names the home folder itself.
fn standard_places(
    home: &Path,
    desktop: Option<&Path>,
    trash: &Path,
) -> Vec<(Standard, Option<PathBuf>)> {
    let desktop = desktop.filter(|desktop| *desktop != home);
    [
        (Standard::Recent, None),
        (Standard::Home, Some(home.to_path_buf())),
        (Standard::Desktop, desktop.map(Path::to_path_buf)),
        (Standard::Wastebasket, Some(trash.to_path_buf())),
        (Standard::Root, Some(PathBuf::from("/"))),
    ]
    .into_iter()
    .filter(|(place, path)| *place != Standard::Desktop || path.is_some())
    .collect()
}

/// The widgets of one row in the volumes dropdown (built in setup, found again in bind).
pub(super) struct VolumeRowWidgets {
    icon: Image,
    label: Label,
    spinner: Spinner,
    eject_button: Button,
}

impl VolumeRowWidgets {
    pub(super) fn setup() -> Box {
        let main_box = Box::new(Orientation::Horizontal, 8);
        main_box.set_hexpand(true);

        let icon = Image::new();
        icon.set_pixel_size(16);

        let label = Label::new(None);
        label.set_halign(gtk::Align::Start);
        label.set_hexpand(true);

        // The action name is not set here: without a target GTK refuses to activate it
        // ("parameter type s, target type NULL"), the click falls through to the list
        // row, the row gets selected — and the volume is mounted right back again.
        // The name is set in bind, together with its target.
        let eject_button = Button::new();
        eject_button.set_has_frame(false);
        eject_button.add_css_class("flat");
        eject_button.set_visible(false);
        eject_button.set_child(Some(&Image::from_icon_name("media-eject-symbolic")));

        let spinner = Spinner::new();
        spinner.set_visible(false);

        main_box.append(&icon);
        main_box.append(&label);
        main_box.append(&spinner);
        main_box.append(&eject_button);

        main_box
    }

    pub(super) fn from_box(main_box: &Box) -> Option<Self> {
        let child1 = main_box.first_child();
        let icon = child1.as_ref()?.downcast_ref::<Image>()?.clone();

        let child2 = child1?.next_sibling();
        let label = child2.as_ref()?.downcast_ref::<Label>()?.clone();

        let child3 = child2?.next_sibling();
        let spinner = child3.as_ref()?.downcast_ref::<Spinner>()?.clone();

        let child4 = child3?.next_sibling();
        let eject_button = child4.as_ref()?.downcast_ref::<Button>()?.clone();

        Some(Self { icon, label, spinner, eject_button })
    }
}

mod imp {
    use super::*;

    /// The fields never change after construction, hence `OnceCell` and not `RefCell`.
    #[derive(Default)]
    pub struct VolumeItem {
        pub name: OnceCell<String>,
        pub mount: OnceCell<Option<gio::Mount>>,
        pub volume: OnceCell<Option<gio::Volume>>,
        pub uri: OnceCell<Option<String>>,
        pub can_unmount: Cell<bool>,
        pub can_eject: Cell<bool>,
        /// One of the standard places (the home folder, the filesystem root) rather than
        /// a drive. This is what the list is grouped into sections by.
        pub is_standard_place: Cell<bool>,
        /// Which one, for a standard place.
        pub standard: Cell<Standard>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for VolumeItem {
        const NAME: &'static str = "GrustyFmVolumeItem";
        type Type = super::VolumeItem;
    }

    impl ObjectImpl for VolumeItem {}
}

glib::wrapper! {
    /// A volume in the dropdown list.
    ///
    /// A GObject so that it can live directly in a `gio::ListStore`: a parallel
    /// `Vec<VolumeItem>` used to sit next to the list of names, and a row found its
    /// data by its position in that vector.
    pub struct VolumeItem(ObjectSubclass<imp::VolumeItem>);
}

impl VolumeItem {
    fn new_from_mount(mount: &gio::Mount) -> Self {
        let root = mount.default_location();
        let volume = mount.volume();

        let can_eject = mount.can_eject() || volume.as_ref().is_some_and(|v| v.can_eject());
        let can_unmount = mount.can_unmount() && !can_eject;

        Self::build(
            mount.name().to_string(),
            Some(mount.clone()),
            volume,
            Some(root.uri().to_string()),
            can_unmount,
            can_eject,
        )
    }

    fn new_from_volume(volume: &gio::Volume) -> Self {
        Self::build(
            volume.name().to_string(),
            None,
            Some(volume.clone()),
            None,
            false,
            volume.can_eject(),
        )
    }

    fn new_standard(place: Standard, path: Option<&Path>) -> Self {
        let uri = path.map(|path| gio::File::for_path(path).uri().to_string());
        let item = Self::build(place.name(), None, None, uri, false, false);
        item.imp().is_standard_place.set(true);
        item.imp().standard.set(place);
        item
    }

    fn build(
        name: String,
        mount: Option<gio::Mount>,
        volume: Option<gio::Volume>,
        uri: Option<String>,
        can_unmount: bool,
        can_eject: bool,
    ) -> Self {
        let object: Self = glib::Object::new();
        let imp = object.imp();

        imp.name.set(name).expect("the object was just created");
        imp.mount.set(mount).expect("the object was just created");
        imp.volume.set(volume).expect("the object was just created");
        imp.uri.set(uri).expect("the object was just created");
        imp.can_unmount.set(can_unmount);
        imp.can_eject.set(can_eject);

        object
    }

    pub(super) fn name(&self) -> String {
        self.imp().name.get().cloned().unwrap_or_default()
    }

    /// What identifies this volume among the others.
    ///
    /// The mount's URI, which is unique per mount, rather than the displayed name,
    /// which is a label the user can set to anything and two drives can share. Every
    /// row that offers an eject button has a mount, and therefore a URI; the fallback
    /// to the name only ever applies to rows without one, which have no button.
    pub(super) fn key(&self) -> String {
        self.uri().unwrap_or_else(|| self.name())
    }

    fn mount(&self) -> Option<gio::Mount> {
        self.imp().mount.get().cloned().flatten()
    }

    /// Where the volume sits in the filesystem, if it is anywhere at all.
    ///
    /// The mount's **root**, not its default location, because this is what paths are
    /// matched against to decide which volume the panel is standing on. The two differ on
    /// a server: sftp mounts the remote filesystem at the root and points the default
    /// location at the remote home, so matching on the latter would leave everything above
    /// that home unaccounted for and the dropdown would name the local filesystem root
    /// instead. For a local drive the two are the same path.
    ///
    /// A volume that is not mounted has no place yet.
    fn root(&self) -> Option<PathBuf> {
        match self.mount() {
            Some(mount) => mount.root().path(),
            None => self.uri().and_then(|uri| gio::File::for_uri(&uri).path()),
        }
    }

    fn volume(&self) -> Option<gio::Volume> {
        self.imp().volume.get().cloned().flatten()
    }

    fn uri(&self) -> Option<String> {
        self.imp().uri.get().cloned().flatten()
    }

    fn can_unmount(&self) -> bool {
        self.imp().can_unmount.get()
    }

    fn can_eject(&self) -> bool {
        self.imp().can_eject.get()
    }

    fn is_standard_place(&self) -> bool {
        self.imp().is_standard_place.get()
    }

    /// Which standard place this is; `None` for a drive.
    fn standard(&self) -> Option<Standard> {
        self.is_standard_place().then(|| self.imp().standard.get())
    }

    /// Whether this is a server rather than something attached to this machine.
    ///
    /// Asked of the mount itself, which knows its own scheme, rather than of the FUSE path
    /// it is reachable by. What it changes is only the wording on the button: detaching a
    /// drive and disconnecting from a server are the same call and a different sentence.
    fn is_remote(&self) -> bool {
        self.mount()
            .is_some_and(|mount| !matches!(mount.root().uri_scheme().as_deref(), Some("file")))
    }
}

impl FilePanel {
    /// Hands the dropdown a view of the volumes that is grouped into sections: the
    /// standard places, then the drives.
    ///
    /// The line between the two is a **section header**, and that is the whole point of
    /// the arrangement: a header is drawn by the list itself, between the rows and
    /// outside them, so selecting the row under it does not paint over it. A separator
    /// packed inside the row was highlighted along with the row, because a row's
    /// background covers everything it holds.
    ///
    /// `GtkSortListModel` is here only to carry the sections — a `GListStore` has none,
    /// and a section has to be a contiguous run, so the section sorter is the main sorter
    /// too. The sort is stable, so the order within each section stays the one
    /// `collect_volumes` built. The dropdown wraps this in a filter model and a selection
    /// of its own, and both of those pass sections through (checked in GTK's sources,
    /// not assumed).
    pub(super) fn setup_volume_model(&self) {
        let imp = self.imp();

        let sorter = gtk::CustomSorter::new(|a, b| {
            let standard = |item: &glib::Object| {
                item.downcast_ref::<VolumeItem>().is_some_and(VolumeItem::is_standard_place)
            };
            match (standard(a), standard(b)) {
                (true, false) => gtk::Ordering::Smaller,
                (false, true) => gtk::Ordering::Larger,
                _ => gtk::Ordering::Equal,
            }
        });

        let sections =
            gtk::SortListModel::new(Some(imp.volumes_store().clone()), Some(sorter.clone()));
        sections.set_section_sorter(Some(&sorter));

        imp.volumes_dropdown.set_model(Some(&sections));
        imp.volumes_dropdown.set_header_factory(Some(&Self::section_header_factory()));
        Self::install_dropdown_css();
    }

    /// Cuts the theme's own sizes out of two widgets in the volumes dropdown, once for
    /// the whole display.
    ///
    /// Both are there because the theme sizes a widget for what it usually holds, and
    /// ours hold something smaller:
    ///
    /// * A **section header** is sized for the text it normally carries — a letter above
    ///   a group of names — so its `min-height` and padding showed as a gap above the
    ///   first row and a hole under the last of the standard places. Ours holds a line,
    ///   and the first section's header holds nothing at all. The spacing around the line
    ///   is the separator's own margins instead, where it can be seen and changed.
    /// * The **eject button** is sized as a button, which is taller than a row of an icon
    ///   and a label — so a row grew by some 8px the moment its volume was mounted and
    ///   the button appeared. Its height is now its icon's, which fits inside the row, so
    ///   mounting changes nothing but the row's contents. Measured: a `min-height` of
    ///   20px still stretched the row, 24px more so. The width is left generous — that
    ///   costs no height at all and the button is a small target as it is.
    fn install_dropdown_css() {
        static ONCE: std::sync::Once = std::sync::Once::new();

        ONCE.call_once(|| {
            let Some(display) = gtk::gdk::Display::default() else {
                return;
            };
            let provider = gtk::CssProvider::new();
            provider.load_from_string(
                ".volumes-dropdown listview > header { padding: 0; min-height: 0; }
                 .volumes-dropdown listview button { padding: 0 4px; min-height: 0; min-width: 24px; }",
            );
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        });
    }

    /// The header of a section: the line that tells the standard places from the drives.
    ///
    /// The first section opens the list and has nothing above it to be told apart from,
    /// so its header is left without a child at all.
    fn section_header_factory() -> gtk::SignalListItemFactory {
        let factory = gtk::SignalListItemFactory::new();

        factory.connect_bind(|_, header| {
            let Some(header) = header.downcast_ref::<gtk::ListHeader>() else {
                return;
            };

            if header.start() == 0 {
                header.set_child(gtk::Widget::NONE);
                return;
            }

            let separator = Separator::new(Orientation::Horizontal);
            separator.set_margin_top(3);
            separator.set_margin_bottom(3);
            header.set_child(Some(&separator));
        });

        factory
    }

    /// The eject action, shared by every row of the list.
    ///
    /// A row's button passes the volume's key as the action parameter, so there is no
    /// longer any need to connect a signal on every row binding.
    pub(super) fn install_volume_actions(&self) {
        let group = gio::SimpleActionGroup::new();
        let eject = gio::SimpleAction::new("eject", Some(glib::VariantTy::STRING));

        eject.connect_activate(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_, parameter| {
                let Some(key) = parameter.and_then(|value| value.str()) else {
                    return;
                };
                let Some(volume_item) = panel.find_volume(key) else {
                    warn!(volume = %key, "The volume vanished from the list before it could be ejected");
                    return;
                };
                panel.eject_volume(&volume_item);
            }
        ));

        group.add_action(&eject);
        self.insert_action_group("volumes", Some(&group));
    }

    /// Finds a volume in the model by its key.
    ///
    /// The key and not the displayed name: two drives can carry the same label, and
    /// looking up the first match then ejected whichever of them came first in the
    /// list rather than the one whose button was pressed.
    fn find_volume(&self, key: &str) -> Option<VolumeItem> {
        let store = self.imp().volumes_store();
        (0..store.n_items())
            .filter_map(|i| store.item(i).and_downcast::<VolumeItem>())
            .find(|item| item.key() == key)
    }

    /// Makes the list rows redraw for a changed mount state: the model's items
    /// themselves do not change.
    ///
    /// To the selection model `items_changed` looks like a wholesale replacement of the
    /// list, so the call is guarded by a flag — otherwise it reads as a user's choice.
    /// Only the fallback handler in `setup_volume_handlers` acts on that; activation,
    /// which is what normally drives the dropdown, is never emitted by a redraw.
    fn refresh_volume_rows(&self) {
        let imp = self.imp();
        let was_updating = imp.updating_dropdown.replace(true);
        let count = imp.volumes_store().n_items();
        imp.volumes_store().items_changed(0, count, count);
        imp.updating_dropdown.set(was_updating);
    }

    /// The volumes as the dropdown itself sees them.
    ///
    /// A position means something to `set_selected` only in this model — the sectioned
    /// view built by `setup_volume_model`, not the store underneath it.
    fn dropdown_items(&self) -> Vec<VolumeItem> {
        let Some(model) = self.imp().volumes_dropdown.model() else {
            return Vec::new();
        };
        (0..model.n_items())
            .map(|i| model.item(i).and_downcast::<VolumeItem>())
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }

    /// The position of `volume`, as the dropdown counts them.
    fn index_of_volume(&self, volume: &gio::Volume) -> Option<u32> {
        self.dropdown_items()
            .iter()
            .position(|item| item.volume().as_ref() == Some(volume))
            .map(|index| index as u32)
    }

    /// The volume a path lives on: the one whose root is the longest prefix of it.
    ///
    /// Longest, because the roots nest — everything is under the filesystem root, and
    /// the home folder is under it too, so the shortest match would name `/` for every
    /// path in the panel. Prefixes are compared by component, so `/media/usb2` is not
    /// a path on `/media/usb`.
    ///
    /// The roots are an argument rather than read from the model, which is what lets
    /// the choice be tested without a display.
    fn volume_for_path(roots: &[Option<PathBuf>], path: &Path) -> Option<usize> {
        roots
            .iter()
            .enumerate()
            .filter_map(|(index, root)| root.as_ref().map(|root| (index, root)))
            .filter(|(_, root)| path.starts_with(root))
            .max_by_key(|(_, root)| root.components().count())
            .map(|(index, _)| index)
    }

    /// Points the dropdown at the volume the panel is standing on.
    ///
    /// Called on every navigation: the selection is a function of where the panel is,
    /// and nothing else sets it. It used to be set only by picking from the list, so
    /// the button kept naming a volume the panel had long since left — after a bookmark,
    /// a step into a subdirectory, or `..` out of a drive.
    pub(super) fn sync_volume_selection(&self) {
        let imp = self.imp();
        let roots: Vec<Option<PathBuf>> =
            self.dropdown_items().iter().map(VolumeItem::root).collect();

        // Inside an archive the path to match on is where the archive itself lives: the
        // gvfs mount point belongs to no volume in the list — `is_system_mount` drops
        // everything under /run — so matching the real path would name `/` instead.
        // An administrator's place is on the volume of the folder it stands for.
        let current = self.current_path();
        let current = crate::admin::local_of(&current).unwrap_or(current);
        let displayed = crate::archive::display_path(&current);

        // The recent files are no folder, and the wastebasket is one place whatever disk
        // an item of it is on.
        let special = if self.showing_recent() {
            Some(Standard::Recent)
        } else if crate::trash::is_inside(&current) {
            Some(Standard::Wastebasket)
        } else {
            None
        };
        let index = match special {
            Some(place) => {
                self.dropdown_items().iter().position(|item| item.standard() == Some(place))
            }
            // No match at all leaves the dropdown alone rather than blanking it: an
            // absolute path always matches at least the filesystem root, so this is the
            // panel before it has been pointed anywhere.
            None => Self::volume_for_path(&roots, &displayed),
        };
        let Some(index) = index else {
            return;
        };

        let was_updating = imp.updating_dropdown.replace(true);
        imp.volumes_dropdown.set_selected(index as u32);
        imp.updating_dropdown.set(was_updating);
    }

    /// Goes to the volume the user picked, mounting it first if it is not mounted yet.
    fn open_volume(&self, volume_item: &VolumeItem) {
        if let Some(mount) = volume_item.mount() {
            // The volume is already mounted; go there and record it in the history.
            // path() is empty for volumes without a local path (network, MTP) — there
            // is nowhere to go for those.
            match mount.default_location().path() {
                Some(mount_path) => self.navigate_to(&mount_path),
                None => self.stay_out_of_volume(&volume_item.name()),
            }
        } else if let Some(volume) = volume_item.volume() {
            self.start_mounting(&self.imp().volumes_dropdown, &volume, &volume_item.name());
        } else if volume_item.standard() == Some(Standard::Recent) {
            self.show_recent();
        } else if let Some(uri) = volume_item.uri() {
            // A standard directory; go there and record it in the history
            if let Some(path) = gio::File::for_uri(&uri).path() {
                self.navigate_to(&path);
            }
        }
    }

    /// Says that the volume picked, though mounted, has no folder to go to, and puts the
    /// dropdown's label back on the one the panel stands on: the pick moved it.
    fn stay_out_of_volume(&self, name: &str) {
        warn!(volume = %name, "The volume has no local path, cannot navigate to it");
        self.sync_volume_selection();
        self.report_error(&tr!("\"{}\" cannot be opened: it has no folder on this computer", name));
    }

    /// The list inside the dropdown's popup.
    ///
    /// `GtkDropDown` does not expose it, so it is looked up in the widget tree: the
    /// popup is a `GtkPopover` child of the dropdown, and that list is the only
    /// `GtkListView` anywhere under it (`gtkdropdown.ui`).
    fn popup_list(widget: &gtk::Widget) -> Option<gtk::ListView> {
        if let Some(list) = widget.downcast_ref::<gtk::ListView>() {
            return Some(list.clone());
        }

        let mut child = widget.first_child();
        while let Some(candidate) = child {
            if let Some(found) = Self::popup_list(&candidate) {
                return Some(found);
            }
            child = candidate.next_sibling();
        }

        None
    }

    pub(super) fn setup_volume_handlers(&self) {
        let imp = self.imp();

        // Picking a volume, through the popup list's activation rather than the
        // dropdown's selection.
        //
        // A pick that lands on the row that is already selected changes no selection and
        // emits no `notify::selected-item`, so picking "Home folder" did nothing at all
        // from anywhere inside home: that row is selected from startup and the selection
        // never follows the panel. The popup list is `single-click-activate`, so it
        // reports every pick, the repeated one included.
        //
        // Should a future GTK build the dropdown differently, the list is not found and
        // the selection is listened to instead — that is the old behaviour, not none.
        match Self::popup_list(imp.volumes_dropdown.upcast_ref()) {
            Some(popup_list) => popup_list.connect_activate(glib::clone!(
                #[weak(rename_to = panel)]
                self,
                move |list, position| {
                    // The position is into the list's own model, which is the dropdown's
                    // filtered view of the volumes rather than the store itself.
                    let Some(volume_item) = list
                        .model()
                        .and_then(|model| model.item(position))
                        .and_downcast::<VolumeItem>()
                    else {
                        return;
                    };
                    panel.open_volume(&volume_item);
                }
            )),
            None => {
                warn!("The volumes dropdown has no list of its own, falling back to its selection");
                imp.volumes_dropdown.connect_selected_item_notify(glib::clone!(
                    #[weak(rename_to = panel)]
                    self,
                    move |dropdown| {
                        // Are we the ones changing the DropDown right now?
                        if panel.imp().updating_dropdown.get() {
                            return;
                        }
                        if let Some(volume_item) =
                            dropdown.selected_item().and_downcast::<VolumeItem>()
                        {
                            panel.open_volume(&volume_item);
                        }
                    }
                ))
            }
        };

        // mount_added
        imp.volume_monitor().connect_mount_added(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, mount| {
                panel.update_volumes();

                // Not in the `if let` below, which would hold the state to its end: choosing the
                // row draws it, and that asks the state.
                let waiting = mount.volume().and_then(|volume| {
                    let waiting = panel.imp().mount_state.borrow_mut().finish_mounting(&volume)?;
                    Some((volume, waiting))
                });
                // About to go there — unless the panel has gone elsewhere since.
                if let Some((volume, waiting)) = waiting
                    && panel.is_current_address(waiting.get())
                    && let Some(index) = panel.index_of_volume(&volume)
                {
                    let imp = panel.imp();
                    imp.updating_dropdown.set(true);
                    imp.volumes_dropdown.set_selected(index);
                    imp.updating_dropdown.set(false);
                }

                panel.refresh_volume_rows();
            }
        ));

        // mount_removed
        imp.volume_monitor().connect_mount_removed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, mount| {
                // The mount's root, not its default location: this asks whether the panel
                // is anywhere on what has just gone away, and on a server those are two
                // different places. Asked about the default location — the remote home —
                // a panel standing at `sftp://host/` or anywhere else outside that home
                // was left sitting on a dead mount.
                if let Some(mount_path) = mount.root().path() {
                    panel.navigate_home_if_in_unmounted_path(&mount_path);
                }
                panel.update_volumes();
            }
        ));

        // volume_added
        imp.volume_monitor().connect_volume_added(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, _volume| panel.update_volumes()
        ));

        // volume_removed
        imp.volume_monitor().connect_volume_removed(glib::clone!(
            #[weak(rename_to = panel)]
            self,
            move |_monitor, _volume| panel.update_volumes()
        ));
    }

    /// Mounts a volume and navigates into it once that is done — unless the panel has gone
    /// elsewhere meanwhile: then the volume is mounted, and the panel stays.
    fn start_mounting(&self, dropdown: &gtk::DropDown, volume: &gio::Volume, volume_name: &str) {
        let imp = self.imp();
        let generation = self.next_address_generation();

        let already = imp.mount_state.borrow().waiting_for(volume);
        if let Some(waiting) = already {
            // Being mounted already, and picked again: it is wanted again, wherever the panel
            // has been since.
            waiting.set(generation);
            return;
        }
        let waiting = imp.mount_state.borrow_mut().start_mounting(volume.clone(), generation);

        // Redraw so the spinner shows up
        let current_selected = dropdown.selected();
        self.refresh_volume_rows();

        // Force the DropDown's button to redraw
        imp.updating_dropdown.set(true);
        dropdown.set_selected(gtk::INVALID_LIST_POSITION);
        dropdown.set_selected(current_selected);
        imp.updating_dropdown.set(false);

        let panel = self.clone();
        let dropdown = dropdown.clone();
        let volume = volume.clone();
        let volume_name = volume_name.to_owned();

        glib::spawn_future_local(async move {
            // The same reason as in `eject_or_unmount`: an encrypted volume has a
            // question to ask, and `None` said there was nobody to ask it of.
            let operation =
                gtk::MountOperation::new(panel.root().and_downcast::<gtk::Window>().as_ref());
            let result = volume.mount_future(gio::MountMountFlags::NONE, Some(&operation)).await;

            panel.imp().mount_state.borrow_mut().finish_mounting(&volume);
            panel.refresh_volume_rows();

            match result {
                Ok(()) if !panel.is_current_address(waiting.get()) => {
                    debug!(volume = %volume_name, "Mounted, and the panel has gone elsewhere");
                }
                Ok(()) => {
                    if let Some(mount) = volume.get_mount() {
                        match mount.default_location().path() {
                            Some(mount_path) => panel.navigate_to(&mount_path),
                            None => panel.stay_out_of_volume(&volume_name),
                        }
                    }
                }
                Err(error) => {
                    // Redraw the DropDown's button
                    glib::idle_add_local_once(glib::clone!(
                        #[weak]
                        panel,
                        #[weak]
                        dropdown,
                        move || {
                            let imp = panel.imp();
                            imp.updating_dropdown.set(true);
                            let current = dropdown.selected();
                            dropdown.set_selected(gtk::INVALID_LIST_POSITION);
                            dropdown.set_selected(current);
                            imp.updating_dropdown.set(false);
                            // The pick moved the selection onto it, and the panel did not go.
                            panel.sync_volume_selection();
                        }
                    ));

                    // The password dialog closed with "Cancel" is an answer, not a failure.
                    if crate::admin::was_dismissed(&error) {
                        return;
                    }
                    crate::ui::error_dialog(
                        &panel,
                        &tr!("Could not mount the volume \"{}\"", volume_name),
                        &tr!("Error: {}", error),
                    );
                }
            }
        });
    }

    /// Rebuilds the volume list.
    ///
    /// Replacing the contents shifts the indices (a newly mounted volume takes its
    /// place among the others), which made the DropDown's selection drift onto a
    /// neighbouring volume, and the selection handler took that for a user action and
    /// navigated into a volume nobody asked for. Hence the rebuild is guarded by a flag,
    /// and the selection is put back afterwards — from where the panel stands, which is
    /// what decides it everywhere else too.
    pub(super) fn update_volumes(&self) {
        let imp = self.imp();

        let was_updating = imp.updating_dropdown.replace(true);

        let volumes = Self::collect_volumes(imp.volume_monitor());
        let store = imp.volumes_store();
        store.splice(0, store.n_items(), &volumes);

        imp.updating_dropdown.set(was_updating);

        self.sync_volume_selection();
    }

    /// Collects the list of volumes.
    ///
    /// A position is anchored to the device itself rather than to its mount state:
    /// volumes used to come in two groups — the mounted ones first, everything else
    /// after — and a row jumped from the second group to the first the moment its
    /// volume was mounted. Now `volumes()` decides the order and mounting changes only
    /// the contents of a row.
    fn collect_volumes(volume_monitor: &gio::VolumeMonitor) -> Vec<VolumeItem> {
        let mut volumes = Vec::new();

        // The standard places
        let home = glib::home_dir();
        let desktop = glib::user_special_dir(glib::UserDirectory::Desktop)
            .filter(|desktop| crate::gfile::may_be_dir(desktop));
        for (place, path) in standard_places(&home, desktop.as_deref(), &crate::trash::root()) {
            volumes.push(VolumeItem::new_standard(place, path.as_deref()));
        }

        let mut listed_roots = HashSet::new();

        for volume in volume_monitor.volumes() {
            match volume.get_mount() {
                Some(mount) => {
                    if Self::is_system_mount(&mount) {
                        continue;
                    }
                    listed_roots.insert(mount.default_location().uri().to_string());
                    volumes.push(VolumeItem::new_from_mount(&mount));
                }
                None => {
                    if Self::is_listable_volume(&volume) {
                        volumes.push(VolumeItem::new_from_volume(&volume));
                    }
                }
            }
        }

        // Mounts with no volume of their own: network shares, FUSE (rclone).
        // There is nothing to anchor them to, so they come last, and by their nature
        // they appear and disappear along with the mount.
        for mount in volume_monitor.mounts() {
            if Self::is_system_mount(&mount) {
                continue;
            }
            if !listed_roots.insert(mount.default_location().uri().to_string()) {
                continue; // already added through its own volume
            }
            volumes.push(VolumeItem::new_from_mount(&mount));
        }

        volumes
    }

    /// Whether a mount has no place in the list.
    ///
    /// Decided by the scheme of the mount's own root URI, not by where gvfs happens to put
    /// it. Everything gvfs mounts lands under `/run`, so the old path rule dropped every
    /// server along with the housekeeping mounts — a share the user was already connected
    /// to was simply invisible to this application. Archives are dropped still, but now
    /// because they are archives: an archive is a file, it is reached by opening it, and
    /// there is nothing in the volume list for it to be.
    ///
    /// Anything else is a place worth offering. gvfs reports no pseudo-backends among its
    /// mounts — no trash, recent, burn or network — measured on a machine where all of
    /// them are installed.
    ///
    /// **A shadowed mount is the same place as another entry.** An account in GNOME Online
    /// Accounts (Google Drive) is a volume, and once gvfs has mounted it, the volume monitor
    /// gives that volume a shadow mount standing for the real one and marks the real one
    /// shadowed — GIO's word for "do not show this". The dedup on the default location below
    /// does not catch it: the shadow's is the share's root, the real mount's is "My Drive"
    /// (`google-drive://…/0AC4…`). So the account was listed twice. Measured: by the time
    /// `mount-added` announces the shadow, the real mount already reports shadowed, so the
    /// rebuild that signal triggers sees one entry.
    fn is_system_mount(mount: &gio::Mount) -> bool {
        if mount.is_shadowed() {
            return true;
        }
        let root = mount.root();

        match root.uri_scheme().as_deref() {
            Some("file") => Self::is_system_path(root.path().as_deref()),
            Some(crate::remote::ARCHIVE_SCHEME) => true,
            _ => false,
        }
    }

    /// Whether a local path is housekeeping rather than somewhere to go.
    ///
    /// Split out from the mount so the rule can be tested without a volume monitor.
    fn is_system_path(path: Option<&Path>) -> bool {
        let Some(path) = path else {
            return false;
        };

        // System filesystems, by the folder and not by the letters: a disk may well be mounted
        // in `/development`. Mounts inside /home are left alone — those may well be the user's
        // own. /run/media holds removable media, not housekeeping mounts.
        if ["/proc", "/sys", "/dev", "/run", "/tmp"].iter().any(|system| path.starts_with(system)) {
            return !path.starts_with("/run/media");
        }

        // The home directory is already there as an entry of its own
        path == Path::new("/") || path == glib::home_dir()
    }

    /// Whether an unmounted volume is worth showing.
    fn is_listable_volume(volume: &gio::Volume) -> bool {
        match volume.uuid() {
            Some(uuid) => !uuid.is_empty(),
            None => {
                let name = volume.name().to_string();
                !name.is_empty() && !name.starts_with("System") && !name.starts_with('/')
            }
        }
    }

    /// The bind shared by every volume row: icon, name, spinner.
    pub(super) fn bind_volume_common(
        w: &VolumeRowWidgets,
        volume_item: &VolumeItem,
        mount_state: &RefCell<MountState<gio::Volume>>,
    ) {
        w.icon.set_icon_name(Some(Self::get_volume_icon(volume_item)));
        w.label.set_text(&volume_item.name());

        let is_mounting = volume_item
            .volume()
            .is_some_and(|volume| mount_state.borrow().waiting_for(&volume).is_some());
        w.spinner.set_visible(is_mounting);
        if is_mounting {
            w.spinner.start();
        } else {
            w.spinner.stop();
        }
    }

    /// Sets up the eject/unmount button (for list_factory only).
    ///
    /// No signal connections: the button is bound to the `volumes.eject` action, and
    /// all that is set here is its parameter and the look of the row.
    pub(super) fn bind_eject_button(w: &VolumeRowWidgets, volume_item: &VolumeItem) {
        let is_mounting = w.spinner.is_visible();
        let show = !is_mounting
            && volume_item.mount().is_some()
            && (volume_item.can_unmount() || volume_item.can_eject());

        if !show {
            // Rows are recycled, so the action is cleared explicitly: otherwise the
            // hidden button would keep the target of the previous volume.
            w.eject_button.set_action_name(None);
            w.eject_button.set_visible(false);
            return;
        }

        let tooltip = if volume_item.is_remote() {
            tr!("Disconnect")
        } else if volume_item.can_eject() {
            tr!("Eject")
        } else {
            tr!("Unmount")
        };
        w.eject_button.set_tooltip_text(Some(&tooltip));
        // Order matters: the target before the name, or GTK type-checks against an empty target
        w.eject_button.set_action_target_value(Some(&volume_item.key().to_variant()));
        w.eject_button.set_action_name(Some("volumes.eject"));
        w.eject_button.set_visible(true);
    }

    /// Ejects or unmounts a volume.
    ///
    /// A panel standing inside the mount point keeps it busy, so we navigate home
    /// before detaching. The other panel knows nothing of this — if it is the one
    /// holding the mount, the force-detach dialog is what is left.
    ///
    /// "Inside" is measured from the mount's **root**, which on a server is not its
    /// default location: standing at `sftp://host/` is standing on the mount just as
    /// much as standing in the remote home is.
    fn eject_volume(&self, volume_item: &VolumeItem) {
        let Some(mount) = volume_item.mount() else {
            return;
        };
        let volume_name = volume_item.name();
        let can_eject = volume_item.can_eject();

        if let Some(mount_path) = mount.root().path() {
            self.navigate_home_if_in_unmounted_path(&mount_path);
        }

        let panel = self.clone();
        let window = self.root().and_downcast::<gtk::Window>();

        glib::spawn_future_local(async move {
            let result = Self::eject_or_unmount(
                &mount,
                can_eject,
                gio::MountUnmountFlags::NONE,
                window.as_ref(),
            )
            .await;
            match result {
                Ok(()) => {
                    info!(volume = %volume_name, "Volume ejected/unmounted successfully");
                }
                // Whatever it asked was called off, or it has said why itself.
                Err(error) if crate::admin::was_dismissed(&error) => {
                    debug!(volume = %volume_name, %error, "Not disconnected");
                }
                Err(error) => {
                    // The error code is what decides. The message was matched
                    // before, against a string gio localises — which worked only for
                    // as long as the interface was Russian and nothing else. The
                    // substring test is kept behind the code as a fallback, for
                    // back ends that report a busy mount as a plain failure.
                    let busy = error.kind::<gio::IOErrorEnum>() == Some(gio::IOErrorEnum::Busy);
                    let error_msg = error.to_string();
                    if busy || error_msg.contains("busy") {
                        panel.show_force_eject_dialog(&mount, &volume_name, can_eject);
                    } else {
                        error!(volume = %volume_name, error = %error, "Failed to eject/unmount volume");
                        // This used to go to the log and nowhere else: the user pressed
                        // eject, nothing happened, and nothing said why.
                        panel.report_error(&tr!(
                            "Could not disconnect \"{}\": {}",
                            volume_name,
                            error
                        ));
                    }
                }
            }
        });
    }

    /// Detaches the volume, asking the user whatever the backend needs to ask.
    ///
    /// `gtk::MountOperation` rather than `None`: it is GTK's own `GMountOperation`, and it
    /// is what puts a question in front of the user when one has to be asked — a password
    /// for an encrypted volume, or a confirmation. Passing `None` said there was nobody to
    /// ask, so such a volume simply could not be detached. [`crate::remote`] has always
    /// done this correctly; the local path had not.
    async fn eject_or_unmount(
        mount: &gio::Mount,
        can_eject: bool,
        flags: gio::MountUnmountFlags,
        window: Option<&gtk::Window>,
    ) -> Result<(), glib::Error> {
        let operation = gtk::MountOperation::new(window);
        if can_eject {
            mount.eject_with_operation_future(flags, Some(&operation)).await
        } else {
            mount.unmount_with_operation_future(flags, Some(&operation)).await
        }
    }

    fn show_force_eject_dialog(&self, mount: &gio::Mount, volume_name: &str, can_eject: bool) {
        let dialog = crate::ui::question(
            &tr!("The volume \"{}\" is in use by applications", volume_name),
            &tr!("Do you want to disconnect it by force?"),
        );
        dialog.add_responses(&[("cancel", &tr!("Cancel")), ("force", &tr!("Disconnect by force"))]);
        dialog.set_response_appearance("force", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let mount = mount.clone();
        let volume_name = volume_name.to_owned();
        let window = self.root().and_downcast::<gtk::Window>();
        let window_for_report = window.clone();
        let panel_for_report = glib::object::WeakRef::new();
        panel_for_report.set(Some(self));

        glib::spawn_future_local(async move {
            if dialog.choose_future(window.as_ref()).await == "force" {
                match Self::eject_or_unmount(
                    &mount,
                    can_eject,
                    gio::MountUnmountFlags::FORCE,
                    window_for_report.as_ref(),
                )
                .await
                {
                    Ok(()) => info!(volume = %volume_name, "Volume force ejected/unmounted"),
                    Err(error) if crate::admin::was_dismissed(&error) => {
                        debug!(volume = %volume_name, %error, "Not disconnected");
                    }
                    Err(error) => {
                        error!(volume = %volume_name, %error, "Failed to force eject/unmount volume");
                        if let Some(panel) = panel_for_report.upgrade() {
                            panel.report_error(&tr!(
                                "Could not disconnect \"{}\": {}",
                                volume_name,
                                error
                            ));
                        }
                    }
                }
            }
        });
    }

    fn get_volume_icon(volume_item: &VolumeItem) -> &'static str {
        if let Some(mount) = volume_item.mount() {
            // Mounted volumes
            if let Some(ref volume) = mount.volume() {
                match volume.identifier("class") {
                    Some(class) if class.contains("network") => "folder-remote-symbolic",
                    Some(class) if class.contains("optical") => "media-optical-symbolic",
                    _ => {
                        if mount.can_eject() || volume.can_eject() {
                            "drive-removable-media-symbolic"
                        } else {
                            "drive-harddisk-symbolic"
                        }
                    }
                }
            } else {
                // A mount with no volume (a network one, say)
                "folder-remote-symbolic"
            }
        } else if let Some(volume) = volume_item.volume() {
            // Unmounted volumes
            if volume.can_eject() {
                "drive-removable-media-symbolic"
            } else {
                "drive-harddisk-symbolic"
            }
        } else {
            // The standard places, by which one rather than by the label: matching on the
            // label was only ever right in one language.
            volume_item.standard().map_or("folder-symbolic", Standard::icon)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The list as `collect_volumes` builds it: the standard places first, the drives
    /// after them.
    fn roots() -> Vec<Option<PathBuf>> {
        vec![
            Some(PathBuf::from("/home/u")),     // the home folder
            Some(PathBuf::from("/")),           // the filesystem root
            Some(PathBuf::from("/media/usb")),  // a mounted drive
            None,                               // a drive that is not mounted
            Some(PathBuf::from("/media/usb2")), // another one, sharing a name prefix
        ]
    }

    #[test]
    fn volume_of_a_subdirectory_is_the_one_it_is_on() {
        let index = FilePanel::volume_for_path(&roots(), Path::new("/home/u/sub/deeper"));
        assert_eq!(index, Some(0));
    }

    #[test]
    fn volume_home_wins_over_the_filesystem_root() {
        // Both are prefixes of it, and the longest one is the answer.
        let index = FilePanel::volume_for_path(&roots(), Path::new("/home/u"));
        assert_eq!(index, Some(0));
    }

    #[test]
    fn volume_of_a_path_on_no_drive_is_the_filesystem_root() {
        let index = FilePanel::volume_for_path(&roots(), Path::new("/etc/apt"));
        assert_eq!(index, Some(1));
    }

    #[test]
    fn volume_of_a_path_on_a_drive_is_that_drive() {
        let index = FilePanel::volume_for_path(&roots(), Path::new("/media/usb/photos"));
        assert_eq!(index, Some(2));
    }

    #[test]
    fn volume_match_is_by_component_not_by_string() {
        // /media/usb2 is not a path on /media/usb, though the one name starts with the
        // other.
        let index = FilePanel::volume_for_path(&roots(), Path::new("/media/usb2/photos"));
        assert_eq!(index, Some(4));
    }

    #[test]
    fn volume_that_is_not_mounted_never_matches() {
        assert_eq!(FilePanel::volume_for_path(&[None], Path::new("/home/u")), None);
    }

    #[test]
    fn volume_of_a_path_that_is_nowhere_is_nothing() {
        // The panel as constructed, before it has been pointed at a directory.
        assert_eq!(FilePanel::volume_for_path(&roots(), Path::new("")), None);
    }

    // === standard_places ===

    #[test]
    fn the_standard_places_come_in_nautiluss_order() {
        let home = Path::new("/home/u");
        let trash = Path::new("/home/u/.local/share/Trash/files");
        let places = standard_places(home, Some(Path::new("/home/u/Desktop")), trash);
        assert_eq!(
            places.iter().map(|(place, _)| *place).collect::<Vec<_>>(),
            [
                Standard::Recent,
                Standard::Home,
                Standard::Desktop,
                Standard::Wastebasket,
                Standard::Root
            ]
        );
        assert_eq!(places[0].1, None, "the recent files are no folder");
        assert_eq!(places[3].1.as_deref(), Some(trash));
    }

    #[test]
    fn a_desktop_that_is_no_folder_of_its_own_is_not_offered() {
        let home = Path::new("/home/u");
        let trash = Path::new("/t");
        for desktop in [None, Some(home)] {
            let places = standard_places(home, desktop, trash);
            assert!(!places.iter().any(|(place, _)| *place == Standard::Desktop), "{desktop:?}");
        }
    }

    // === is_system_path ===

    #[test]
    fn housekeeping_mounts_are_not_offered() {
        for path in ["/proc", "/sys/fs/cgroup", "/dev/shm", "/tmp/scratch", "/"] {
            assert!(
                FilePanel::is_system_path(Some(Path::new(path))),
                "{path} should be kept out of the list"
            );
        }
    }

    /// A drive mounted where drives are mounted, and one inside the home directory —
    /// which may well be the user's own and is deliberately left alone.
    #[test]
    fn a_real_drive_is_offered() {
        for path in ["/media/usb", "/mnt/backup", "/home/u/projects"] {
            assert!(
                !FilePanel::is_system_path(Some(Path::new(path))),
                "{path} should be in the list"
            );
        }
    }

    /// The rule went by the letters: a disk mounted beside `/dev` or `/tmp` was in no list.
    #[test]
    fn a_folder_called_somewhat_like_a_system_one_is_offered() {
        for path in ["/development", "/tmp-data", "/system", "/runs/2026", "/process"] {
            assert!(
                !FilePanel::is_system_path(Some(Path::new(path))),
                "{path} should be in the list"
            );
        }
    }

    #[test]
    fn removable_media_under_run_is_offered_with_or_without_a_label() {
        for path in ["/run/media/u/FD14-LITE", "/run/media/u/1234-ABCD", "/run/media/u/System"] {
            assert!(
                !FilePanel::is_system_path(Some(Path::new(path))),
                "{path} should be in the list"
            );
        }
    }

    #[test]
    fn runtime_mounts_outside_the_media_directory_are_not_offered() {
        for path in ["/run", "/run/lock", "/run/user/1000", "/run/media-other/usb"] {
            assert!(
                FilePanel::is_system_path(Some(Path::new(path))),
                "{path} should be kept out of the list"
            );
        }
    }

    /// The gvfs mount directory is under /run, which is what used to hide every server:
    /// a share is now told apart by its scheme and never reaches this rule at all.
    #[test]
    fn the_gvfs_directory_is_housekeeping_as_a_path() {
        assert!(FilePanel::is_system_path(Some(Path::new(
            "/run/user/1000/gvfs/sftp:host=example-server"
        ))));
    }

    #[test]
    fn a_mount_without_a_path_is_not_judged_by_one() {
        assert!(!FilePanel::is_system_path(None));
    }
}
