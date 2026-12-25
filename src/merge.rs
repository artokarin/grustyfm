// SPDX-License-Identifier: GPL-3.0-or-later

//! What a merge finds already in the folder it pours into, and what it does about it.
//!
//! "Merge" — a folder copied or moved onto a folder of its name — used to overwrite every
//! file of the same name inside without a word: an older copy of a project merged from a
//! stick into the newer one took its edits away, and nothing put them back. Now what is
//! there already is looked at first ([`look`]), for the question asked before the
//! operation, and the plan is settled by the answer ([`settle`]) on the operation's thread
//! just before the copy: what the answer keeps is taken out of the plan, and so is what
//! cannot be done at all — a folder where a file or a link is, a file where a folder is,
//! each with everything under it.
//!
//! A link in the way is never walked into. A folder of the merge meeting a link to a folder
//! used to pour into wherever that link led, far outside the folder merged into.
//!
//! The answer is about the files the question listed ([`Answer::about`]), as they were then,
//! and by the time the copy starts — it may have waited for its disk behind another one — the
//! folder may hold others. A file nobody was asked about is not written over, whatever the
//! answer: "Replace all", given to a list of ten files, used to replace an eleventh that
//! another move had just put there, its original gone already.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};

use tr::tr;

use crate::copy_plan::{CopyItem, CopyPlan};
use crate::errors::{FmResult, IoContext};
use crate::gfile::{self, Info, Kind, Modified};

/// What to do with a file a merge finds already where it puts one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ExistingFiles {
    /// Leave it as it is; the copy of it is not made.
    #[default]
    Keep,
    /// Replace it where the one copied is newer.
    ReplaceOlder,
    /// Replace it.
    Replace,
}

/// The answer to the question about the files already there: what to do with them, and
/// which files, as they were when it listed them, by their places at the destination.
#[derive(Clone, Debug, Default)]
pub struct Answer {
    pub policy: ExistingFiles,
    pub about: HashMap<PathBuf, Info>,
}

/// A file — or a link — already where the merge puts one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meeting {
    /// Where it is, at the destination.
    pub target: PathBuf,
    /// What is there.
    pub there: Info,
    /// Which of the two was changed later: `Greater` when the one being copied was. `None`
    /// where a backend keeps no times.
    pub newer: Option<Ordering>,
}

/// Why something cannot be put where a copy or a move puts it: one kind meeting another
/// under one name, inside a merge — or anything at all where nobody was asked about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Clash {
    /// A folder of the merge where a file is.
    FolderOntoFile,
    /// A folder of the merge where a link is.
    FolderOntoLink,
    /// A file, or a link, of the merge where a folder is.
    FileOntoFolder,
    /// Something turned up, after the question, in a place that was free when it was asked —
    /// another operation's, waiting for the same disk, or another program's. Nobody answered
    /// about it, so it is left as it is ([`crate::copy_manager::Places`]).
    Arrived,
    /// What is there is not what the question was about any more: the file was changed, or
    /// another is in its place. Left as it is for the same reason.
    Changed,
    /// The place was taken by an earlier item of the same copy, called this. The two names
    /// are one there: to a disk that does not tell the case of letters — FAT, exFAT, a
    /// Windows share — or altogether, as two files on Google Drive may have one title.
    OneName(String),
    /// It was copied, and what is there now is not that copy as it was left
    /// ([`crate::traces`]). An original it was made from stays.
    Gone,
}

impl Clash {
    /// Why an item — a folder, or a file or a link — cannot go over something of kind
    /// `there`, if it cannot: a folder goes over nothing but a folder, and nothing else goes
    /// over one.
    pub fn of_kinds(folder: bool, there: Kind) -> Option<Self> {
        match (folder, there) {
            (true, Kind::Dir) => None,
            (true, Kind::Symlink) => Some(Self::FolderOntoLink),
            (true, _) => Some(Self::FolderOntoFile),
            (false, Kind::Dir) => Some(Self::FileOntoFolder),
            (false, _) => None,
        }
    }
}

/// What cannot be done, and is left out with everything under it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mismatch {
    pub target: PathBuf,
    pub clash: Clash,
}

/// What [`look`] finds under the folders merged into.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    pub meetings: Vec<Meeting>,
    pub mismatches: Vec<Mismatch>,
    /// The folders of the merge that are there already, and are merged into in their turn.
    pub folders: Vec<PathBuf>,
}

/// A plan settled for what is already at the destination.
#[derive(Debug, Default)]
pub struct Settled {
    /// What is still to be done.
    pub plan: CopyPlan,
    /// The files to be written over, as they are there now, by their place.
    pub over: HashMap<PathBuf, Info>,
    /// The folders poured into, by their place: those merged into, and those of the merge
    /// that are there already.
    pub into: HashSet<PathBuf>,
    /// Files left as they were, by their place at the destination.
    pub kept: Vec<PathBuf>,
    /// What could not be done, by its place at the destination.
    pub mismatches: Vec<Mismatch>,
}

impl Settled {
    /// A plan with nothing at the destination to settle.
    pub fn unchanged(plan: CopyPlan) -> Self {
        Settled { plan, ..Settled::default() }
    }
}

/// Whether `target` lies inside one of `roots`. Not a root itself: that is the folder merged
/// into, which is there by definition.
fn inside(target: &Path, roots: &[PathBuf]) -> bool {
    roots.iter().any(|root| target != root && target.starts_with(root))
}

/// Which of two modification times is later, where both are known: by the seconds alone. A
/// place that keeps no more than those (sftp) would have the copy of every file older than
/// the file.
fn newer(copied: Option<Modified>, there: Option<Modified>) -> Option<Ordering> {
    Some(copied?.seconds.cmp(&there?.seconds))
}

/// Looks at the destination of every item of `plan` inside `roots`, the folders merged
/// into, without following a link: the files already there, and what cannot be done. What
/// lies under a mismatched folder is not looked at — it is left out with it.
///
/// One query per item: a round trip on a server — but for what would lie in a folder that is
/// not there, and so is not there either. Blocking.
pub fn look(
    plan: &CopyPlan,
    roots: &[PathBuf],
    cancellable: &gio::Cancellable,
) -> FmResult<Findings> {
    let mut findings = Findings::default();
    if roots.is_empty() {
        return Ok(findings);
    }
    let mut cut: Vec<&Path> = Vec::new();
    // The folder of the plan that is not there, and what the plan has under it comes next.
    let mut missing: Option<&Path> = None;
    for item in &plan.items {
        let target = item.target();
        if !inside(target, roots)
            || cut.iter().any(|folder| target.starts_with(folder))
            || missing.is_some_and(|folder| target.starts_with(folder))
        {
            continue;
        }
        let folder = matches!(item, CopyItem::Directory { .. });
        let there = match gfile::query(target, false, cancellable) {
            Ok(there) => there,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if folder {
                    missing = Some(target);
                }
                continue;
            }
            Err(error) => {
                return Err(error).io_ctx(|| {
                    tr!("Metadata of {}", crate::utils::format_path_for_display(target))
                });
            }
        };
        if let Some(clash) = Clash::of_kinds(folder, there.kind) {
            findings.mismatches.push(Mismatch { target: target.to_path_buf(), clash });
            if folder {
                cut.push(target);
            }
            continue;
        }
        match item {
            CopyItem::Directory { .. } => findings.folders.push(target.to_path_buf()),
            CopyItem::File { modified, .. } | CopyItem::Symlink { modified, .. } => {
                findings.meetings.push(Meeting {
                    target: target.to_path_buf(),
                    newer: newer(*modified, there.modified),
                    there,
                });
            }
        }
    }
    Ok(findings)
}

/// Whether `policy` has a file replaced that is `newer` than the one already there.
fn replaces(policy: ExistingFiles, newer: Option<Ordering>) -> bool {
    match policy {
        ExistingFiles::Keep => false,
        ExistingFiles::ReplaceOlder => newer == Some(Ordering::Greater),
        ExistingFiles::Replace => true,
    }
}

/// `plan` without what `answer` leaves as it is under `roots`, without what cannot be done
/// there, and without what would go over a file nobody was asked about. Blocking: [`look`]
/// asks the destination about every item.
pub fn settle(
    plan: CopyPlan,
    roots: &[PathBuf],
    answer: &Answer,
    cancellable: &gio::Cancellable,
) -> FmResult<Settled> {
    if roots.is_empty() {
        return Ok(Settled::unchanged(plan));
    }
    let findings = look(&plan, roots, cancellable)?;
    let mut settled = Settled {
        into: roots.iter().cloned().chain(findings.folders).collect(),
        mismatches: findings.mismatches,
        ..Settled::default()
    };
    // The folders that cannot be made there go with everything under them.
    let cut: Vec<PathBuf> =
        settled.mismatches.iter().map(|mismatch| mismatch.target.clone()).collect();
    let mut left = HashSet::new();
    for Meeting { target, there, newer } in findings.meetings {
        let unasked = match answer.about.get(&target) {
            // What is kept is kept whatever it is.
            _ if answer.policy == ExistingFiles::Keep => None,
            Some(seen) if there.still(seen) => None,
            Some(_) => Some(Clash::Changed),
            None => Some(Clash::Arrived),
        };
        if unasked.is_none() && replaces(answer.policy, newer) {
            settled.over.insert(target, there);
            continue;
        }
        left.insert(target.clone());
        match unasked {
            Some(clash) => settled.mismatches.push(Mismatch { target, clash }),
            None => settled.kept.push(target),
        }
    }

    settled.plan = plan;
    settled.plan.retain(|_, item| {
        let target = item.target();
        !left.contains(target) && !cut.iter().any(|place| target.starts_with(place))
    });
    Ok(settled)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::copy_plan::{SymlinkMode, build_copy_plan};
    use std::time::{Duration, SystemTime};

    fn write(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    /// Sets a file's modification time to `seconds` after the epoch.
    fn changed_at(path: &Path, seconds: u64) {
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)).unwrap();
    }

    /// What would lie in a folder that is not there is not there either, and is not asked about:
    /// a round trip apiece on a server. What comes after that folder is.
    #[test]
    fn nothing_is_asked_about_under_a_folder_that_is_not_there() {
        let asked = |files: usize| {
            let merge = Merge::new();
            for n in 0..files {
                write(&merge.source.join(format!("new/{n}")), "new");
            }
            write(&merge.source.join("newer.txt"), "new");
            write(&merge.dest.join("newer.txt"), "old");
            let plan = merge.plan();
            let (asked, found) = crate::gfile::asked::by(|| {
                look(&plan, std::slice::from_ref(&merge.dest), &crate::gfile::never()).unwrap()
            });
            assert_eq!(found.meetings.len(), 1);
            asked
        };
        assert_eq!((asked(5), asked(50)), (2, 2));
    }

    /// `source/tree` and `dest/tree`, and the plan of copying the first into `dest`.
    struct Merge {
        _tmp: tempfile::TempDir,
        source: PathBuf,
        dest: PathBuf,
    }

    impl Merge {
        fn new() -> Self {
            let tmp = tempfile::TempDir::new().unwrap();
            let source = tmp.path().join("source/tree");
            let dest = tmp.path().join("dest/tree");
            std::fs::create_dir_all(&source).unwrap();
            std::fs::create_dir_all(&dest).unwrap();
            Merge { _tmp: tmp, source, dest }
        }

        fn plan(&self) -> CopyPlan {
            build_copy_plan(
                std::slice::from_ref(&self.source),
                self.dest.parent().unwrap(),
                SymlinkMode::Preserve,
                &crate::gfile::never(),
            )
            .unwrap()
        }

        /// The answer `policy` about what is there now.
        fn answer(&self, policy: ExistingFiles) -> Answer {
            let found =
                look(&self.plan(), std::slice::from_ref(&self.dest), &crate::gfile::never())
                    .unwrap();
            let about = found.meetings.into_iter().map(|met| (met.target, met.there)).collect();
            Answer { policy, about }
        }

        fn settle(&self, policy: ExistingFiles) -> Settled {
            self.settle_by(&self.answer(policy))
        }

        fn settle_by(&self, answer: &Answer) -> Settled {
            settle(self.plan(), std::slice::from_ref(&self.dest), answer, &crate::gfile::never())
                .unwrap()
        }

        fn targets(settled: &Settled) -> Vec<PathBuf> {
            settled.plan.items.iter().map(|item| item.target().to_path_buf()).collect()
        }
    }

    #[test]
    fn the_files_already_there_are_found_with_which_is_newer() {
        let merge = Merge::new();
        write(&merge.source.join("new.txt"), "copied");
        write(&merge.source.join("a.txt"), "copied");
        write(&merge.source.join("sub/b.txt"), "copied");
        write(&merge.dest.join("a.txt"), "there");
        write(&merge.dest.join("sub/b.txt"), "there");
        changed_at(&merge.source.join("a.txt"), 2_000);
        changed_at(&merge.dest.join("a.txt"), 1_000);
        changed_at(&merge.source.join("sub/b.txt"), 1_000);
        changed_at(&merge.dest.join("sub/b.txt"), 2_000);

        let findings =
            look(&merge.plan(), std::slice::from_ref(&merge.dest), &crate::gfile::never()).unwrap();
        let met: Vec<_> =
            findings.meetings.iter().map(|met| (met.target.clone(), met.newer)).collect();
        assert_eq!(
            met,
            [
                (merge.dest.join("a.txt"), Some(Ordering::Greater)),
                (merge.dest.join("sub/b.txt"), Some(Ordering::Less)),
            ]
        );
        assert_eq!(findings.meetings[0].there.size, "there".len() as u64);
        assert_eq!(findings.folders, [merge.dest.join("sub")]);
        assert!(findings.mismatches.is_empty());
    }

    #[test]
    fn keeping_leaves_every_file_there_as_it_is_and_copies_the_rest() {
        let merge = Merge::new();
        write(&merge.source.join("new.txt"), "copied");
        write(&merge.source.join("a.txt"), "copied");
        write(&merge.dest.join("a.txt"), "there");

        let settled = merge.settle(ExistingFiles::Keep);
        assert_eq!(settled.kept, [merge.dest.join("a.txt")]);
        let targets = Merge::targets(&settled);
        assert!(targets.contains(&merge.dest.join("new.txt")));
        assert!(!targets.contains(&merge.dest.join("a.txt")));
        assert_eq!(settled.plan.total_bytes, "copied".len() as u64);
    }

    #[test]
    fn replacing_older_files_keeps_the_newer_ones_there() {
        let merge = Merge::new();
        write(&merge.source.join("older-there.txt"), "copied");
        write(&merge.source.join("newer-there.txt"), "copied");
        write(&merge.dest.join("older-there.txt"), "there");
        write(&merge.dest.join("newer-there.txt"), "there");
        changed_at(&merge.source.join("older-there.txt"), 2_000);
        changed_at(&merge.dest.join("older-there.txt"), 1_000);
        changed_at(&merge.source.join("newer-there.txt"), 1_000);
        changed_at(&merge.dest.join("newer-there.txt"), 2_000);

        let settled = merge.settle(ExistingFiles::ReplaceOlder);
        assert_eq!(settled.kept, [merge.dest.join("newer-there.txt")]);
        assert!(Merge::targets(&settled).contains(&merge.dest.join("older-there.txt")));
    }

    #[test]
    fn replacing_takes_every_file() {
        let merge = Merge::new();
        write(&merge.source.join("a.txt"), "copied");
        write(&merge.dest.join("a.txt"), "there");

        let settled = merge.settle(ExistingFiles::Replace);
        assert!(settled.kept.is_empty());
        assert!(Merge::targets(&settled).contains(&merge.dest.join("a.txt")));
        assert!(settled.over.contains_key(&merge.dest.join("a.txt")));
        assert_eq!(settled.into, HashSet::from([merge.dest.clone()]));
    }

    /// "Replace all" and "Replace older", given to the files the question listed, went for
    /// whatever was in the folder when the copy's turn came: a photo another move had just put
    /// there, its original gone from the card, was replaced without anybody being asked.
    #[test]
    fn an_answer_is_about_the_files_it_was_given_for() {
        for policy in [ExistingFiles::Replace, ExistingFiles::ReplaceOlder] {
            let merge = Merge::new();
            for name in ["asked.txt", "changed.txt", "arrived.txt"] {
                write(&merge.source.join(name), "copied");
                changed_at(&merge.source.join(name), 9_000);
            }
            for name in ["asked.txt", "changed.txt"] {
                write(&merge.dest.join(name), "there");
                changed_at(&merge.dest.join(name), 1_000);
            }
            let answer = merge.answer(policy);
            // The same size, and older than what is copied: only the date tells it apart.
            write(&merge.dest.join("changed.txt"), "other");
            changed_at(&merge.dest.join("changed.txt"), 2_000);
            write(&merge.dest.join("arrived.txt"), "new here");
            changed_at(&merge.dest.join("arrived.txt"), 2_000);

            let settled = merge.settle_by(&answer);

            assert_eq!(
                settled.mismatches,
                [
                    Mismatch { target: merge.dest.join("arrived.txt"), clash: Clash::Arrived },
                    Mismatch { target: merge.dest.join("changed.txt"), clash: Clash::Changed },
                ],
                "{policy:?}"
            );
            let over: Vec<_> = settled.over.keys().collect();
            assert_eq!(over, [&merge.dest.join("asked.txt")], "{policy:?}");
            assert_eq!(settled.plan.file_count(), 1, "{policy:?}");
            assert!(settled.kept.is_empty(), "{policy:?}");
        }
    }

    /// Kept, a file is kept whatever has become of it, and there is nothing to name.
    #[test]
    fn what_turned_up_is_kept_with_the_rest_when_that_is_the_answer() {
        let merge = Merge::new();
        write(&merge.source.join("a.txt"), "copied");
        let answer = merge.answer(ExistingFiles::Keep);
        write(&merge.dest.join("a.txt"), "new here");

        let settled = merge.settle_by(&answer);

        assert_eq!(settled.kept, [merge.dest.join("a.txt")]);
        assert!(settled.mismatches.is_empty() && settled.over.is_empty());
    }

    /// A folder of the merge meeting a link to a folder used to pour into wherever the link
    /// led — overwriting what was there, far outside the folder merged into.
    #[test]
    fn a_link_in_the_way_is_never_walked_into() {
        let merge = Merge::new();
        let elsewhere = merge.dest.parent().unwrap().join("elsewhere");
        write(&elsewhere.join("inner.txt"), "elsewhere");
        write(&merge.source.join("sub/inner.txt"), "copied");
        std::os::unix::fs::symlink(&elsewhere, merge.dest.join("sub")).unwrap();

        let settled = merge.settle(ExistingFiles::Replace);
        assert_eq!(
            settled.mismatches,
            [Mismatch { target: merge.dest.join("sub"), clash: Clash::FolderOntoLink }]
        );
        let targets = Merge::targets(&settled);
        assert!(!targets.iter().any(|target| target.starts_with(merge.dest.join("sub"))));
    }

    #[test]
    fn a_folder_where_a_file_is_and_a_file_where_a_folder_is_are_left_out() {
        let merge = Merge::new();
        write(&merge.source.join("sub/inner.txt"), "copied");
        write(&merge.source.join("plain"), "copied");
        write(&merge.dest.join("sub"), "a file there");
        std::fs::create_dir(merge.dest.join("plain")).unwrap();

        let settled = merge.settle(ExistingFiles::Replace);
        assert_eq!(
            settled.mismatches,
            [
                Mismatch { target: merge.dest.join("plain"), clash: Clash::FileOntoFolder },
                Mismatch { target: merge.dest.join("sub"), clash: Clash::FolderOntoFile },
            ]
        );
        let targets = Merge::targets(&settled);
        assert!(!targets.contains(&merge.dest.join("sub/inner.txt")));
        assert!(!targets.contains(&merge.dest.join("plain")));
    }

    #[test]
    fn nothing_is_looked_at_outside_a_merge() {
        let merge = Merge::new();
        write(&merge.source.join("a.txt"), "copied");
        write(&merge.dest.join("a.txt"), "there");

        let plan = merge.plan();
        let count = plan.items.len();
        let settled = settle(plan, &[], &Answer::default(), &crate::gfile::never()).unwrap();
        assert_eq!(settled.plan.items.len(), count);
        assert!(settled.kept.is_empty());
    }
}
