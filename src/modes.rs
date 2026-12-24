// SPDX-License-Identifier: GPL-3.0-or-later

//! Unix permissions, owners and groups: what a change asks of whoever makes it, the walk
//! that gives a folder's contents new permissions, and the permissions a copy is given.
//!
//! Everything is a GIO attribute — `unix::mode`, `unix::uid`, `unix::gid` — set on a
//! `gio::File`, which is either the path's own or its `admin://` twin
//! ([`crate::admin`]); nothing here runs `chmod` or `chown` itself.

use gio::prelude::*;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use tr::tr;

/// The permission bits, set-id and sticky included; the rest of `st_mode` is the kind.
pub const PERMISSION_BITS: u32 = 0o7777;
/// Set-user-id, set-group-id and sticky: the bits beyond reading, writing and running.
pub const SPECIAL_BITS: u32 = 0o7000;
/// What a folder made inside a set-group-id folder is given by the kernel itself.
pub const SET_GROUP_ID: u32 = 0o2000;

/// How a copy's permissions come from its source's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Carry {
    /// A copy, as `cp` makes one without `-p`: the source's reading, writing and running,
    /// less the umask, and never set-user-id, set-group-id or sticky. Carried over, they
    /// made a program of the user's, copied into an administrator's place, one that runs as
    /// root; and a user whose umask keeps their files to themselves got copies anyone could
    /// read.
    Copy,
    /// A move that copies — across filesystems, or into a folder it merges with — as `mv`
    /// makes one: the permissions as they were, the special bits only while the copy has
    /// the source's owner and group. `mv` and `cp -p` drop them where the owner cannot be
    /// kept, and a copy here is always the owner's who makes it: in an administrator's
    /// place, root's.
    Move,
}

/// The permissions a copy is given. `source` is the source's mode — `None` where its place
/// keeps none, a phone's or WebDAV's — and `default` what a new file or folder is made with
/// then, `0o666` or `0o777`, less the umask, as `open` and `mkdir` take it. `same_owner`:
/// whether the copy has the source's owner and group.
pub fn carried(
    source: Option<u32>,
    default: u32,
    carry: Carry,
    same_owner: bool,
    umask: u32,
) -> u32 {
    match (source, carry) {
        (None, _) => default & 0o777 & !umask,
        (Some(mode), Carry::Copy) => mode & 0o777 & !umask,
        (Some(mode), Carry::Move) if same_owner => mode & PERMISSION_BITS,
        (Some(mode), Carry::Move) => mode & 0o777,
    }
}

/// This process's file-creation mask, as `/proc/self/status` gives it: `umask(2)` tells it
/// only by setting it, for a moment, under every other thread's feet — a copy making files
/// on one of them. Read once, since nothing here changes it; 022 where the line is not
/// there (Linux before 4.7).
pub fn umask() -> u32 {
    static UMASK: OnceLock<u32> = OnceLock::new();
    *UMASK.get_or_init(|| {
        std::fs::read_to_string("/proc/self/status")
            .ok()
            .and_then(|status| umask_in(&status))
            .unwrap_or(0o022)
    })
}

fn umask_in(status: &str) -> Option<u32> {
    let value = status.lines().find_map(|line| line.strip_prefix("Umask:"))?;
    u32::from_str_radix(value.trim(), 8).ok().filter(|mask| mask & !0o777 == 0)
}

/// "644", "0755", "4755": the permissions as `chmod` takes them, or `None` for anything
/// else.
pub fn parse_octal(text: &str) -> Option<u32> {
    let text = text.trim();
    if !(3..=4).contains(&text.len()) || !text.bytes().all(|b| (b'0'..=b'7').contains(&b)) {
        return None;
    }
    u32::from_str_radix(text, 8).ok()
}

/// How one bit stands across several files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bit {
    Set,
    Clear,
    /// Set on some and clear on others: a check box's in-between state.
    Mixed,
}

pub fn bit_state(modes: &[u32], bit: u32) -> Bit {
    let set = modes.iter().filter(|&&mode| mode & bit != 0).count();
    match set {
        0 => Bit::Clear,
        n if n == modes.len() => Bit::Set,
        _ => Bit::Mixed,
    }
}

/// `mode`'s permissions with `bit` set or cleared, and every other bit as it was: what a
/// check box does to each of several files.
pub fn with_bit(mode: u32, bit: u32, on: bool) -> u32 {
    let mode = mode & PERMISSION_BITS;
    if on { mode | bit } else { mode & !bit }
}

/// One change to one file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Change {
    /// New permission bits.
    Mode(u32),
    Owner(u32),
    Group(u32),
}

impl Change {
    /// The GIO attribute that makes it, and its value.
    pub fn attribute(&self) -> (&'static str, u32) {
        match *self {
            Change::Mode(mode) => ("unix::mode", mode & PERMISSION_BITS),
            Change::Owner(uid) => ("unix::uid", uid),
            Change::Group(gid) => ("unix::gid", gid),
        }
    }

    /// Whether it makes anything else of a file that has this `mode` and these owners.
    pub fn changes(&self, mode: u32, uid: u32, gid: u32) -> bool {
        match *self {
            Change::Mode(new) => new & PERMISSION_BITS != mode & PERMISSION_BITS,
            Change::Owner(new) => new != uid,
            Change::Group(new) => new != gid,
        }
    }
}

/// Who this process is, as far as permission to change a file goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Me {
    pub uid: u32,
    /// The primary group and the supplementary ones.
    pub groups: Vec<u32>,
}

impl Me {
    pub fn now() -> Self {
        // SAFETY: plain system calls; the buffer is sized by the first call.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        let count = unsafe { libc::getgroups(0, std::ptr::null_mut()) };
        let mut groups = vec![0; count.max(0) as usize];
        let written = unsafe { libc::getgroups(count, groups.as_mut_ptr()) };
        groups.truncate(written.max(0) as usize);
        groups.push(gid);
        Me { uid, groups }
    }

    /// Who acts on `path`: the administrator in an administrator's place, where every call
    /// goes through `admin://` already (see [`crate::admin`]), and this process elsewhere.
    pub fn at(path: &Path) -> Self {
        if crate::admin::is_admin(path) { Me { uid: 0, groups: vec![0] } } else { Self::now() }
    }
}

/// Held for the whole of a walk over the users or the groups. `setpwent`, `getpwent` and
/// `endpwent` keep their place in the database for the whole process, and `getpwent`
/// hands back an entry in a buffer of its own that its next call may move: two walks at
/// once — two properties windows opened together, each on a thread of Gio's — made each
/// other skip entries and read memory freed under them. The same for the groups.
static NSS_WALK: Mutex<()> = Mutex::new(());

/// Every user the system knows, `(uid, name)` by name — whatever NSS serves, so a
/// directory service's users too. Blocking: on a directory service, a round trip or more.
pub fn all_users() -> Vec<(u32, String)> {
    let mut users = Vec::new();
    let _walking = NSS_WALK.lock().unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: the passwd database's own iteration, alone in the process as far as this
    // program goes (`NSS_WALK`); each entry is copied out before the next call reuses its
    // memory.
    unsafe {
        libc::setpwent();
        loop {
            let entry = libc::getpwent();
            if entry.is_null() {
                break;
            }
            let name = std::ffi::CStr::from_ptr((*entry).pw_name).to_string_lossy().into_owned();
            users.push(((*entry).pw_uid, name));
        }
        libc::endpwent();
    }
    sorted(users)
}

/// Every group the system knows, `(gid, name)` by name. As [`all_users`].
pub fn all_groups() -> Vec<(u32, String)> {
    let mut groups = Vec::new();
    let _walking = NSS_WALK.lock().unwrap_or_else(|poison| poison.into_inner());
    // SAFETY: as in `all_users`.
    unsafe {
        libc::setgrent();
        loop {
            let entry = libc::getgrent();
            if entry.is_null() {
                break;
            }
            let name = std::ffi::CStr::from_ptr((*entry).gr_name).to_string_lossy().into_owned();
            groups.push(((*entry).gr_gid, name));
        }
        libc::endgrent();
    }
    sorted(groups)
}

/// By name, each id once: NSS can serve one from two sources.
fn sorted(mut named: Vec<(u32, String)>) -> Vec<(u32, String)> {
    named.sort_by(|a, b| a.1.cmp(&b.1));
    named.dedup_by_key(|(id, _)| *id);
    named
}

/// Whether making `change` to a file owned by `file_uid` takes the administrator: only
/// the owner may change permissions, only the owner may give a file to one of their own
/// groups, and only root may give it to someone else. A change that changes nothing needs
/// no one.
pub fn needs_admin(me: &Me, file_uid: u32, file_gid: u32, change: Change) -> bool {
    if me.uid == 0 {
        return false;
    }
    match change {
        Change::Mode(_) => file_uid != me.uid,
        Change::Owner(uid) => uid != file_uid,
        Change::Group(gid) => gid != file_gid && (file_uid != me.uid || !me.groups.contains(&gid)),
    }
}

/// What the contents dialog asks of one kind, the folders or the files: bits to set, bits
/// to take away, and every other bit left as each one has it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Bits {
    pub set: u32,
    pub clear: u32,
}

impl Bits {
    /// `mode`'s permissions with this asked of them.
    pub fn apply(self, mode: u32) -> u32 {
        (mode & PERMISSION_BITS & !self.clear) | self.set
    }

    pub fn is_empty(self) -> bool {
        self.set == 0 && self.clear == 0
    }
}

/// What a folder's contents are asked: the folders inside one thing, the files another,
/// and each one keeps what it is not asked to change. It used to be one set of permissions
/// for every folder and another for every file, which took running away from every
/// program inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ForContents {
    pub folders: Bits,
    pub files: Bits,
}

impl ForContents {
    pub fn is_empty(self) -> bool {
        self.folders.is_empty() && self.files.is_empty()
    }
}

/// How the walk over a folder's contents is going.
#[derive(Debug, Default)]
pub struct Walk {
    pub changed: AtomicU64,
    pub failed: AtomicU64,
    pub done: AtomicBool,
    /// The first few failures, with the reason, for the dialog to show.
    pub errors: Mutex<Vec<(PathBuf, String)>>,
}

/// How many failures the walk keeps the reasons of.
const KEPT_ERRORS: usize = 5;

impl Walk {
    fn fail(&self, path: &Path, error: impl ToString) {
        self.failed.fetch_add(1, Ordering::Relaxed);
        let mut errors = self.errors.lock().unwrap_or_else(|poison| poison.into_inner());
        if errors.len() < KEPT_ERRORS {
            errors.push((path.to_path_buf(), error.to_string()));
        }
    }
}

/// Gives everything under `root` — not `root` itself — what `modes` asks of it, then marks
/// the walk done. Links are passed over: `chmod` on a link changes what it points at.
/// Devices, sockets and fifos too: they are not what a folder's permissions are about. Only
/// what changes is counted.
///
/// This process's own, and never the administrator's: through `admin://` it could go by nothing
/// but paths — whoever may write into a folder inside could put a link in a subfolder's place
/// between two calls, and root would change whatever it leads to, `/etc/shadow` as soon as
/// anything. `chmod -R` walks by descriptors, as this does ([`crate::within`]), and gvfs has
/// none to give.
///
/// A folder that gives its owner reading and entry is changed before it is entered, any
/// other after — a folder made unreadable first could not be walked. Blocking, and
/// possibly for a long time — a big tree, a server — so this runs on a thread of its own,
/// not in the shared pool.
pub fn apply_to_contents(
    root: &Path,
    modes: ForContents,
    walk: &Walk,
    cancellable: &gio::Cancellable,
) {
    let _over = crate::thread_pool::Over(&walk.done);
    match crate::within::Within::new(root, cancellable) {
        Ok(within) => walk_folder(root, within, modes, walk, cancellable),
        Err(error) if !cancellable.is_cancelled() => walk.fail(root, error),
        Err(_) => {}
    }
}

/// What [`walk_folder`] has still to do: a folder to go through, or a mode to set.
enum Step {
    Folder(PathBuf),
    Mode { path: PathBuf, old: Option<u32>, new: Option<u32> },
}

/// Goes through `root`'s contents in the order a recursive walk would — each entry in turn,
/// a folder's contents before its next sibling — but by a loop over a stack of its own: a
/// call for each folder overflowed the thread's stack in a tree some thousands deep. A
/// folder's own mode is a step put before or after its contents, as it closes or not.
///
/// Each is given it through `within`, `root`'s own: a link put in a folder's place meanwhile leads
/// to nothing being changed outside of `root`.
fn walk_folder(
    root: &Path,
    mut within: crate::within::Within,
    modes: ForContents,
    walk: &Walk,
    cancellable: &gio::Cancellable,
) {
    let mut steps = vec![Step::Folder(root.to_path_buf())];
    while let Some(step) = steps.pop() {
        if cancellable.is_cancelled() {
            return;
        }
        match step {
            Step::Mode { path, old, new } => {
                set_mode(&path, old, new, &mut within, walk, cancellable);
            }
            Step::Folder(dir) => {
                // Reversed onto the stack, so that the first comes off it first.
                for (path, kind, mode) in contents(&dir, walk, cancellable).into_iter().rev() {
                    match kind {
                        gio::FileType::Directory => {
                            let new = mode.map(|mode| modes.folders.apply(mode));
                            let closes = new.is_some_and(|new| new & 0o500 != 0o500);
                            let set = Step::Mode { path: path.clone(), old: mode, new };
                            if closes {
                                steps.push(set);
                                steps.push(Step::Folder(path));
                            } else {
                                steps.push(Step::Folder(path));
                                steps.push(set);
                            }
                        }
                        gio::FileType::Regular => {
                            let new = mode.map(|mode| modes.files.apply(mode));
                            steps.push(Step::Mode { path, old: mode, new });
                        }
                        _ => {}
                    }
                }
            }
        }
    }
}

/// What is in `dir`: each entry's path, kind and mode. Listed whole and the listing closed
/// before anything in it is changed or entered, so a deep tree holds no open directory per
/// level.
fn contents(
    dir: &Path,
    walk: &Walk,
    cancellable: &gio::Cancellable,
) -> Vec<(PathBuf, gio::FileType, Option<u32>)> {
    let children = crate::gfile::listing(
        &crate::gfile::file(dir),
        "standard::type,unix::mode",
        gio::FileQueryInfoFlags::NOFOLLOW_SYMLINKS,
        cancellable,
    );
    let mut children = match children {
        Ok(children) => children,
        Err(error) => {
            if !cancellable.is_cancelled() {
                walk.fail(dir, error);
            }
            return Vec::new();
        }
    };

    let mut entries = Vec::new();
    for info in &mut children {
        match info {
            // Of a folder that may be listed and not entered: it used to be passed over in silence.
            Ok(info) if !crate::gfile::may_be_known(&info) => {
                let refused = std::io::Error::from_raw_os_error(libc::EACCES);
                walk.fail(&dir.join(info.name()), refused);
            }
            Ok(info) => {
                let mode =
                    info.has_attribute("unix::mode").then(|| info.attribute_uint32("unix::mode"));
                entries.push((dir.join(info.name()), info.file_type(), mode));
            }
            Err(error) => {
                if !cancellable.is_cancelled() {
                    walk.fail(dir, error);
                }
                break;
            }
        }
    }
    // An archive's `..`, or anything else no file could be called, is no way into what it
    // stands for: it keeps its permissions, and that is said with the failures.
    for name in children.passed_over() {
        walk.fail(&dir.join(name), tr!("No file can have this name; it was left as it was"));
    }
    entries
}

/// Gives `path` the permissions `new`, where it has any (`old`) and they differ.
fn set_mode(
    path: &Path,
    old: Option<u32>,
    new: Option<u32>,
    within: &mut crate::within::Within,
    walk: &Walk,
    cancellable: &gio::Cancellable,
) {
    let (Some(old), Some(new)) = (old, new) else { return };
    if new == old & PERMISSION_BITS {
        return;
    }
    match within.set_mode(path, new, cancellable) {
        Ok(()) => {
            walk.changed.fetch_add(1, Ordering::Relaxed);
        }
        Err(error) => {
            if !cancellable.is_cancelled() {
                walk.fail(path, error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn three_or_four_octal_digits_are_permissions() {
        assert_eq!(parse_octal("644"), Some(0o644));
        assert_eq!(parse_octal(" 0755 "), Some(0o755));
        assert_eq!(parse_octal("4755"), Some(0o4755));
        for wrong in ["", "64", "648", "77777", "rwx", "-644", "6 4"] {
            assert_eq!(parse_octal(wrong), None, "{wrong:?} was taken");
        }
    }

    #[test]
    fn a_bit_set_on_some_files_only_is_mixed() {
        assert_eq!(bit_state(&[0o644, 0o664], 0o020), Bit::Mixed);
        assert_eq!(bit_state(&[0o664, 0o664], 0o020), Bit::Set);
        assert_eq!(bit_state(&[0o644, 0o600], 0o020), Bit::Clear);
    }

    /// A check box changes its own bit in each file and leaves the others as each file
    /// had them.
    #[test]
    fn setting_a_bit_keeps_every_other_bit_of_each_file() {
        assert_eq!(with_bit(0o100644, 0o020, true), 0o664);
        assert_eq!(with_bit(0o600, 0o020, true), 0o620);
        assert_eq!(with_bit(0o4755, 0o4000, false), 0o755);
    }

    fn me() -> Me {
        Me { uid: 1000, groups: vec![1000, 27] }
    }

    #[test]
    fn in_an_administrators_place_it_is_root_who_acts() {
        if let Some(admin) = crate::admin::path_of(Path::new("/etc")) {
            assert_eq!(Me::at(&admin).uid, 0);
            assert!(!needs_admin(&Me::at(&admin), 1000, 1000, Change::Owner(1001)));
        }
        assert_eq!(Me::at(Path::new("/etc")).uid, Me::now().uid);
    }

    #[test]
    fn the_owner_changes_permissions_alone() {
        assert!(!needs_admin(&me(), 1000, 1000, Change::Mode(0o600)));
        assert!(needs_admin(&me(), 0, 0, Change::Mode(0o600)));
    }

    #[test]
    fn a_group_of_ones_own_needs_no_one_else() {
        assert!(!needs_admin(&me(), 1000, 1000, Change::Group(27)));
        assert!(needs_admin(&me(), 1000, 1000, Change::Group(4)), "not one of mine");
        assert!(needs_admin(&me(), 0, 0, Change::Group(27)), "not my file");
        assert!(!needs_admin(&me(), 0, 27, Change::Group(27)), "no change at all");
    }

    #[test]
    fn only_root_gives_a_file_away() {
        assert!(needs_admin(&me(), 1000, 1000, Change::Owner(1001)));
        assert!(!needs_admin(&me(), 1000, 1000, Change::Owner(1000)));
        let root = Me { uid: 0, groups: vec![0] };
        assert!(!needs_admin(&root, 1000, 1000, Change::Owner(1001)));
    }

    /// A box with its dash asks nothing: only the bits set or cleared change, and the rest
    /// stay as each one had them — the special ones too.
    #[test]
    fn only_the_bits_asked_for_change() {
        let group_reads = Bits { set: 0o040, clear: 0 };
        assert_eq!(group_reads.apply(0o100700), 0o740);
        assert_eq!(group_reads.apply(0o600), 0o640);
        assert_eq!(Bits { set: 0, clear: 0o111 }.apply(0o4755), 0o4644);
        assert_eq!(Bits::default().apply(0o2770), 0o2770);
        assert!(Bits::default().is_empty() && ForContents::default().is_empty());
        assert!(
            !ForContents { files: Bits { set: 0, clear: 0o001 }, ..ForContents::default() }
                .is_empty()
        );
    }

    /// What the old dialog's every box asked: the whole mode, and nothing left as it was.
    fn exactly(mode: u32) -> Bits {
        Bits { set: mode, clear: 0o777 & !mode }
    }

    fn mode_of(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o7777
    }

    fn apply(root: &Path, modes: ForContents) -> Walk {
        let walk = Walk::default();
        apply_to_contents(root, modes, &walk, &gio::Cancellable::new());
        assert!(walk.done.load(Ordering::Acquire));
        walk
    }

    /// A tree deeper than recursion could go on a small stack has every folder and the
    /// file at its bottom changed — the folders closed after their contents.
    #[test]
    fn a_tree_of_any_depth_is_walked() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let root = tmp.path().to_path_buf();
        let modes = ForContents { folders: exactly(0o300), files: exactly(0o600) };
        let (changed, failed) = deep::on_a_small_stack(move || {
            let walk = apply(&root, modes);
            (walk.changed.into_inner(), walk.failed.into_inner())
        });
        // Opened again for the look, deepest first, as they were closed after their contents.
        let mut folder = top.clone();
        let mut folders = vec![folder.clone()];
        for _ in 1..deep::DEPTH {
            folder.push("a");
            folders.push(folder.clone());
        }
        for folder in folders.iter() {
            fs::set_permissions(folder, fs::Permissions::from_mode(0o700)).unwrap();
        }
        assert_eq!((changed, failed), (deep::DEPTH as u64 + 1, 0));
        assert_eq!(mode_of(&folder.join("leaf.txt")), 0o600);
    }

    #[test]
    fn folders_and_files_get_their_own_permissions_and_links_none() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir_all(root.join("sub/deeper")).unwrap();
        fs::write(root.join("a"), b"").unwrap();
        fs::write(root.join("sub/deeper/b"), b"").unwrap();
        fs::write(root.join("target"), b"").unwrap();
        fs::set_permissions(root.join("target"), fs::Permissions::from_mode(0o600)).unwrap();
        std::os::unix::fs::symlink(root.join("target"), root.join("sub/link")).unwrap();
        let before = mode_of(root);

        let walk = apply(root, ForContents { folders: exactly(0o750), files: exactly(0o640) });

        assert_eq!(mode_of(root), before, "the folder itself is not its contents");
        assert_eq!(mode_of(&root.join("sub")), 0o750);
        assert_eq!(mode_of(&root.join("sub/deeper")), 0o750);
        assert_eq!(mode_of(&root.join("a")), 0o640);
        assert_eq!(mode_of(&root.join("sub/deeper/b")), 0o640);
        assert_eq!(mode_of(&root.join("target")), 0o640, "changed as a file of the folder");
        // a, sub, deeper, b, target: the link is not one of them.
        assert_eq!(walk.changed.load(Ordering::Relaxed), 5);
        assert_eq!(walk.failed.load(Ordering::Relaxed), 0);
    }

    /// A folder that is to be closed to its owner is walked first and closed after, or its
    /// contents would be out of reach.
    #[test]
    fn a_folder_closed_to_its_owner_is_closed_last() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir(tmp.path().join("sub")).unwrap();
        fs::write(tmp.path().join("sub/a"), b"").unwrap();

        let walk =
            apply(tmp.path(), ForContents { folders: exactly(0o300), files: exactly(0o600) });
        let sub = tmp.path().join("sub");
        let closed = mode_of(&sub);
        fs::set_permissions(&sub, fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(closed, 0o300);
        assert_eq!(mode_of(&sub.join("a")), 0o600);
        assert_eq!(walk.failed.load(Ordering::Relaxed), 0);
    }

    /// What is in a folder that may be listed and not entered was passed over, and the walk said
    /// that all had gone well.
    #[test]
    fn what_may_not_be_looked_at_is_a_failure() {
        let tmp = tempfile::TempDir::new().unwrap();
        let listed = tmp.path().join("listed");
        fs::create_dir(&listed).unwrap();
        fs::write(listed.join("a.txt"), b"").unwrap();
        fs::set_permissions(&listed, fs::Permissions::from_mode(0o444)).unwrap();
        let as_root = fs::metadata(listed.join("a.txt")).is_ok();
        let walk = apply(&listed, ForContents { files: exactly(0o600), folders: exactly(0o700) });
        fs::set_permissions(&listed, fs::Permissions::from_mode(0o755)).unwrap();
        if !as_root {
            assert_eq!(walk.failed.load(Ordering::Relaxed), 1);
        }
    }

    #[test]
    fn a_cancelled_walk_changes_nothing_and_reports_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::write(tmp.path().join("a"), b"").unwrap();
        fs::set_permissions(tmp.path().join("a"), fs::Permissions::from_mode(0o600)).unwrap();
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        let walk = Walk::default();
        apply_to_contents(
            tmp.path(),
            ForContents { folders: exactly(0o700), files: exactly(0o644) },
            &walk,
            &cancellable,
        );
        assert!(walk.done.load(Ordering::Acquire));
        assert_eq!(mode_of(&tmp.path().join("a")), 0o600);
        assert_eq!(walk.failed.load(Ordering::Relaxed), 0);
    }

    /// A program keeps its running when the box for it keeps its dash, and what already
    /// had what was asked is not counted as changed.
    #[test]
    fn a_box_left_with_its_dash_leaves_each_ones_bit_as_it_was() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = tmp.path();
        fs::create_dir(root.join("inner")).unwrap();
        for (name, mode) in
            [("run.sh", 0o700), ("f", 0o600), ("already", 0o640), ("inner/g", 0o600)]
        {
            fs::write(root.join(name), b"").unwrap();
            fs::set_permissions(root.join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        fs::set_permissions(root.join("inner"), fs::Permissions::from_mode(0o700)).unwrap();

        let walk = apply(
            root,
            ForContents {
                folders: Bits { set: 0o050, clear: 0 },
                files: Bits { set: 0o040, clear: 0 },
            },
        );

        assert_eq!(mode_of(&root.join("run.sh")), 0o740, "the program stopped running");
        assert_eq!(mode_of(&root.join("f")), 0o640);
        assert_eq!(mode_of(&root.join("already")), 0o640);
        assert_eq!(mode_of(&root.join("inner")), 0o750);
        assert_eq!(mode_of(&root.join("inner/g")), 0o640);
        assert_eq!(
            walk.changed.load(Ordering::Relaxed),
            4,
            "what had it already counted as changed"
        );

        // Running taken from every file, and nothing else touched.
        let walk = apply(
            root,
            ForContents { files: Bits { set: 0, clear: 0o111 }, ..ForContents::default() },
        );
        assert_eq!(mode_of(&root.join("run.sh")), 0o640);
        assert_eq!(mode_of(&root.join("inner")), 0o750, "a folder kept its entry");
        assert_eq!(walk.changed.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn the_system_knows_root_and_this_user() {
        let users = all_users();
        assert!(users.iter().any(|(uid, name)| *uid == 0 && name == "root"));
        assert!(users.iter().any(|(uid, _)| *uid == Me::now().uid));
        assert!(all_groups().iter().any(|(gid, _)| *gid == 0));
        assert!(users.windows(2).all(|pair| pair[0].1 <= pair[1].1), "not by name");
    }

    /// Two properties windows read the users and the groups at once, each on a thread of
    /// Gio's: each walk must see the whole database, not what the other left of it.
    #[test]
    fn walks_over_the_users_at_once_each_see_them_all() {
        let (users, groups) = (all_users(), all_groups());
        let walks: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    (0..20).map(|_| (all_users(), all_groups())).collect::<Vec<_>>()
                })
            })
            .collect();
        for walk in walks {
            for (seen_users, seen_groups) in walk.join().unwrap() {
                assert_eq!(seen_users, users);
                assert_eq!(seen_groups, groups);
            }
        }
    }

    /// A copy as `cp` makes one, a move as `mv` does, and from a place that keeps no
    /// permissions what a new file or folder gets.
    #[test]
    fn a_copy_takes_the_permissions_cp_gives_and_a_move_those_mv_keeps() {
        let copy = |source, umask| carried(Some(source), 0o666, Carry::Copy, true, umask);
        assert_eq!(copy(0o644, 0o022), 0o644);
        assert_eq!(copy(0o664, 0o022), 0o644, "the umask takes what it takes");
        assert_eq!(copy(0o644, 0o077), 0o600, "a private umask makes a private copy");
        assert_eq!(copy(0o4755, 0o002), 0o755, "no set-user-id on a copy");
        assert_eq!(copy(0o2775, 0o002), 0o775, "nor set-group-id");
        assert_eq!(copy(0o1777, 0o002), 0o775, "nor sticky");

        let moved =
            |source, same_owner| carried(Some(source), 0o666, Carry::Move, same_owner, 0o077);
        assert_eq!(moved(0o664, true), 0o664, "a move keeps the permissions whatever the umask");
        assert_eq!(moved(0o4755, true), 0o4755);
        assert_eq!(moved(0o4755, false), 0o755, "the special bits go with the owner");
        assert_eq!(moved(0o1777, false), 0o777);

        for carry in [Carry::Copy, Carry::Move] {
            assert_eq!(carried(None, 0o666, carry, true, 0o002), 0o664);
            assert_eq!(carried(None, 0o777, carry, true, 0o022), 0o755);
        }
    }

    #[test]
    fn the_umask_is_read_off_the_status_line() {
        assert_eq!(umask_in("Name:\tgrustyfm\nUmask:\t0027\nState:\tR\n"), Some(0o027));
        assert_eq!(umask_in("Name:\tgrustyfm\n"), None);
        assert_eq!(umask_in("Umask:\t9\n"), None);
        assert!(umask() & !0o777 == 0);
    }

    #[test]
    fn a_change_is_the_attribute_that_makes_it() {
        assert_eq!(Change::Mode(0o100644).attribute(), ("unix::mode", 0o644));
        assert_eq!(Change::Owner(1001).attribute(), ("unix::uid", 1001));
        assert_eq!(Change::Group(27).attribute(), ("unix::gid", 27));
    }
}
