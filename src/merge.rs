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
//! The answer is applied as the disk is when the copy starts, not as it was when the
//! question was asked: a file that turned up in between is kept as well, there being no
//! answer about it unless "Replace" was given for all.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use tr::tr;

use crate::copy_plan::{CopyItem, CopyPlan};
use crate::errors::{FmResult, IoContext};
use crate::gfile::{self, Kind, Modified};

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

/// A file — or a link — already where the merge puts one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meeting {
    /// Where it is, at the destination.
    pub target: PathBuf,
    /// Which of the two was changed later: `Greater` when the one being copied was. `None`
    /// where a backend keeps no times.
    pub newer: Option<Ordering>,
}

/// Why something cannot be put where a copy or a move puts it: one kind meeting another
/// under one name, inside a merge — or, at the top, anything at all in a place that was free.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clash {
    /// A folder of the merge where a file is.
    FolderOntoFile,
    /// A folder of the merge where a link is.
    FolderOntoLink,
    /// A file, or a link, of the merge where a folder is.
    FileOntoFolder,
    /// Something turned up, after the question, in a place at the top that was free when it
    /// was asked — another operation's, waiting for the same disk, or another program's.
    /// Nobody answered about it, so it is left as it is ([`crate::copy_manager`]).
    Arrived,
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
}

/// A plan settled for what is already at the destination.
#[derive(Debug, Default)]
pub struct Settled {
    /// What is still to be done.
    pub plan: CopyPlan,
    /// Files left as they were, by their place at the destination.
    pub kept: Vec<PathBuf>,
    /// What could not be done, by its place at the destination.
    pub mismatches: Vec<Mismatch>,
}

impl Settled {
    /// A plan with nothing at the destination to settle.
    pub fn unchanged(plan: CopyPlan) -> Self {
        Settled { plan, kept: Vec::new(), mismatches: Vec::new() }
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
/// One query per item: a round trip on a server. Blocking.
pub fn look(
    plan: &CopyPlan,
    roots: &[PathBuf],
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<Findings> {
    let mut findings = Findings::default();
    if roots.is_empty() {
        return Ok(findings);
    }
    let mut cut: Vec<&Path> = Vec::new();
    for item in &plan.items {
        let target = item.target();
        if !inside(target, roots) || cut.iter().any(|folder| target.starts_with(folder)) {
            continue;
        }
        let there = match gfile::query(target, false, cancellable) {
            Ok(there) => there,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).io_ctx(|| tr!("Metadata of {}", target.display()));
            }
        };
        let mismatch = |clash| Mismatch { target: target.to_path_buf(), clash };
        match (item, there.kind) {
            (CopyItem::Directory { .. }, Kind::Dir) => {}
            (CopyItem::Directory { .. }, kind) => {
                let clash = if kind == Kind::Symlink {
                    Clash::FolderOntoLink
                } else {
                    Clash::FolderOntoFile
                };
                findings.mismatches.push(mismatch(clash));
                cut.push(target);
            }
            (_, Kind::Dir) => findings.mismatches.push(mismatch(Clash::FileOntoFolder)),
            (CopyItem::File { modified, .. } | CopyItem::Symlink { modified, .. }, _) => {
                findings.meetings.push(Meeting {
                    target: target.to_path_buf(),
                    newer: newer(*modified, there.modified),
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

/// `plan` without what `policy` leaves as it is under `roots`, and without what cannot be
/// done there. Blocking: [`look`] asks the destination about every item.
pub fn settle(
    plan: CopyPlan,
    roots: &[PathBuf],
    policy: ExistingFiles,
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<Settled> {
    if roots.is_empty() {
        return Ok(Settled::unchanged(plan));
    }
    let findings = look(&plan, roots, cancellable)?;
    let kept: Vec<PathBuf> = findings
        .meetings
        .into_iter()
        .filter(|meeting| !replaces(policy, meeting.newer))
        .map(|meeting| meeting.target)
        .collect();

    let left: HashSet<&Path> = kept.iter().map(PathBuf::as_path).collect();
    let mut settled = plan;
    settled.items.retain(|item| {
        let target = item.target();
        !left.contains(target)
            && !findings.mismatches.iter().any(|mismatch| target.starts_with(&mismatch.target))
    });
    settled.total_bytes = settled
        .items
        .iter()
        .map(|item| match item {
            CopyItem::File { size, .. } => *size,
            _ => 0,
        })
        .sum();
    Ok(Settled { plan: settled, kept, mismatches: findings.mismatches })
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
                None,
            )
            .unwrap()
        }

        fn settle(&self, policy: ExistingFiles) -> Settled {
            settle(self.plan(), std::slice::from_ref(&self.dest), policy, None).unwrap()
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

        let findings = look(&merge.plan(), std::slice::from_ref(&merge.dest), None).unwrap();
        assert_eq!(
            findings.meetings,
            [
                Meeting { target: merge.dest.join("a.txt"), newer: Some(Ordering::Greater) },
                Meeting { target: merge.dest.join("sub/b.txt"), newer: Some(Ordering::Less) },
            ]
        );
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
        let settled = settle(plan, &[], ExistingFiles::Keep, None).unwrap();
        assert_eq!(settled.plan.items.len(), count);
        assert!(settled.kept.is_empty());
    }
}
