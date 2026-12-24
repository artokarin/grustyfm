// SPDX-License-Identifier: GPL-3.0-or-later

//! Deleting as an operation, counted, paused and cancelled as a copy is: into the
//! wastebasket, an item at a time ([`to_wastebasket`]), or for good ([`delete`]) — one walk of
//! what goes, then each entry in turn, a folder after what is in it.
//!
//! [`crate::within::delete_tree`] is one call, which leaves nothing to count against: a deletion
//! of a tree on a server took minutes with nothing on screen, on the shared pool, and nothing
//! could stop it. Here the walk comes first — a round trip or two a folder, whatever it holds —
//! and the deletion then goes down the list, on the operation's thread of its own
//! ([`crate::operations`]). Between the two minutes may pass, and a link put in a folder's place
//! meanwhile leads it nowhere ([`crate::within`]).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::gfile::{self, Thing};
use crate::progress_dialog::{MultiFileProgressReporter, Steps};
use crate::within::{self, Within};
use tr::tr;

/// One thing to be deleted, as the user was asked about it.
#[derive(Debug, Clone)]
pub struct Item {
    pub path: PathBuf,
    pub asked: Asked,
}

/// What the question about a deletion was about. By its path alone, a folder that had come to stand
/// in the place of a file while the question was open went whole for that file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Asked {
    /// What was at the path when the question came up.
    About(Thing),
    /// A copy that an undo takes away, looked at to its last file, and what it was like
    /// ([`crate::fingerprint`]).
    Copy(u64),
    /// Nothing that could be told: it could not be looked at, and why. It stays.
    Unseen(String),
}

impl Item {
    /// What there is at `path` now, or why it stays: something else than was asked about.
    fn look(
        &self,
        picked: &mut gfile::Picked,
        cancellable: &gio::Cancellable,
    ) -> std::io::Result<Thing> {
        if let Asked::Unseen(why) = &self.asked {
            return Err(std::io::Error::other(why.clone()));
        }
        let now = picked.query(&self.path, cancellable)?;
        match &self.asked {
            Asked::About(seen) if !now.is(seen) => Err(within::another_here()),
            _ => Ok(now.thing()),
        }
    }
}

/// What the user is being asked about, looked at as the question comes up. Each path comes with
/// whether the panel shows a folder there, or a link to one: a panel on a server may be showing what
/// is long gone, and it is what it shows that is asked about. Blocking.
pub fn look_as_asked(shown: &[(PathBuf, bool)], cancellable: &gio::Cancellable) -> Vec<Asked> {
    use gfile::Kind;
    let mut picked = gfile::Picked::new(shown.iter().map(|(path, _)| path.as_path()));
    let look = |(path, as_folder): &(PathBuf, bool)| match picked.query(path, cancellable) {
        Ok(info) if matches!((info.kind, as_folder), (Kind::Dir, false) | (Kind::File, true)) => {
            Asked::Unseen(within::another_here().to_string())
        }
        Ok(info) => Asked::About(info.thing()),
        Err(error) => Asked::Unseen(error.to_string()),
    };
    shown.iter().map(look).collect()
}

/// The things at `paths`, asked about as they are now.
#[cfg(test)]
pub fn asked_about(paths: &[PathBuf]) -> Vec<Item> {
    let shown: Vec<_> = paths.iter().map(|path| (path.clone(), path.is_dir())).collect();
    let asked = look_as_asked(&shown, &gfile::never());
    shown.into_iter().zip(asked).map(|((path, _), asked)| Item { path, asked }).collect()
}

/// One step of a permanent deletion.
enum Step {
    /// A file, a link or an emptied folder, deleted where it is, if it is what the walk saw there.
    Entry(PathBuf, Thing),
    /// An item of the wastebasket, deleted whole through gvfs.
    Item(crate::trash::Item),
}

/// How a deletion went.
#[derive(Debug, Default)]
pub struct Deleted {
    /// The items asked for that are gone, with everything that was under them.
    pub gone: Vec<PathBuf>,
    /// The items there is no wastebasket for: there still, and to be asked about. None from a
    /// deletion for good.
    pub refused: Vec<PathBuf>,
    /// The items that are there still, though something that was under them is gone: a folder
    /// the deletion was stopped in, or one with something in it that would not go. Gone for
    /// good all the same, and so the journal's to keep.
    pub in_part: Vec<PathBuf>,
    /// The items that are not, each with the first thing in it that would not go — or
    /// would not be read: an item whose walk failed is left as it was.
    pub failures: Vec<(PathBuf, String)>,
    /// Stopped by the user before the end: what is in neither list was not reached, or not
    /// all of it.
    pub cancelled: bool,
    /// Entries deleted, and how many the walk found: what the operations' list counted.
    pub done: u64,
    pub total: u64,
}

/// Puts `items` into the wastebasket, each whole: `g_file_trash`, an item a step, the pause
/// and the cancellation looked at before each. Blocking: on the operation's thread of its own.
///
/// An item the wastebasket refuses for want of one where it is — GIO's own word for it: a
/// system mount such as `/dev/shm`, a mount marked `x-gvfs-notrash`, a disk where no trash
/// folder can be made — is told from one it refuses for something about the item.
///
/// What is not the thing the user was asked about stays, and is named: here and in [`delete`].
pub fn to_wastebasket(items: &[Item], progress: &MultiFileProgressReporter) -> Deleted {
    let mut outcome = Deleted { total: items.len() as u64, ..Deleted::default() };
    let mut steps = Steps::new(progress, items.len());
    let mut picked = gfile::Picked::new(items.iter().map(|item| item.path.as_path()));
    for item in items {
        if !steps.go_on() {
            outcome.cancelled = true;
            break;
        }
        let cancellable = &progress.cancellable;
        let trashed =
            item.look(&mut picked, cancellable).and_then(|_| gfile::trash(&item.path, cancellable));
        let item = &item.path;
        match trashed {
            Ok(()) => {
                tracing::info!(path = %item.display(), "Moved to the wastebasket");
                outcome.done += 1;
                steps.done();
                outcome.gone.push(item.clone());
            }
            Err(_) if progress.is_cancelled() => {
                outcome.cancelled = true;
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => {
                outcome.refused.push(item.clone());
            }
            Err(error) => {
                tracing::error!(path = %item.display(), %error, "Not moved to the wastebasket");
                outcome.failures.push((item.clone(), error.to_string()));
            }
        }
    }
    outcome
}

/// Deletes `items` for good, each with everything under it: first a walk of all of them —
/// "Preparing..." in the operations' list — then each entry, a file or a link as it is,
/// never followed, and a folder once what is in it has gone.
///
/// An item whose walk fails, a folder inside it that cannot be read, is not touched at all,
/// and is named: deleting what could be read of it would leave the rest with no sign that
/// it was ever half-deleted. The first entry of an item that will not go ends that item, as
/// `delete_tree` ended it — the folders above could not go either — and the next item goes
/// on. An item of the wastebasket is one step, deleted whole through gvfs with its
/// `.trashinfo` ([`crate::trash::delete`]): counted by the item, not by what is in it.
///
/// The pause and the cancellation are looked at between entries (`progress.checkpoint()`),
/// and the cancellation reaches the call in flight through `progress.cancellable`: a server
/// that stopped answering is interrupted too.
///
/// Each entry goes only while it is what the walk saw, and the walk begins only at what the user
/// was asked about. A copy that an undo takes away was asked about to its last file, so it is
/// looked at once more **after** the walk: what the walk saw is then what the copy made, and of
/// that only what nobody has written to since goes.
pub fn delete(items: &[Item], progress: &MultiFileProgressReporter) -> Deleted {
    let mut outcome = Deleted::default();
    // Each step with the item it is part of, by position.
    let mut plan: Vec<(usize, Step)> = Vec::new();
    let mut ended: HashSet<usize> = HashSet::new();
    // What the wastebasket holds, asked of gvfsd-trash once, if anything is from there.
    let in_wastebasket = items
        .iter()
        .any(|item| crate::trash::is_item(&item.path))
        .then(|| crate::trash::Contents::read(&progress.cancellable));

    let mut picked = gfile::Picked::new(items.iter().map(|item| item.path.as_path()));
    // The folders the items are in, as they were when the walk began.
    let mut around = Around::default();
    for (index, item) in items.iter().enumerate() {
        let path = &item.path;
        if let Some(listed) = &in_wastebasket
            && crate::trash::is_item(path)
        {
            let found = match listed {
                Ok(listed) => match listed.at(path) {
                    Some(found) => item.look(&mut picked, &progress.cancellable).map(|_| found),
                    None => {
                        Err(std::io::Error::other(tr!("It is not in the wastebasket any more")))
                    }
                },
                Err(error) => Err(std::io::Error::other(error.to_string())),
            };
            match found {
                Ok(found) => plan.push((index, Step::Item(found.clone()))),
                Err(error) => outcome.failures.push((path.clone(), error.to_string())),
            }
            continue;
        }
        let walked =
            around.of(path, &progress.cancellable).and_then(|_| walk(item, &mut picked, progress));
        match walked {
            Ok(entries) => plan
                .extend(entries.into_iter().map(|(entry, seen)| (index, Step::Entry(entry, seen)))),
            Err(_) if progress.is_cancelled() => {
                outcome.cancelled = true;
                return outcome;
            }
            Err(error) => {
                ended.insert(index);
                outcome.failures.push((path.clone(), error.to_string()));
            }
        }
    }
    outcome.total = plan.len() as u64;
    let mut steps = Steps::new(progress, plan.len());

    let mut touched: HashSet<usize> = HashSet::new();
    // Whatever way the loop ends, gvfsd-trash is told to look again once it has.
    let _settle: Option<crate::trash::Settle> =
        in_wastebasket.is_some().then(|| crate::trash::Settle(progress.patience.over()));
    for (index, step) in &plan {
        if ended.contains(index) {
            continue;
        }
        if !steps.go_on() {
            outcome.cancelled = true;
            break;
        }
        let Item { path: item, asked } = &items[*index];
        let (entry, deleted) = match step {
            Step::Entry(entry, seen) => {
                let (seen, as_it_was) = (*seen, matches!(asked, Asked::Copy(_)));
                let is_it = move |now: &gfile::Info| {
                    if as_it_was { now.is_unchanged(&seen) } else { now.is(&seen) }
                };
                let deleted = around
                    .of(item, &progress.cancellable)
                    .and_then(|around| around.delete(entry, is_it, &progress.cancellable));
                (entry, deleted)
            }
            Step::Item(found) => (&found.path, crate::trash::delete(found, &progress.cancellable)),
        };
        match deleted {
            Ok(()) => {
                outcome.done += 1;
                steps.done();
                if entry == item {
                    tracing::info!(path = %entry.display(), "Deleted permanently");
                    outcome.gone.push(entry.clone());
                    touched.remove(index);
                } else {
                    touched.insert(*index);
                }
            }
            Err(_) if progress.is_cancelled() => {
                outcome.cancelled = true;
                break;
            }
            Err(error) => {
                tracing::error!(path = %entry.display(), %error, "Failed to delete");
                ended.insert(*index);
                outcome.failures.push((item.clone(), error.to_string()));
            }
        }
    }
    let in_part = items.iter().enumerate().filter(|(index, _)| touched.contains(index));
    outcome.in_part = in_part.map(|(_, item)| item.path.clone()).collect();
    outcome
}

/// The folders the items are in, each noted the first time it is asked for. One at a time is
/// open: a search's results are in thousands of them.
#[derive(Default)]
struct Around<'a> {
    known: HashMap<&'a Path, Within>,
    open: Option<&'a Path>,
}

impl<'a> Around<'a> {
    /// What is around `item`.
    fn of(
        &mut self,
        item: &'a Path,
        cancellable: &gio::Cancellable,
    ) -> std::io::Result<&mut Within> {
        use std::collections::hash_map::Entry;
        // Of `/` alone there is none, and that is refused.
        let folder = item.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        if self.open != Some(folder)
            && let Some(before) = self.open.replace(folder)
            && let Some(before) = self.known.get_mut(before)
        {
            before.close();
        }
        match self.known.entry(folder) {
            Entry::Occupied(known) => Ok(known.into_mut()),
            Entry::Vacant(new) => {
                Ok(new.insert(Within::to_delete_in(folder, cancellable)?.by_listings()))
            }
        }
    }
}

/// `item` and everything under it, each folder after its contents ([`gfile::contents_first`]), the
/// pause and the cancellation looked at before each. Links are not followed: a link goes as a
/// link, wherever it leads.
fn walk(
    item: &Item,
    picked: &mut gfile::Picked,
    progress: &MultiFileProgressReporter,
) -> std::io::Result<Vec<(PathBuf, Thing)>> {
    let cancellable = &progress.cancellable;
    let seen = item.look(picked, cancellable)?;
    let go_on = || !progress.checkpoint();
    let entries = gfile::contents_first(&item.path, Some(seen), cancellable, go_on)?;
    if let Asked::Copy(made) = item.asked
        && crate::fingerprint::of(&item.path, cancellable)?.value != made
    {
        return Err(std::io::Error::other(tr!("It has been changed since it was copied")));
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A folder `tree` of two files and a folder holding a third — five entries with itself.
    fn tree(parent: &Path) -> PathBuf {
        let tree = parent.join("tree");
        std::fs::create_dir_all(tree.join("inner")).unwrap();
        std::fs::write(tree.join("a.txt"), b"a").unwrap();
        std::fs::write(tree.join("b.txt"), b"b").unwrap();
        std::fs::write(tree.join("inner").join("c.txt"), b"c").unwrap();
        tree
    }

    #[test]
    fn a_tree_goes_whole_and_every_entry_is_counted() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let lone = dir.path().join("lone.txt");
        std::fs::write(&lone, b"x").unwrap();
        let progress = MultiFileProgressReporter::new();

        let deleted = delete(&asked_about(&[tree.clone(), lone.clone()]), &progress);

        assert!(!tree.exists() && !lone.exists());
        assert_eq!(deleted.gone, vec![tree, lone]);
        assert!(deleted.failures.is_empty() && !deleted.cancelled && deleted.in_part.is_empty());
        assert_eq!((deleted.done, deleted.total), (6, 6));
        assert_eq!(progress.file_count.load(std::sync::atomic::Ordering::Relaxed), 6);
        assert_eq!(progress.files_done.load(std::sync::atomic::Ordering::Relaxed), 6);
    }

    #[test]
    fn a_link_goes_as_a_link_and_what_it_leads_to_stays() {
        let dir = tempfile::tempdir().unwrap();
        let kept = tree(dir.path());
        let doomed = dir.path().join("doomed");
        std::fs::create_dir(&doomed).unwrap();
        std::os::unix::fs::symlink(&kept, doomed.join("link")).unwrap();

        let deleted =
            delete(&asked_about(std::slice::from_ref(&doomed)), &MultiFileProgressReporter::new());

        assert_eq!(deleted.gone, vec![doomed.clone()]);
        assert!(!doomed.exists());
        assert!(kept.join("inner").join("c.txt").exists(), "the deletion went through the link");
    }

    /// Runs test `name` in a process of its own, whose home — and so whose wastebasket — is
    /// `home`: GLib asks once where they are, and the developer's own is not for tests.
    fn with_a_home_of_its_own(name: &str, home: &Path) {
        let run = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("deletion::tests::{name}"), "--ignored", "--nocapture"])
            .env("HOME", home)
            .env("XDG_DATA_HOME", home.join(".local/share"))
            .env("GRUSTYFM_TEST_ENTRIES_PER_SECOND", "50")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&run.stdout);
        assert!(run.status.success() && said.contains("1 passed"), "{said}");
    }

    /// The disk's clock goes by ticks: two things made within one are not told apart.
    fn tick() {
        std::thread::sleep(std::time::Duration::from_millis(20));
    }

    #[test]
    fn what_came_in_the_place_of_what_was_asked_about_stays() {
        let home = tempfile::tempdir().unwrap();
        with_a_home_of_its_own("things_replaced_while_the_question_stands", home.path());
    }

    /// A question may stand open over somebody's lunch. A folder that had come in the place of a
    /// file asked about meanwhile went whole for it.
    #[test]
    #[ignore = "run by the test above, with a home of its own"]
    fn things_replaced_while_the_question_stands() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        for deletion in [to_wastebasket, delete] {
            let [folder_now, file_now, still] =
                ["folder now", "file now", "still"].map(|name| home.join(name));
            for file in [&folder_now, &file_now, &still] {
                std::fs::write(file, b"x").unwrap();
            }
            let asked = asked_about(&[folder_now.clone(), file_now.clone(), still.clone()]);
            tick();
            std::fs::remove_file(&folder_now).unwrap();
            tree(&folder_now);
            std::fs::remove_file(&file_now).unwrap();
            std::fs::write(&file_now, b"another").unwrap();
            // Written to while the question stood, it is what it was: a log grows.
            std::fs::write(&still, b"longer").unwrap();

            let ended = deletion(&asked, &MultiFileProgressReporter::new());

            assert_eq!(ended.gone, [still], "{ended:?}");
            let kept: Vec<_> = ended.failures.iter().map(|(path, _)| path.clone()).collect();
            assert_eq!(kept, [folder_now.clone(), file_now.clone()]);
            assert!(ended.in_part.is_empty());
            assert!(folder_now.join("tree/inner/c.txt").exists());
            assert_eq!(std::fs::read(&file_now).unwrap(), b"another");
            std::fs::remove_dir_all(folder_now).unwrap();
        }
    }

    /// A panel on a server may be showing what is long gone.
    #[test]
    fn what_is_not_what_the_panel_shows_is_not_asked_about() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let (file, link) = (tree.join("a.txt"), dir.path().join("link"));
        std::os::unix::fs::symlink(&tree, &link).unwrap();
        let shown = [(tree.clone(), true), (file.clone(), false), (link, true)];
        let asked = look_as_asked(&shown, &gfile::never());
        assert!(asked.iter().all(|asked| matches!(asked, Asked::About(_))), "{asked:?}");

        for (path, as_folder) in [(tree.clone(), false), (file, true), (tree.join("gone"), false)] {
            let asked = look_as_asked(&[(path.clone(), as_folder)], &gfile::never()).remove(0);
            assert!(matches!(asked, Asked::Unseen(_)), "{}", path.display());
            let ended = delete(&[Item { path, asked }], &MultiFileProgressReporter::new());
            assert!(ended.gone.is_empty() && ended.failures.len() == 1, "{ended:?}");
        }
        assert!(tree.join("a.txt").exists());
    }

    /// Of a copy that an undo takes away everything was looked at, and the question was about
    /// that: what has been written into it since is somebody's work.
    #[test]
    fn a_copy_written_to_since_it_was_looked_at_stays() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let print = crate::fingerprint::of(&tree, &gfile::never()).unwrap().value;
        let copy = [Item { path: tree.clone(), asked: Asked::Copy(print) }];
        std::fs::write(tree.join("inner/mine.txt"), b"mine").unwrap();

        let ended = delete(&copy, &MultiFileProgressReporter::new());
        assert_eq!((ended.gone.len(), ended.failures.len()), (0, 1), "{ended:?}");
        assert!(tree.join("a.txt").exists() && tree.join("inner/mine.txt").exists());

        std::fs::remove_file(tree.join("inner/mine.txt")).unwrap();
        let ended = delete(&copy, &MultiFileProgressReporter::new());
        assert_eq!(ended.gone, [tree], "{ended:?}");
    }

    #[test]
    fn a_link_put_in_a_folders_place_meanwhile_leads_the_deletion_nowhere() {
        let home = tempfile::tempdir().unwrap();
        with_a_home_of_its_own("a_folder_replaced_while_its_neighbours_go", home.path());
    }

    /// Minutes pass between the walk and the last entry of a big folder. A folder in it replaced
    /// by a link meanwhile led the deletion to what the link leads to — in an administrator's
    /// place as root.
    #[test]
    #[ignore = "run by the test above, slowed down"]
    fn a_folder_replaced_while_its_neighbours_go() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let (uploads, etc) = (home.join("uploads"), home.join("etc"));
        for folder in [&uploads.join("zz"), &etc] {
            std::fs::create_dir_all(folder).unwrap();
            std::fs::write(folder.join("shadow"), b"x").unwrap();
        }
        for n in 0..20 {
            std::fs::write(uploads.join(format!("f{n:02}")), b"x").unwrap();
        }
        let while_it_goes = |asked: Item, meanwhile: &(dyn Fn() + Sync)| {
            let progress = MultiFileProgressReporter::new();
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    while progress.files_done.load(std::sync::atomic::Ordering::Relaxed) < 2 {
                        std::thread::sleep(std::time::Duration::from_millis(1));
                    }
                    meanwhile();
                });
                delete(&[asked], &progress)
            })
        };
        let in_part = |deleted: Deleted, item: &Path| {
            assert!(deleted.gone.is_empty(), "{deleted:?}");
            assert_eq!(deleted.in_part, [item]);
            assert_eq!(deleted.failures.len(), 1, "{deleted:?}");
        };
        let asked = asked_about(std::slice::from_ref(&uploads)).remove(0);
        let deleted = while_it_goes(asked, &|| {
            std::fs::rename(uploads.join("zz"), home.join("zz")).unwrap();
            std::os::unix::fs::symlink(&etc, uploads.join("zz")).unwrap();
        });
        assert!(etc.join("shadow").exists(), "the deletion went through the link");
        in_part(deleted, &uploads);
        assert!(uploads.join("zz").is_symlink());

        // A file somebody has put there meanwhile under the name of one that was to go; and, in
        // a copy being taken away, one written to.
        let saved = home.join("saved");
        let fill = || {
            std::fs::create_dir(&saved).unwrap();
            for n in 0..20 {
                std::fs::write(saved.join(format!("f{n:02}")), b"x").unwrap();
            }
            tick();
        };
        // The last file to go.
        let last = |saved: &Path| {
            let entries = gfile::contents_first(saved, None, &gfile::never(), || true).unwrap();
            entries[entries.len() - 2].0.clone()
        };
        fill();
        let asked = asked_about(std::slice::from_ref(&saved)).remove(0);
        let place = last(&saved);
        let deleted = while_it_goes(asked, &|| {
            std::fs::write(home.join("new"), b"new").unwrap();
            std::fs::rename(home.join("new"), &place).unwrap();
        });
        in_part(deleted, &saved);
        assert_eq!(std::fs::read(&place).unwrap(), b"new");

        std::fs::remove_dir_all(&saved).unwrap();
        fill();
        let print = crate::fingerprint::of(&saved, &gfile::never()).unwrap().value;
        let place = last(&saved);
        let copy = Item { path: saved.clone(), asked: Asked::Copy(print) };
        let deleted = while_it_goes(copy, &|| std::fs::write(&place, b"work").unwrap());
        in_part(deleted, &saved);
        assert_eq!(std::fs::read(&place).unwrap(), b"work");
    }

    #[test]
    fn what_goes_into_the_wastebasket_is_counted_and_stopped_halfway() {
        let home = tempfile::tempdir().unwrap();
        with_a_home_of_its_own("into_the_wastebasket_of_a_home_of_its_own", home.path());
    }

    /// Stopped, it has left what it did not reach where it was, and says what went: that is what
    /// the journal keeps, and Ctrl+Z puts back.
    #[test]
    #[ignore = "run by the test above, with a home of its own"]
    fn into_the_wastebasket_of_a_home_of_its_own() {
        let home = PathBuf::from(std::env::var("HOME").unwrap());
        let items: Vec<PathBuf> = (0..20).map(|n| home.join(format!("f{n:02}"))).collect();
        for item in &items {
            std::fs::write(item, b"x").unwrap();
        }
        let progress = MultiFileProgressReporter::new();
        let reached = {
            let progress = progress.clone();
            move || progress.files_done.load(std::sync::atomic::Ordering::Relaxed)
        };
        let stopper = std::thread::spawn({
            let progress = progress.clone();
            move || {
                while reached() < 3 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                progress.cancel();
            }
        });
        let stopped = to_wastebasket(&asked_about(&items), &progress);
        stopper.join().unwrap();

        assert!(stopped.cancelled && stopped.failures.is_empty(), "{stopped:?}");
        assert!((3..20).contains(&stopped.gone.len()), "{stopped:?}");
        assert_eq!((stopped.done, stopped.total), (stopped.gone.len() as u64, 20));
        let (gone, left) = items.split_at(stopped.gone.len());
        assert_eq!(stopped.gone, gone);
        assert!(gone.iter().all(|item| !item.exists()) && left.iter().all(|item| item.exists()));
        let files = home.join(".local/share/Trash/files");
        assert_eq!(std::fs::read_dir(files).unwrap().count(), gone.len());

        // One that is not there is named, and the rest go.
        let rest = to_wastebasket(
            &asked_about(&[&gone[..1], left].concat()),
            &MultiFileProgressReporter::new(),
        );
        assert_eq!((rest.gone.as_slice(), rest.failures.len()), (left, 1));
        assert!(!rest.cancelled && rest.refused.is_empty());
    }

    /// GLib keeps system mounts out of the wastebasket, `/dev/shm` among them: what is there is
    /// asked about, not failed over.
    #[test]
    fn what_there_is_no_wastebasket_for_is_told_apart() {
        let Ok(dir) = tempfile::tempdir_in("/dev/shm") else { return };
        let lone = dir.path().join("lone.txt");
        std::fs::write(&lone, b"x").unwrap();
        let gone = dir.path().join("gone.txt");

        let ended = to_wastebasket(
            &asked_about(&[lone.clone(), gone.clone()]),
            &MultiFileProgressReporter::new(),
        );

        assert_eq!(ended.refused, vec![lone.clone()]);
        assert_eq!(ended.failures.iter().map(|(path, _)| path).collect::<Vec<_>>(), [&gone]);
        assert!(ended.gone.is_empty() && lone.exists());
    }

    #[test]
    fn a_cancelled_deletion_touches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let progress = MultiFileProgressReporter::new();
        progress.cancel();

        let deleted = delete(&asked_about(std::slice::from_ref(&tree)), &progress);

        assert!(deleted.cancelled);
        assert!(deleted.gone.is_empty() && deleted.failures.is_empty());
        assert!(deleted.in_part.is_empty());
        assert!(tree.join("inner").join("c.txt").exists());
    }

    /// Deleting what could be read of it would leave a half-deleted folder with no sign of
    /// it; `delete_tree` did.
    #[test]
    fn an_item_that_cannot_be_walked_is_left_whole_and_the_next_goes() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let shut = tree.join("inner");
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o000)).unwrap();
        let lone = dir.path().join("lone.txt");
        std::fs::write(&lone, b"x").unwrap();

        let deleted =
            delete(&asked_about(&[tree.clone(), lone.clone()]), &MultiFileProgressReporter::new());
        std::fs::set_permissions(&shut, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(deleted.gone, vec![lone]);
        assert_eq!(deleted.failures.len(), 1);
        assert_eq!(deleted.failures[0].0, tree);
        assert!(
            tree.join("a.txt").exists() && tree.join("b.txt").exists(),
            "part of the item went"
        );
    }

    #[test]
    fn what_will_not_go_names_its_item_and_the_others_go() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let held = tree.join("inner");
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o555)).unwrap();
        let lone = dir.path().join("lone.txt");
        std::fs::write(&lone, b"x").unwrap();

        let deleted =
            delete(&asked_about(&[tree.clone(), lone.clone()]), &MultiFileProgressReporter::new());
        std::fs::set_permissions(&held, std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(deleted.gone, vec![lone]);
        assert_eq!(deleted.failures.len(), 1);
        assert_eq!(deleted.failures[0].0, tree);
        assert!(held.join("c.txt").exists());
        assert!(!deleted.cancelled);
        // Two files of the item went before it came to that: it is gone in part.
        assert!(!tree.join("a.txt").exists() && !tree.join("b.txt").exists());
        assert_eq!(deleted.in_part, vec![tree]);
    }
}
