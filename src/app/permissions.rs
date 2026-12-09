// SPDX-License-Identifier: GPL-3.0-or-later

//! Changing permissions, the owner and the group, in the properties window — and the
//! permissions of a folder's contents, from a dialog of their own.
//!
//! A change is made at once, as in Nautilus: a check box is a `chmod`, a pick in a list a
//! `chown`. While one is under way the controls are greyed, so quick clicks queue up in the
//! user's hand rather than race each other on the disk; once it is done, the files are read
//! again and the controls show what the disk says — a refused change springs back.
//!
//! Each file goes the way it can ([`modes::needs_admin`]): its own `gio::File` when this
//! process may make the change, its `admin://` twin when only root may ([`crate::admin`]),
//! and not at all when the backend cannot — a server that keeps no modes, an archive.
//! Several selected files are changed together: a check box sets or clears its bit in each
//! and leaves the rest of each file's permissions alone, and a bit that differs between
//! them is shown half-set. Links are left out: `chmod` on a link changes what it points at.

use adw::prelude::*;
use gtk::{gio, glib};
use libadwaita as adw;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;
use tr::tr;

use super::AppWindow;
use crate::admin;
use crate::file_entry::EntryData;
use crate::modes::{self, Bit, Change, ForContents, Me};

/// The nine permission bits, a row per class — owner, group, others — and in each row
/// reading, writing and running.
const GRID: [[u32; 3]; 3] = [[0o400, 0o200, 0o100], [0o040, 0o020, 0o010], [0o004, 0o002, 0o001]];
/// Set-user-id, set-group-id, sticky.
const SPECIAL: [u32; 3] = [0o4000, 0o2000, 0o1000];

/// How often the walk over a folder's contents is read while it runs.
const WALK_REFRESH: Duration = Duration::from_millis(100);

/// One file the editor changes, as the disk last said.
#[derive(Debug, Clone)]
struct Target {
    path: PathBuf,
    name: String,
    mode: u32,
    uid: u32,
    gid: u32,
    /// What its backend lets be changed at all.
    can_mode: bool,
    can_owner: bool,
    can_group: bool,
}

impl Target {
    /// Whether this process can make `change` one way or the other.
    fn reachable(&self, me: &Me, change: Change) -> bool {
        let backend = match change {
            Change::Mode(_) => self.can_mode,
            Change::Owner(_) => self.can_owner,
            Change::Group(_) => self.can_group,
        };
        backend
            && (!modes::needs_admin(me, self.uid, self.gid, change)
                || (admin::available() && admin::can_reach(&self.path)))
    }
}

/// Reads what the editor needs of each path. Blocking: on a server each is a round trip.
fn read_targets(items: &[(PathBuf, String)]) -> Vec<Target> {
    items
        .iter()
        .filter_map(|(path, name)| {
            let file = crate::gfile::file(path);
            let info = file
                .query_info(
                    "standard::type,unix::mode,unix::uid,unix::gid",
                    gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                    gio::Cancellable::NONE,
                )
                .ok()?;
            if info.file_type() == gio::FileType::SymbolicLink || !info.has_attribute("unix::mode") {
                return None;
            }
            let settable = file.query_settable_attributes(gio::Cancellable::NONE).ok();
            // What is in the wastebasket is kept as it went in.
            let kept = crate::trash::is_inside(path);
            let can = |attribute: &str| {
                !kept && settable.as_ref().is_some_and(|list| list.lookup(attribute).is_some())
            };
            let id = |attribute: &str| {
                info.has_attribute(attribute).then(|| info.attribute_uint32(attribute))
            };
            Some(Target {
                path: path.clone(),
                name: name.clone(),
                mode: info.attribute_uint32("unix::mode") & modes::PERMISSION_BITS,
                uid: id("unix::uid")?,
                gid: id("unix::gid")?,
                can_mode: can("unix::mode"),
                can_owner: can("unix::uid"),
                can_group: can("unix::gid"),
            })
        })
        .collect()
}

/// The check boxes of the permission grid, with the bit each stands for, and the rows
/// that hold them.
fn grid(exec_label: &str) -> (Vec<adw::ActionRow>, Vec<(u32, gtk::CheckButton)>) {
    let titles = [tr!("For the owner"), tr!("For the group"), tr!("For others")];
    let labels = [
        tr!("permission" => "Read"),
        tr!("permission" => "Write"),
        exec_label.to_string(),
    ];
    let mut rows = Vec::new();
    let mut checks = Vec::new();
    for (title, bits) in titles.iter().zip(GRID) {
        let row = adw::ActionRow::builder().title(title.as_str()).build();
        for (label, bit) in labels.iter().zip(bits) {
            let check = gtk::CheckButton::with_label(label);
            check.set_valign(gtk::Align::Center);
            row.add_suffix(&check);
            checks.push((bit, check));
        }
        rows.push(row);
    }
    (rows, checks)
}

/// The permission bits the grid's check boxes say.
fn grid_mode(checks: &[(u32, gtk::CheckButton)]) -> u32 {
    checks
        .iter()
        .filter(|(_, check)| check.is_active())
        .fold(0, |mode, (bit, _)| mode | bit)
}

fn execute_label(all_folders: bool) -> String {
    if all_folders {
        tr!("permission of a folder" => "Enter")
    } else {
        tr!("permission" => "Run")
    }
}

/// The two groups of the properties window that change things, and their state.
struct Editor {
    paths: Vec<(PathBuf, String)>,
    targets: RefCell<Vec<Target>>,
    users: RefCell<Vec<(u32, String)>>,
    groups: RefCell<Vec<(u32, String)>>,
    /// Set while the controls are being made to show the disk, so that their handlers do
    /// not take it for the user.
    syncing: Cell<bool>,
    me: Me,
    ownership: adw::PreferencesGroup,
    access: adw::PreferencesGroup,
    owner: adw::ComboRow,
    group: adw::ComboRow,
    /// The ids behind the lists' entries; `None` is "(different)".
    owner_ids: RefCell<Vec<Option<u32>>>,
    group_ids: RefCell<Vec<Option<u32>>>,
    checks: Vec<(u32, gtk::CheckButton)>,
    numeric: adw::EntryRow,
    window: glib::WeakRef<adw::Window>,
    toasts: glib::WeakRef<adw::ToastOverlay>,
    app: glib::WeakRef<AppWindow>,
}

/// The ownership and permission groups for `items`, or `None` when none of them can have
/// any: links only, or a backend with no modes.
pub(super) fn groups(
    app: &AppWindow,
    window: &adw::Window,
    toasts: &adw::ToastOverlay,
    items: &[EntryData],
) -> Option<(adw::PreferencesGroup, adw::PreferencesGroup)> {
    let editable: Vec<&EntryData> = items
        .iter()
        .filter(|item| !item.is_symlink && item.details.mode.is_some())
        .collect();
    if editable.is_empty() {
        return None;
    }
    let all_folders = editable.iter().all(|item| item.is_dir);

    let ownership = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Ownership"))
        .build();
    let owner = combo(&tr!("Owner"));
    let group = combo(&tr!("Group"));
    ownership.add(&owner);
    ownership.add(&group);

    let access = adw::PreferencesGroup::builder()
        .title(tr!("preferences group" => "Access"))
        .build();
    let (rows, mut checks) = grid(&execute_label(all_folders));
    for row in &rows {
        access.add(row);
    }
    let special = adw::ActionRow::builder().title(tr!("Special")).build();
    for (bit, (label, tooltip)) in SPECIAL.into_iter().zip([
        ("SUID", tr!("Runs as its owner, whoever starts it")),
        ("SGID", tr!("Runs as its group; in a folder, new files take the folder's group")),
        ("Sticky", tr!("In a folder, only a file's owner may delete or rename it")),
    ]) {
        let check = gtk::CheckButton::with_label(label);
        check.set_valign(gtk::Align::Center);
        check.set_tooltip_text(Some(&tooltip));
        special.add_suffix(&check);
        checks.push((bit, check));
    }
    access.add(&special);
    let numeric = adw::EntryRow::builder()
        .title(tr!("As a number"))
        .show_apply_button(true)
        .input_purpose(gtk::InputPurpose::Digits)
        .build();
    access.add(&numeric);

    // Greyed until the files have been read.
    ownership.set_sensitive(false);
    access.set_sensitive(false);

    let editor = Rc::new(Editor {
        paths: editable.iter().map(|item| (item.path.clone(), item.name.clone())).collect(),
        targets: RefCell::new(Vec::new()),
        users: RefCell::new(Vec::new()),
        groups: RefCell::new(Vec::new()),
        syncing: Cell::new(false),
        // The items come from one panel, so they are all an administrator's or none is.
        me: Me::at(&editable[0].path),
        ownership: ownership.clone(),
        access: access.clone(),
        owner,
        group,
        owner_ids: RefCell::new(Vec::new()),
        group_ids: RefCell::new(Vec::new()),
        checks,
        numeric,
        window: window.downgrade(),
        toasts: toasts.downgrade(),
        app: app.downgrade(),
    });

    if let [only] = editable.as_slice() {
        if only.is_dir {
            let contents = gtk::Button::builder()
                .label(tr!("To the contents…"))
                .tooltip_text(tr!("Give the files and folders inside permissions of their own"))
                .valign(gtk::Align::Center)
                .build();
            contents.add_css_class("flat");
            let weak = Rc::downgrade(&editor);
            contents.connect_clicked(move |_| {
                if let Some(editor) = weak.upgrade() {
                    editor.open_contents_dialog();
                }
            });
            access.set_header_suffix(Some(&contents));
        }
    }

    Editor::connect(&editor);
    // The widgets' handlers hold the editor weakly; this is the one strong hold, and it
    // goes with the window.
    let keeper = RefCell::new(Some(Rc::clone(&editor)));
    window.connect_destroy(move |_| {
        keeper.borrow_mut().take();
    });
    editor.reload(true);
    Some((ownership, access))
}

fn combo(title: &str) -> adw::ComboRow {
    let row = adw::ComboRow::builder().title(title).enable_search(true).build();
    row.set_expression(Some(gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        None::<gtk::Expression>,
        "string",
    )));
    row
}

impl Editor {
    fn connect(editor: &Rc<Editor>) {
        for (bit, check) in &editor.checks {
            let bit = *bit;
            let weak = Rc::downgrade(editor);
            check.connect_toggled(move |check| {
                let Some(editor) = weak.upgrade() else { return };
                if editor.syncing.get() {
                    return;
                }
                let on = check.is_active();
                editor.apply(move |target| Change::Mode(modes::with_bit(target.mode, bit, on)));
            });
        }

        let weak = Rc::downgrade(editor);
        editor.numeric.connect_apply(move |row| {
            let Some(editor) = weak.upgrade() else { return };
            match modes::parse_octal(&row.text()) {
                Some(mode) => editor.apply(move |_| Change::Mode(mode)),
                None => {
                    editor.toast(&tr!("\"{}\" is not a set of permissions, such as 644", row.text()));
                    editor.sync_controls();
                }
            }
        });

        let weak = Rc::downgrade(editor);
        editor.owner.connect_selected_notify(move |row| {
            let Some(editor) = weak.upgrade() else { return };
            if editor.syncing.get() {
                return;
            }
            let picked = editor.owner_ids.borrow().get(row.selected() as usize).copied().flatten();
            if let Some(uid) = picked {
                editor.apply(move |_| Change::Owner(uid));
            }
        });

        let weak = Rc::downgrade(editor);
        editor.group.connect_selected_notify(move |row| {
            let Some(editor) = weak.upgrade() else { return };
            if editor.syncing.get() {
                return;
            }
            let picked = editor.group_ids.borrow().get(row.selected() as usize).copied().flatten();
            if let Some(gid) = picked {
                editor.apply(move |_| Change::Group(gid));
            }
        });
    }

    fn toast(&self, message: &str) {
        if let Some(toasts) = self.toasts.upgrade() {
            toasts.add_toast(adw::Toast::new(message));
        }
    }

    /// Reads the files again, off the main thread, and shows what the disk says. The first
    /// time, the users and groups too.
    fn reload(self: &Rc<Self>, first: bool) {
        let paths = self.paths.clone();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let read = gio::spawn_blocking(move || {
                let names = first.then(|| (modes::all_users(), modes::all_groups()));
                (read_targets(&paths), names)
            })
            .await;
            let (Some(editor), Ok((targets, names))) = (weak.upgrade(), read) else { return };
            if let Some((users, groups)) = names {
                editor.users.replace(users);
                editor.groups.replace(groups);
            }
            editor.targets.replace(targets);
            editor.sync_controls();
        });
    }

    /// Makes every control show the files as last read, and greys what cannot be changed.
    fn sync_controls(&self) {
        self.syncing.set(true);
        let targets = self.targets.borrow();
        let modes: Vec<u32> = targets.iter().map(|target| target.mode).collect();

        for (bit, check) in &self.checks {
            let state = modes::bit_state(&modes, *bit);
            check.set_inconsistent(state == Bit::Mixed);
            check.set_active(state == Bit::Set);
        }
        let same = modes.first().filter(|first| modes.iter().all(|mode| mode == *first));
        self.numeric
            .set_text(&same.map(|&mode| crate::file_panel::columns::permission_digits(mode)).unwrap_or_default());

        let uids: Vec<u32> = targets.iter().map(|target| target.uid).collect();
        let gids: Vec<u32> = targets.iter().map(|target| target.gid).collect();
        fill_combo(&self.owner, &self.owner_ids, &self.users.borrow(), &uids);
        fill_combo(&self.group, &self.group_ids, &self.groups.borrow(), &gids);

        // What can be changed at all, whoever makes it — tried with a change that would
        // need the most: someone else's id.
        let can = |change: Change| !targets.is_empty() && targets.iter().all(|t| t.reachable(&self.me, change));
        let can_mode = can(Change::Mode(0));
        let can_owner = can(Change::Owner(u32::MAX));
        // A group can be one's own without the administrator; which one is picked is
        // checked when it is.
        let can_group = !targets.is_empty()
            && targets.iter().all(|t| {
                t.can_group
                    && (self.me.uid == 0
                        || t.uid == self.me.uid
                        || (admin::available() && admin::can_reach(&t.path)))
            });
        self.access.set_sensitive(can_mode);
        self.owner.set_sensitive(can_owner);
        self.group.set_sensitive(can_group);
        self.ownership.set_sensitive(can_owner || can_group);
        self.access.set_description(
            (!can_mode && !targets.is_empty()).then(|| self.why_not(Change::Mode(0))).as_deref(),
        );
        drop(targets);
        self.syncing.set(false);
    }

    /// Why a change cannot be made, for the group to say under its title.
    fn why_not(&self, change: Change) -> String {
        let targets = self.targets.borrow();
        let backend_refuses = targets.iter().any(|target| match change {
            Change::Mode(_) => !target.can_mode,
            Change::Owner(_) => !target.can_owner,
            Change::Group(_) => !target.can_group,
        });
        if targets.iter().any(|target| crate::trash::is_inside(&target.path)) {
            crate::trash::Block::Change.message()
        } else if backend_refuses {
            tr!("Where these files are, permissions cannot be changed")
        } else {
            tr!("This takes the administrator, and gvfs's admin backend is not installed")
        }
    }

    /// Makes `change_for(target)` to every target it changes, the way each can, then reads
    /// them all again.
    fn apply(self: &Rc<Self>, change_for: impl Fn(&Target) -> Change) {
        let planned: Vec<(Target, Change, bool)> = self
            .targets
            .borrow()
            .iter()
            .filter_map(|target| {
                let change = change_for(target);
                let unchanged = match change {
                    Change::Mode(mode) => mode & modes::PERMISSION_BITS == target.mode,
                    Change::Owner(uid) => uid == target.uid,
                    Change::Group(gid) => gid == target.gid,
                };
                if unchanged {
                    return None;
                }
                if !target.reachable(&self.me, change) {
                    self.toast(&tr!("\"{}\" cannot be changed here", target.name));
                    return None;
                }
                let as_admin = modes::needs_admin(&self.me, target.uid, target.gid, change);
                Some((target.clone(), change, as_admin))
            })
            .collect();
        if planned.is_empty() {
            self.sync_controls();
            return;
        }

        self.ownership.set_sensitive(false);
        self.access.set_sensitive(false);
        let editor = Rc::clone(self);
        glib::spawn_future_local(async move {
            if planned.iter().any(|(_, _, as_admin)| *as_admin) {
                let Some(window) = editor.window.upgrade() else { return };
                if let Err(error) = admin::mount(&window).await {
                    editor.toast(&tr!("Could not act as the administrator: {}", error.message()));
                    editor.reload(false);
                    return;
                }
            }
            for (target, change, as_admin) in &planned {
                let file = if *as_admin {
                    admin::file(&target.path)
                } else {
                    crate::gfile::file(&target.path)
                };
                let info = gio::FileInfo::new();
                let (attribute, value) = change.attribute();
                info.set_attribute_uint32(attribute, value);
                let done = file
                    .set_attributes_future(
                        &info,
                        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
                        glib::Priority::DEFAULT,
                    )
                    .await;
                if let Err(error) = done {
                    editor.toast(&tr!("Could not change \"{}\": {}", target.name, error.message()));
                }
            }
            editor.reload(false);
            if let (Some(app), Some((first, _))) = (editor.app.upgrade(), editor.paths.first()) {
                if let Some(parent) = first.parent() {
                    app.refresh_panels_under(parent);
                }
            }
        });
    }

    /// The dialog that gives a folder's contents permissions of their own.
    fn open_contents_dialog(self: &Rc<Self>) {
        let Some(folder) = self.targets.borrow().first().cloned() else { return };
        let Some(parent) = self.window.upgrade() else { return };
        ContentsDialog::open(&parent, folder, self.me.clone(), self.app.clone());
    }
}

/// Puts the names in `row`'s list and selects the one all `ids` share — or "(different)"
/// at the top when they do not. An id with no name, such as a deleted user's, is listed as
/// the number.
fn fill_combo(
    row: &adw::ComboRow,
    ids_of_entries: &RefCell<Vec<Option<u32>>>,
    named: &[(u32, String)],
    ids: &[u32],
) {
    let same = ids.first().copied().filter(|first| ids.iter().all(|id| id == first));
    let mut entries: Vec<(Option<u32>, String)> = Vec::new();
    if same.is_none() {
        entries.push((None, tr!("(different)")));
    }
    entries.extend(named.iter().map(|(id, name)| (Some(*id), name.clone())));
    if let Some(id) = same {
        if !named.iter().any(|(known, _)| *known == id) {
            entries.push((Some(id), id.to_string()));
        }
    }

    let names: Vec<&str> = entries.iter().map(|(_, name)| name.as_str()).collect();
    row.set_model(Some(&gtk::StringList::new(&names)));
    let selected = entries
        .iter()
        .position(|(id, _)| *id == same)
        .unwrap_or(0);
    row.set_selected(selected as u32);
    ids_of_entries.replace(entries.into_iter().map(|(id, _)| id).collect());
}

/// "To the contents…": new permissions for everything under a folder, folders and files
/// apart, walked on a thread of its own.
struct ContentsDialog {
    window: adw::Window,
    folder: Target,
    me: Me,
    app: glib::WeakRef<AppWindow>,
    folders: Vec<(u32, gtk::CheckButton)>,
    files: Vec<(u32, gtk::CheckButton)>,
    status: gtk::Label,
    apply: gtk::Button,
    close: gtk::Button,
    retry: gtk::Button,
    cancellable: RefCell<gio::Cancellable>,
}

impl ContentsDialog {
    fn open(parent: &adw::Window, folder: Target, me: Me, app: glib::WeakRef<AppWindow>) {
        let window = adw::Window::builder()
            .transient_for(parent)
            .modal(true)
            .title(tr!("Permissions of the contents of \"{}\"", folder.name))
            .default_width(560)
            .build();

        let start = ForContents::from_folder(folder.mode);
        let page = adw::PreferencesPage::new();
        let (folder_rows, folders) = grid(&execute_label(true));
        let (file_rows, files) = grid(&execute_label(false));
        for (title, rows, checks, mode) in [
            (tr!("Folders inside"), folder_rows, &folders, start.folders),
            (tr!("Files inside"), file_rows, &files, start.files),
        ] {
            let group = adw::PreferencesGroup::builder().title(title).build();
            for row in rows {
                group.add(&row);
            }
            for (bit, check) in checks {
                check.set_active(mode & bit != 0);
            }
            page.add(&group);
        }

        let status = gtk::Label::builder()
            .wrap(true)
            .xalign(0.0)
            .selectable(true)
            .visible(false)
            .build();
        let retry = gtk::Button::builder()
            .label(tr!("Retry as the administrator"))
            .halign(gtk::Align::Start)
            .visible(false)
            .build();
        let status_box = gtk::Box::new(gtk::Orientation::Vertical, 12);
        status_box.append(&status);
        status_box.append(&retry);
        let status_group = adw::PreferencesGroup::new();
        status_group.add(&status_box);
        page.add(&status_group);

        let close = gtk::Button::with_label(&tr!("Cancel"));
        let apply = gtk::Button::with_label(&tr!("Apply"));
        apply.add_css_class("suggested-action");
        let header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .build();
        header.pack_start(&close);
        header.pack_end(&apply);
        let toolbar = adw::ToolbarView::new();
        toolbar.add_top_bar(&header);
        toolbar.set_content(Some(&page));
        window.set_content(Some(&toolbar));

        let dialog = Rc::new(ContentsDialog {
            window: window.clone(),
            folder,
            me,
            app,
            folders,
            files,
            status,
            apply: apply.clone(),
            close: close.clone(),
            retry: retry.clone(),
            cancellable: RefCell::new(gio::Cancellable::new()),
        });

        let weak = Rc::downgrade(&dialog);
        apply.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.start(None);
            }
        });
        let weak = Rc::downgrade(&dialog);
        retry.connect_clicked(move |_| {
            if let Some(dialog) = weak.upgrade() {
                dialog.start(Some(true));
            }
        });
        close.connect_clicked(glib::clone!(
            #[weak]
            window,
            move |_| window.close()
        ));
        // Closing stops a walk that is still going; the dialog lives as long as the window.
        let keeper = RefCell::new(Some(Rc::clone(&dialog)));
        window.connect_close_request(move |_| {
            if let Some(dialog) = keeper.borrow_mut().take() {
                dialog.cancellable.borrow().cancel();
            }
            glib::Propagation::Proceed
        });
        window.present();
    }

    fn modes(&self) -> ForContents {
        ForContents {
            folders: grid_mode(&self.folders),
            files: grid_mode(&self.files),
        }
    }

    /// Walks the folder. `as_admin` is `Some(true)` for the retry; `None` decides by who
    /// owns the folder.
    fn start(self: &Rc<Self>, as_admin: Option<bool>) {
        let reachable = admin::available() && admin::can_reach(&self.folder.path);
        let as_admin = as_admin.unwrap_or_else(|| {
            modes::needs_admin(&self.me, self.folder.uid, self.folder.gid, Change::Mode(0))
                && reachable
        });
        let modes = self.modes();
        for (_, check) in self.folders.iter().chain(&self.files) {
            check.set_sensitive(false);
        }
        self.apply.set_visible(false);
        self.retry.set_visible(false);
        self.status.set_visible(true);
        self.status.set_text(&tr!("Changing…"));
        let cancellable = gio::Cancellable::new();
        self.cancellable.replace(cancellable.clone());

        let dialog = Rc::clone(self);
        glib::spawn_future_local(async move {
            if as_admin {
                if let Err(error) = admin::mount(&dialog.window).await {
                    dialog.status.set_text(&tr!("Could not act as the administrator: {}", error.message()));
                    dialog.close.set_label(&tr!("Close"));
                    return;
                }
            }

            let walk = Arc::new(modes::Walk::default());
            let walker = Arc::clone(&walk);
            let root = dialog.folder.path.clone();
            std::thread::spawn(move || {
                let file_of = |path: &std::path::Path| {
                    if as_admin {
                        admin::file(path)
                    } else {
                        crate::gfile::file(path)
                    }
                };
                modes::apply_to_contents(&root, modes, &file_of, &walker, &cancellable);
            });

            let weak = Rc::downgrade(&dialog);
            glib::timeout_add_local(WALK_REFRESH, move || {
                let Some(dialog) = weak.upgrade() else { return glib::ControlFlow::Break };
                let changed = walk.changed.load(Ordering::Relaxed);
                if !walk.done.load(Ordering::Acquire) {
                    dialog.status.set_text(&tr!("Changed so far: {}", changed));
                    return glib::ControlFlow::Continue;
                }
                dialog.finish(&walk, as_admin, reachable);
                glib::ControlFlow::Break
            });
        });
    }

    fn finish(&self, walk: &modes::Walk, as_admin: bool, reachable: bool) {
        let changed = walk.changed.load(Ordering::Relaxed);
        let failed = walk.failed.load(Ordering::Relaxed);
        let mut text = tr!("Changed: {}. Failed: {}.", changed, failed);
        let errors = walk.errors.lock().unwrap_or_else(|poison| poison.into_inner());
        for (path, reason) in errors.iter() {
            text.push('\n');
            text.push_str(&format!("{} — {}", crate::utils::format_path_for_display(path), reason));
        }
        self.status.set_text(&text);
        self.retry.set_visible(failed > 0 && !as_admin && reachable);
        self.close.set_label(&tr!("Close"));
        if let Some(app) = self.app.upgrade() {
            app.refresh_panels_under(&self.folder.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_grid_is_the_nine_bits_in_ls_order() {
        let bits: Vec<u32> = GRID.iter().flatten().copied().collect();
        assert_eq!(bits.iter().fold(0, |all, bit| all | bit), 0o777);
        assert_eq!(bits, [0o400, 0o200, 0o100, 0o040, 0o020, 0o010, 0o004, 0o002, 0o001]);
        assert_eq!(SPECIAL.iter().fold(0, |all, bit| all | bit), 0o7000);
    }
}
