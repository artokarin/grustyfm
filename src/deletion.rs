// SPDX-License-Identifier: GPL-3.0-or-later

//! Deleting for good, as an operation: one walk of what goes, then each entry in turn — a
//! folder after what is in it — counted, paused and cancelled as a copy is.
//!
//! [`crate::gfile::delete_tree`] deletes as it walks, which leaves nothing to count
//! against: a deletion of a tree on a server took minutes with nothing on screen, on the
//! shared pool, and nothing could stop it. Here the walk comes first — a round trip or two a
//! folder, whatever it holds — and the deletion then goes down the list, on the operation's
//! thread of its own ([`crate::operations`]).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use crate::copy_manager::Pace;
use crate::gfile;
use crate::progress_dialog::MultiFileProgressReporter;
use tr::tr;

/// One step of a permanent deletion.
enum Step {
    /// A file, a link or an emptied folder, deleted where it is.
    Entry(PathBuf),
    /// An item of the wastebasket, deleted whole through gvfs.
    Item(crate::trash::Item),
}

/// How a permanent deletion went.
#[derive(Debug, Default)]
pub struct Deleted {
    /// The items asked for that are gone, with everything that was under them.
    pub gone: Vec<PathBuf>,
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
pub fn delete(items: &[PathBuf], progress: &MultiFileProgressReporter) -> Deleted {
    let mut outcome = Deleted::default();
    // Each step with the item it is part of, by position.
    let mut plan: Vec<(usize, Step)> = Vec::new();
    let mut ended: HashSet<usize> = HashSet::new();
    // What the wastebasket holds, asked of gvfsd-trash once, if anything is from there.
    let in_wastebasket = items
        .iter()
        .any(|item| crate::trash::is_item(item))
        .then(|| crate::trash::Contents::read(&progress.cancellable));

    let mut picked = gfile::Picked::new(items.iter().map(PathBuf::as_path));
    for (index, item) in items.iter().enumerate() {
        if let Some(listed) = &in_wastebasket
            && crate::trash::is_item(item)
        {
            match listed.as_ref().map(|listed| listed.at(item)) {
                Ok(Some(found)) => plan.push((index, Step::Item(found.clone()))),
                Ok(None) => outcome
                    .failures
                    .push((item.clone(), tr!("It is not in the wastebasket any more"))),
                Err(error) => outcome.failures.push((item.clone(), error.to_string())),
            }
            continue;
        }
        let mut entries = Vec::new();
        match walk(item, &mut picked, &mut entries, progress) {
            Ok(()) => plan.extend(entries.into_iter().map(|entry| (index, Step::Entry(entry)))),
            Err(_) if progress.is_cancelled() => {
                outcome.cancelled = true;
                return outcome;
            }
            Err(error) => {
                ended.insert(index);
                outcome.failures.push((item.clone(), error.to_string()));
            }
        }
    }
    outcome.total = plan.len() as u64;
    progress.set_total(0, outcome.total);

    let mut touched: HashSet<usize> = HashSet::new();
    let mut pace = test_pace().map(Pace::new);
    // Whatever way the loop ends, gvfsd-trash is told to look again once it has.
    let _settle = in_wastebasket.is_some().then_some(crate::trash::Settle);
    for (index, step) in &plan {
        if ended.contains(index) {
            continue;
        }
        if progress.checkpoint() {
            outcome.cancelled = true;
            break;
        }
        let (entry, deleted) = match step {
            Step::Entry(entry) => (entry, gfile::delete(entry, &progress.cancellable)),
            Step::Item(item) => (&item.path, crate::trash::delete(item, &progress.cancellable)),
        };
        match deleted {
            Ok(()) => {
                outcome.done += 1;
                progress.complete_current_file();
                if *entry == items[*index] {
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
                outcome.failures.push((items[*index].clone(), error.to_string()));
            }
        }
        if let Some(pace) = pace.as_mut()
            && !pace.wait(1, &|| progress.checkpoint())
        {
            outcome.cancelled = true;
            break;
        }
    }
    let in_part = items.iter().enumerate().filter(|(index, _)| touched.contains(index));
    outcome.in_part = in_part.map(|(_, item)| item.clone()).collect();
    outcome
}

/// Puts `path` and everything under it into `entries`, each folder after its contents
/// ([`gfile::contents_first`]), the pause and the cancellation looked at before each.
/// Links are not followed: a link goes as a link, wherever it leads.
fn walk(
    path: &Path,
    picked: &mut gfile::Picked,
    entries: &mut Vec<PathBuf>,
    progress: &MultiFileProgressReporter,
) -> std::io::Result<()> {
    let cancellable = &progress.cancellable;
    let kind = picked.query(path, cancellable)?.kind;
    entries
        .extend(gfile::contents_first(path, Some(kind), cancellable, || !progress.checkpoint())?);
    Ok(())
}

/// The environment variable that holds deletions to so many entries a second — for the GUI
/// tests, and nothing else sets it: a deletion paused in a test has to be still going when
/// the pause arrives, and a thousand files here go in hundredths of a second.
const TEST_PACE_VARIABLE: &str = "GRUSTYFM_TEST_DELETES_PER_SECOND";

/// The pace the tests ask for, in entries a second; `None` everywhere else.
fn test_pace() -> Option<u64> {
    static PACE: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    *PACE.get_or_init(|| {
        crate::utils::test_hook(TEST_PACE_VARIABLE)
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|per_second| *per_second > 0)
    })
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

        let deleted = delete(&[tree.clone(), lone.clone()], &progress);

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

        let deleted = delete(std::slice::from_ref(&doomed), &MultiFileProgressReporter::new());

        assert_eq!(deleted.gone, vec![doomed.clone()]);
        assert!(!doomed.exists());
        assert!(kept.join("inner").join("c.txt").exists(), "the deletion went through the link");
    }

    #[test]
    fn a_cancelled_deletion_touches_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let tree = tree(dir.path());
        let progress = MultiFileProgressReporter::new();
        progress.cancel();

        let deleted = delete(std::slice::from_ref(&tree), &progress);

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

        let deleted = delete(&[tree.clone(), lone.clone()], &MultiFileProgressReporter::new());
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

        let deleted = delete(&[tree.clone(), lone.clone()], &MultiFileProgressReporter::new());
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
