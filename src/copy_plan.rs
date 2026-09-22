//! What a copy or a cross-volume move is going to do, worked out before it starts.
//!
//! There used to be three separate walks of the source tree, with three different
//! ideas of what counts. One built the progress list, one did the copying, one added
//! up the bytes — and the progress list, which deliberately held *files only*, was
//! also what drove the copy. Empty directories and symbolic links were therefore
//! omitted from the copy itself: the operation reported success and quietly lost them.
//!
//! One walk now produces one plan, and the plan is the single answer to "what is being
//! copied": the progress dialog lists it, the executor follows it, and the checksum
//! pass verifies exactly the files it names.

use std::path::{Path, PathBuf};
use tr::tr;

use crate::errors::{FmError, FmResult, IoContext};
use crate::gfile::{self, Kind};

/// How symbolic links are treated while copying.
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub enum SymlinkMode {
    /// Recreate the link with the same target path.
    #[default]
    Preserve,
    /// Skip links altogether.
    Skip,
    /// Files: copy the content behind the link. Directories: skip.
    FollowFiles,
}

/// One thing the operation will create at the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyItem {
    /// A directory, created before anything inside it.
    Directory { source: PathBuf, target: PathBuf },
    /// A symbolic link, recreated pointing at the same path as the original.
    Symlink { source: PathBuf, target: PathBuf, link_target: PathBuf },
    /// A file whose contents are copied.
    File { source: PathBuf, target: PathBuf, display_name: String, size: u64 },
}

impl CopyItem {
    pub fn target(&self) -> &Path {
        match self {
            Self::Directory { target, .. }
            | Self::Symlink { target, .. }
            | Self::File { target, .. } => target,
        }
    }
}

/// Everything the operation will do, in the order it will be done.
///
/// Directories always come before their contents, which is what lets the executor
/// follow the list from front to back with no lookahead.
#[derive(Debug, Default, Clone)]
pub struct CopyPlan {
    pub items: Vec<CopyItem>,
    pub total_bytes: u64,
}

impl CopyPlan {
    /// How many files the plan holds.
    ///
    /// Counted off the items rather than carried as a field: a field would have to be
    /// kept in step by hand in `add_to_plan`, and this is asked exactly once per
    /// operation.
    pub fn file_count(&self) -> u64 {
        self.items
            .iter()
            .filter(|item| matches!(item, CopyItem::File { .. }))
            .count() as u64
    }

    /// The display names of the plan's files, in copy order.
    ///
    /// Only the tests want these now. The progress dialog used to be handed the whole
    /// list and built three widgets per entry; it asks for [`Self::file_count`] instead.
    #[cfg(test)]
    pub fn file_display_names(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|item| match item {
                CopyItem::File { display_name, .. } => Some(display_name.clone()),
                _ => None,
            })
            .collect()
    }

    /// The source/target pairs of the files.
    ///
    /// This is what makes MD5 cover the contents of a selected folder: verification
    /// used to walk the user's original selection and test `is_file()` on it, so
    /// picking a folder verified nothing at all.
    #[cfg(test)]
    pub fn file_pairs(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.items.iter().filter_map(|item| match item {
            CopyItem::File { source, target, .. } => {
                Some((source.as_path(), target.as_path()))
            }
            _ => None,
        })
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Works out what copying `sources` into `target_dir` involves.
///
/// Every entry is classified without following links, top-level selections included.
/// Classifying by `is_dir()`/`is_file()` — which resolve links — was why a link the user
/// picked directly ignored the chosen [`SymlinkMode`] and was copied as a plain file
/// holding its target's contents.
///
/// Through GIO ([`gfile`]), so a tree on a server or a phone is walked by its backend
/// rather than `lstat` by `lstat` over FUSE. `cancellable` lets a long walk be stopped.
pub fn build_copy_plan(
    sources: &[PathBuf],
    target_dir: &Path,
    symlink_mode: SymlinkMode,
    cancellable: Option<&gio::Cancellable>,
) -> FmResult<CopyPlan> {
    let mut plan = CopyPlan::default();

    for source in sources {
        let name = source
            .file_name()
            .ok_or_else(|| FmError::NoFileName(source.clone()))?
            .to_string_lossy()
            .to_string();
        let target = target_dir.join(&name);
        add_to_plan(source, &target, &name, symlink_mode, cancellable, &mut plan)?;
    }

    Ok(plan)
}

/// Adds one entry, and everything below it, to the plan.
fn add_to_plan(
    source: &Path,
    target: &Path,
    display_name: &str,
    symlink_mode: SymlinkMode,
    cancellable: Option<&gio::Cancellable>,
    plan: &mut CopyPlan,
) -> FmResult<()> {
    let info = gfile::query(source, false, cancellable)
        .io_ctx(|| tr!("Metadata of {}", source.display()))?;

    if info.kind == Kind::Symlink {
        match symlink_mode {
            SymlinkMode::Preserve => {
                let link_target = info.symlink_target.ok_or_else(|| {
                    FmError::io(
                        std::io::Error::other("no target"),
                        tr!("Reading the symbolic link {}", source.display()),
                    )
                })?;
                plan.items.push(CopyItem::Symlink {
                    source: source.to_path_buf(),
                    target: target.to_path_buf(),
                    link_target,
                });
                return Ok(());
            }
            SymlinkMode::Skip => return Ok(()),
            SymlinkMode::FollowFiles => {
                // A link to a file: copy what it points at, so the size is read through
                // the link. Followed and still a link means it leads nowhere — or round
                // in a circle — and there is nothing to copy; that is an error, as
                // reading through it always was.
                let behind = gfile::query(source, true, cancellable)
                    .io_ctx(|| tr!("Metadata of {}", source.display()))?;
                match behind.kind {
                    // A link to a directory is skipped; that is what guards against cycles.
                    Kind::Dir => return Ok(()),
                    Kind::Symlink => {
                        return Err(FmError::io(
                            std::io::Error::from(std::io::ErrorKind::NotFound),
                            tr!("Metadata of {}", source.display()),
                        ));
                    }
                    Kind::File | Kind::Other => {}
                }
                plan.total_bytes += behind.size;
                plan.items.push(CopyItem::File {
                    source: source.to_path_buf(),
                    target: target.to_path_buf(),
                    display_name: display_name.to_string(),
                    size: behind.size,
                });
                return Ok(());
            }
        }
    }

    if info.kind == Kind::Dir {
        // Pushed before its contents, and pushed even when there are none: an empty
        // directory is part of what the user asked to copy.
        plan.items.push(CopyItem::Directory {
            source: source.to_path_buf(),
            target: target.to_path_buf(),
        });

        // Sorted, so a plan over one tree is always the same list: the progress dialog
        // shows it, and the tests compare against it.
        let children = gfile::list_names(source, cancellable)
            .io_ctx(|| tr!("Reading the directory {}", source.display()))?;

        for child in children {
            let child_name = child.to_string_lossy();
            add_to_plan(
                &source.join(&child),
                &target.join(&child),
                &format!("{display_name}/{child_name}"),
                symlink_mode,
                cancellable,
                plan,
            )?;
        }

        return Ok(());
    }

    plan.total_bytes += info.size;
    plan.items.push(CopyItem::File {
        source: source.to_path_buf(),
        target: target.to_path_buf(),
        display_name: display_name.to_string(),
        size: info.size,
    });

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(parent: &Path, name: &str) -> PathBuf {
        let p = parent.join(name);
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    fn file(parent: &Path, name: &str, content: &[u8]) -> PathBuf {
        let p = parent.join(name);
        std::fs::write(&p, content).unwrap();
        p
    }

    /// The display names of every file in the plan, which is also what the progress
    /// dialog lists.
    fn files_of(plan: &CopyPlan) -> Vec<String> {
        plan.file_display_names()
    }

    fn dirs_of(plan: &CopyPlan) -> Vec<String> {
        plan.items
            .iter()
            .filter_map(|item| match item {
                CopyItem::Directory { target, .. } => {
                    Some(target.file_name().unwrap().to_string_lossy().to_string())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn plan_for_a_single_file() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = file(tmp.path(), "a.txt", b"12345");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        assert_eq!(files_of(&plan), vec!["a.txt"]);
        assert_eq!(plan.total_bytes, 5);
        assert_eq!(plan.items[0].target(), dst.join("a.txt"));
    }

    /// The defect this whole module exists for: an empty directory contributed nothing
    /// to the old file-only list, so copying it did nothing while reporting success.
    #[test]
    fn plan_keeps_an_empty_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "empty");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        assert_eq!(dirs_of(&plan), vec!["empty"]);
        assert!(files_of(&plan).is_empty());
    }

    #[test]
    fn plan_keeps_empty_directories_nested_in_a_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        dir(&src, "hollow");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        assert_eq!(dirs_of(&plan), vec!["tree", "hollow"]);
        assert_eq!(files_of(&plan), vec!["tree/a.txt"]);
    }

    #[test]
    fn plan_lists_a_directory_before_its_contents() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        let sub = dir(&src, "sub");
        file(&sub, "deep.txt", b"x");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        let targets: Vec<_> = plan.items.iter().map(|i| i.target().to_path_buf()).collect();
        for (index, item) in plan.items.iter().enumerate() {
            if let Some(parent) = item.target().parent() {
                if let Some(parent_index) = targets.iter().position(|t| t == parent) {
                    assert!(
                        parent_index < index,
                        "{} comes before its parent",
                        item.target().display()
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn plan_preserves_a_nested_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        let target_file = file(tmp.path(), "outside.txt", b"content");
        std::os::unix::fs::symlink(&target_file, src.join("link.txt")).unwrap();
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        let links: Vec<_> = plan
            .items
            .iter()
            .filter(|i| matches!(i, CopyItem::Symlink { .. }))
            .collect();
        assert_eq!(links.len(), 1, "the nested link was dropped from the plan");
        assert!(files_of(&plan).is_empty(), "the link was planned as a file");
    }

    /// A link the user picked directly used to be classified with `is_file()`, which
    /// resolves it — so Preserve copied the target's contents into a plain file.
    #[cfg(unix)]
    #[test]
    fn plan_preserves_a_top_level_symlink() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target_file = file(tmp.path(), "outside.txt", b"content");
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&target_file, &link).unwrap();
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[link], &dst, SymlinkMode::Preserve, None).unwrap();

        assert!(
            matches!(plan.items.as_slice(), [CopyItem::Symlink { .. }]),
            "got: {:?}",
            plan.items
        );
    }

    #[cfg(unix)]
    #[test]
    fn plan_skips_a_top_level_symlink_in_skip_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target_file = file(tmp.path(), "outside.txt", b"content");
        let link = tmp.path().join("link.txt");
        std::os::unix::fs::symlink(&target_file, &link).unwrap();
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[link], &dst, SymlinkMode::Skip, None).unwrap();

        assert!(plan.is_empty(), "got: {:?}", plan.items);
    }

    #[cfg(unix)]
    #[test]
    fn plan_follows_a_file_link_and_skips_a_directory_link_in_follow_mode() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        let outside_file = file(tmp.path(), "outside.txt", b"content");
        let outside_dir = dir(tmp.path(), "outside_dir");
        file(&outside_dir, "inner.txt", b"inner");
        std::os::unix::fs::symlink(&outside_file, src.join("file_link")).unwrap();
        std::os::unix::fs::symlink(&outside_dir, src.join("dir_link")).unwrap();
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::FollowFiles, None).unwrap();

        assert_eq!(files_of(&plan), vec!["tree/file_link"]);
        assert_eq!(plan.total_bytes, "content".len() as u64);
    }

    /// A link pointing at its own directory must not send the walk round for ever.
    #[cfg(unix)]
    #[test]
    fn plan_does_not_loop_on_a_self_referential_link() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        std::os::unix::fs::symlink(&src, src.join("loop")).unwrap();
        let dst = dir(tmp.path(), "dst");

        for mode in [SymlinkMode::Preserve, SymlinkMode::Skip, SymlinkMode::FollowFiles] {
            let plan = build_copy_plan(std::slice::from_ref(&src), &dst, mode, None).unwrap();
            assert_eq!(files_of(&plan), vec!["tree/a.txt"], "mode {mode:?}");
        }
    }

    #[test]
    fn plan_totals_the_bytes_of_a_whole_tree() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", &[0u8; 100]);
        let sub = dir(&src, "sub");
        file(&sub, "b.txt", &[0u8; 250]);
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::Preserve, None).unwrap();

        assert_eq!(plan.total_bytes, 350);
    }

    #[test]
    fn plan_names_files_by_their_path_within_the_selection() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        let sub = dir(&src, "sub");
        file(&sub, "deep.txt", b"x");
        let loose = file(tmp.path(), "loose.txt", b"y");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(&[loose, src], &dst, SymlinkMode::Preserve, None).unwrap();

        assert_eq!(files_of(&plan), vec!["loose.txt", "tree/sub/deep.txt"]);
    }

    #[test]
    fn plan_pairs_every_file_with_its_destination() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(std::slice::from_ref(&src), &dst, SymlinkMode::Preserve, None).unwrap();
        let pairs: Vec<_> = plan.file_pairs().collect();

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, src.join("a.txt"));
        assert_eq!(pairs[0].1, dst.join("tree/a.txt"));
    }
}
