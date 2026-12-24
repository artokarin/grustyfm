// SPDX-License-Identifier: GPL-3.0-or-later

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

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use tr::tr;

use crate::copy_manager::Standing;
use crate::errors::{FmError, FmResult, IoContext};
use crate::gfile::{self, Kind, Modified, Picked};
use crate::progress_dialog::MultiFileProgressReporter;
use crate::unreadable::Unread;
use crate::utils::format_path_for_display;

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

/// What the walk does about what it cannot read: a folder that may not be listed, a file that may
/// not be looked at, a link that leads nowhere where what is behind it is to be copied.
#[derive(Clone, Copy)]
pub enum Unreadable<'a> {
    /// Leaves it out and says nothing: a look before the operation, which will ask.
    LeftOut,
    /// Asks whether to go on without it ([`crate::unreadable`]). By the answers about the places
    /// at the top it is known which of the folders are to replace others: one of those with
    /// something left out of it does not go at all.
    Asked(&'a MultiFileProgressReporter, &'a HashMap<PathBuf, Standing>),
}

/// One thing the operation will create at the destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CopyItem {
    /// A directory, created before anything inside it.
    Directory { source: PathBuf, target: PathBuf },
    /// A symbolic link, recreated pointing at the same path as the original. `modified` is
    /// the link's own, as the walk found it.
    Symlink { source: PathBuf, target: PathBuf, link_target: PathBuf, modified: Option<Modified> },
    /// A file whose contents are copied. `size` and `modified` as the walk found them: a
    /// merge compares the times ([`crate::merge`]), and a move takes the source away only
    /// while it is still what was copied.
    File {
        source: PathBuf,
        target: PathBuf,
        display_name: String,
        size: u64,
        modified: Option<Modified>,
    },
}

impl CopyItem {
    pub fn source(&self) -> &Path {
        match self {
            Self::Directory { source, .. }
            | Self::Symlink { source, .. }
            | Self::File { source, .. } => source,
        }
    }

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
    /// What was found and is not copied, by display name: anything with no contents of
    /// its own. See [`gfile::Kind::Other`].
    ///
    /// On Google Drive that is every Google document — "Docs", "Sheets" and the rest are
    /// shortcuts to docs.google.com, and reading one fails with "not a regular file". They
    /// used to go into the plan as files, so a copy that met one failed halfway. Locally it
    /// is a FIFO, a socket or a device, and a FIFO was worse: opening it for reading waits
    /// for a writer, and the copy hung for good.
    ///
    /// Skipping is not silent — [`Self::left_out_messages`] — and a move that skipped
    /// anything keeps its source, which would otherwise take these with it.
    pub skipped: Vec<String>,
    /// What a folder was listed as holding under a name no file can have — an archive's
    /// `..` — by the folder's display name and that name: never walked into, and said as
    /// [`Self::skipped`] is. See [`gfile::can_be_a_name`].
    pub misnamed: Vec<String>,
    /// What could not be read, and the user had the operation go on without.
    pub unread: Vec<Unread>,
    /// The folders that were to replace others and do not, by their places: something in them
    /// could not be read. Nothing of them is in the plan.
    pub not_replaced: Vec<PathBuf>,
}

impl CopyPlan {
    /// Adds what `part`, the plan of one more item at the top, holds.
    fn append(&mut self, mut part: CopyPlan) {
        self.items.append(&mut part.items);
        self.total_bytes += part.total_bytes;
        self.skipped.append(&mut part.skipped);
        self.misnamed.append(&mut part.misnamed);
        self.unread.append(&mut part.unread);
        self.not_replaced.append(&mut part.not_replaced);
    }

    /// What to tell the user about what the plan leaves out — [`Self::skipped`] and
    /// [`Self::misnamed`], a sentence for each that holds anything.
    pub fn left_out_messages(&self) -> Vec<String> {
        let skipped = match self.skipped.as_slice() {
            [] => None,
            [name] => Some(tr!(
                "\"{}\" was not copied: it is an online document or a special file, with no contents to copy",
                name
            )),
            names => Some(tr!(
                "{n} item was not copied: online documents and special files have no contents to copy"
                    | "{n} items were not copied: online documents and special files have no contents to copy"
                        % names.len()
            )),
        };
        let misnamed = match self.misnamed.as_slice() {
            [] => None,
            [name] => Some(tr!(
                "\"{}\" was not copied: the archive or the server gave it a name no file can have",
                name
            )),
            names => Some(tr!(
                "{n} item was not copied: the archive or the server gave it a name no file can have"
                    | "{n} items were not copied: the archive or the server gave them names no file can have"
                        % names.len()
            )),
        };
        skipped.into_iter().chain(misnamed).collect()
    }

    /// Whether the plan leaves anything out: see [`Self::left_out_messages`].
    pub fn leaves_out(&self) -> bool {
        !self.skipped.is_empty() || !self.misnamed.is_empty()
    }

    /// Leaves in the plan only the items `keep` says, each asked about with its number in it,
    /// and its size to be theirs.
    pub fn retain(&mut self, mut keep: impl FnMut(usize, &CopyItem) -> bool) {
        let mut index = 0;
        self.items.retain(|item| {
            index += 1;
            keep(index - 1, item)
        });
        self.total_bytes = self
            .items
            .iter()
            .map(|item| match item {
                CopyItem::File { size, .. } => *size,
                _ => 0,
            })
            .sum();
    }

    /// How many files the plan holds.
    ///
    /// Counted off the items rather than carried as a field: a field would have to be
    /// kept in step by hand in `add_to_plan`, and this is asked exactly once per
    /// operation.
    pub fn file_count(&self) -> u64 {
        self.items.iter().filter(|item| matches!(item, CopyItem::File { .. })).count() as u64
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
            CopyItem::File { source, target, .. } => Some((source.as_path(), target.as_path())),
            _ => None,
        })
    }

    #[cfg(test)]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// The plan with every copy named after its source, and nobody to ask about what cannot be read:
/// what the tests mostly want.
#[cfg(test)]
pub fn build_copy_plan(
    sources: &[PathBuf],
    target_dir: &Path,
    symlink_mode: SymlinkMode,
    cancellable: &gio::Cancellable,
) -> FmResult<CopyPlan> {
    let nobody = MultiFileProgressReporter::detached();
    let unreadable = Unreadable::Asked(&nobody, &HashMap::new());
    build_copy_plan_named(sources, target_dir, None, symlink_mode, &[], unreadable, cancellable)
}

/// Works out what copying `sources` into `target_dir` involves; the copy of a single
/// source named `rename`, where one is given, rather than after the source — what the F5
/// and F6 dialogs take a path ending in a new name for. Ignored for several sources,
/// which the dialogs never name.
///
/// Every entry is classified without following links, top-level selections included.
/// Classifying by `is_dir()`/`is_file()` — which resolve links — was why a link the user
/// picked directly ignored the chosen [`SymlinkMode`] and was copied as a plain file
/// holding its target's contents.
///
/// Through GIO ([`gfile`]), so a tree on a server or a phone is walked by its backend
/// rather than `lstat` by `lstat` over FUSE; and by its listings, a round trip a folder, not
/// a question about each file in it. `cancellable` lets a long walk be stopped, and `unreadable`
/// says what is done about what cannot be read. The folders in `leaving` are not in the plan, nor
/// looked into: the disks mounted inside what is moved, which stay where they are.
pub fn build_copy_plan_named(
    sources: &[PathBuf],
    target_dir: &Path,
    rename: Option<&OsStr>,
    symlink_mode: SymlinkMode,
    leaving: &[PathBuf],
    unreadable: Unreadable,
    cancellable: &gio::Cancellable,
) -> FmResult<CopyPlan> {
    let mut plan = CopyPlan::default();
    let rename = rename.filter(|_| sources.len() == 1);
    let mut picked = Picked::new(sources.iter().map(PathBuf::as_path));

    for source in sources {
        let file_name = source.file_name().ok_or_else(|| FmError::NoFileName(source.clone()))?;
        let mut walk = Walk {
            top: source,
            symlink_mode,
            leaving,
            unreadable,
            replacing: None,
            cancellable,
            plan: CopyPlan::default(),
        };
        let looked = picked
            .query_titled(source, cancellable)
            .read_ctx(|| tr!("Metadata of {}", format_path_for_display(source)));
        let (info, titles) = match looked {
            Ok(looked) => looked,
            Err(error) => {
                walk.go_on_without(source, &file_name.to_string_lossy(), false, error)?;
                plan.append(walk.plan);
                continue;
            }
        };
        let name = match rename {
            Some(name) => name.to_os_string(),
            None => name_for_copy(file_name, &titles),
        };
        let title = title_shown(&name, &titles);
        if let Unreadable::Asked(_, answers) = unreadable
            && let Some(Standing::Replace(there)) = answers.get(source)
            && there.kind == Kind::Dir
        {
            walk.replacing = Some((title.clone(), target_dir.join(&name)));
        }
        walk.add(Pending {
            source: source.clone(),
            target: target_dir.join(&name),
            display_name: name.to_string_lossy().into_owned(),
            title,
            info: Some(info),
        })?;
        plan.append(walk.plan);
    }

    Ok(plan)
}

/// What the copy of `source` is called once it has arrived.
///
/// Its own name, unless the backend says otherwise through `standard::copy-name`. That is
/// Google Drive: there the name a path is made of is the object's id, and a copy named
/// after the path arrived as `1B-cDeFgHiJkLmNoPqRsTuVwXyZ012345` — no extension, nothing
/// to say what it was. The copy name is the title, with the id worked in where the title
/// alone would not be unique (`Floor plan - 1AbC….png` under "Shared with me"); it is also
/// what Nautilus names such a copy.
///
/// Where there is no copy name, the display name stands in — but only for a name that is
/// valid UTF-8. Drive gives no copy name for its two top folders, "My Drive" and "Shared
/// with me", whose names are `0AC4…` and `GVfsSharedWithMe`. A name that is not UTF-8 gets
/// no copy name from GIO either, and its display name is a different string altogether —
/// "bad\u{FFFD}.txt (invalid encoding)" — so there the bytes are kept as they are.
///
/// Nothing branches on the backend: locally GIO gives the name itself as the copy name. A
/// copy *within* Drive wants the title too: the engine creates each file by path, gvfs
/// makes the last component of a new file's path its title, and an id would become one.
/// Only a native move keeps the id, see `move_ops`.
///
/// One `query_info` on a server: blocking. The questions before a transfer have the titles
/// from their own look ([`crate::transfer_look`]) and name the item by [`name_for_copy`]. A
/// query that fails leaves the name as it is; the walk that follows asks about the same
/// file and reports the failure properly.
pub fn arrival_name(source: &Path, cancellable: &gio::Cancellable) -> Option<OsString> {
    let name = source.file_name()?;
    let titles = gfile::titles(source, cancellable).unwrap_or_default();
    Some(name_for_copy(name, &titles))
}

/// What the user knows an entry by: its display name, where that is the name of
/// something — the name the copy gets otherwise. A copy name may carry an id the user
/// never saw (`team_report - 1QwErTy…`); the display name is the title alone.
fn title_shown(arrival: &OsStr, titles: &gfile::Titles) -> String {
    match (arrival.to_str(), titles.display_name.as_deref()) {
        (Some(_), Some(title)) => title.to_string(),
        _ => arrival.to_string_lossy().into_owned(),
    }
}

/// The path within the selection of something left out, its last part by title.
fn skipped_label(display_name: &str, title: &str) -> String {
    match display_name.rsplit_once('/') {
        Some((parent, _)) => format!("{parent}/{title}"),
        None => title.to_string(),
    }
}

/// The title a copy goes by where there is a usable one, the name otherwise.
///
/// A title may hold a `/`, which in a path would name a folder that is not there.
pub(crate) fn name_for_copy(name: &OsStr, titles: &gfile::Titles) -> OsString {
    let title =
        titles.copy_name.as_deref().or_else(|| name.to_str().and(titles.display_name.as_deref()));
    match title {
        Some(title) if !matches!(title, "" | "." | "..") => OsString::from(title.replace('/', "_")),
        _ => name.to_os_string(),
    }
}

/// One entry still to be added to the plan.
struct Pending {
    source: PathBuf,
    target: PathBuf,
    /// Its path within the selection, by the names the copies get.
    display_name: String,
    /// Its own name as the user knows it, for when it is left out.
    title: String,
    /// What it is, where its folder's listing said it; else it is asked about.
    info: Option<gfile::Info>,
}

/// The walk of one item at the top.
struct Walk<'a> {
    top: &'a Path,
    symlink_mode: SymlinkMode,
    leaving: &'a [PathBuf],
    unreadable: Unreadable<'a>,
    /// The item is to replace a folder: what it is called, and its place.
    replacing: Option<(String, PathBuf)>,
    cancellable: &'a gio::Cancellable,
    plan: CopyPlan,
}

impl Walk<'_> {
    /// Adds one entry, and everything below it, to the plan: each folder before what is in it,
    /// and what is in it by name.
    ///
    /// A loop over a stack of its own, not a call for each folder: a tree some thousands of
    /// folders deep overflowed the thread's stack, which aborts the whole application.
    fn add(&mut self, entry: Pending) -> FmResult<()> {
        let mut stack = vec![entry];
        while let Some(entry) = stack.pop() {
            self.add_entry(entry, &mut stack)?;
            // What replaces a folder does so whole ([`crate::unreadable`]). The item itself, not
            // read at all, is no more than that.
            if let Some((_, place)) = &self.replacing
                && let Some(unread) = self.plan.unread.pop()
            {
                let not_replaced =
                    if unread.source == self.top { Vec::new() } else { vec![place.clone()] };
                self.plan = CopyPlan { unread: vec![unread], not_replaced, ..CopyPlan::default() };
                return Ok(());
            }
        }
        Ok(())
    }

    /// Goes on without what could not be read, or not: [`Unreadable`].
    fn go_on_without(
        &mut self,
        source: &Path,
        name: &str,
        folder: bool,
        error: FmError,
    ) -> FmResult<()> {
        let unread = match self.unreadable {
            Unreadable::LeftOut if error.is_unreadable() => return Ok(()),
            Unreadable::LeftOut => return Err(error),
            Unreadable::Asked(reporter, _) => {
                let replacing = self.replacing.as_ref().map(|(name, _)| name.as_str());
                // The item itself is in no folder that replaces another.
                let replacing = replacing.filter(|_| source != self.top);
                reporter.go_on_without(source, name, folder, replacing, error)?
            }
        };
        self.plan.unread.push(unread);
        Ok(())
    }

    /// Adds one entry to the plan; a folder's contents go onto `stack`, the first on top.
    fn add_entry(&mut self, entry: Pending, stack: &mut Vec<Pending>) -> FmResult<()> {
        let Pending { source, target, display_name, title, info } = entry;
        if self.leaving.contains(&source) {
            return Ok(());
        }
        let looking = || tr!("Metadata of {}", format_path_for_display(&source));
        let info = match info
            .map_or_else(|| gfile::query(&source, false, self.cancellable).read_ctx(looking), Ok)
        {
            Ok(info) => info,
            Err(error) => {
                let name = skipped_label(&display_name, &title);
                return self.go_on_without(&source, &name, false, error);
            }
        };

        if info.kind == Kind::Symlink {
            match self.symlink_mode {
                SymlinkMode::Preserve => {
                    let Some(link_target) = info.symlink_target else {
                        let error = FmError::unreadable(
                            std::io::Error::other("no target"),
                            tr!("Reading the symbolic link {}", format_path_for_display(&source)),
                        );
                        let name = skipped_label(&display_name, &title);
                        return self.go_on_without(&source, &name, false, error);
                    };
                    self.plan.items.push(CopyItem::Symlink {
                        source,
                        target,
                        link_target,
                        modified: info.modified,
                    });
                    return Ok(());
                }
                SymlinkMode::Skip => return Ok(()),
                SymlinkMode::FollowFiles => {
                    // A link to a file: copy what it points at, so the size is read through
                    // the link. Followed and still a link means it leads nowhere — or round
                    // in a circle — and there is nothing to copy.
                    let behind = gfile::query(&source, true, self.cancellable)
                        .and_then(|behind| match behind.kind {
                            Kind::Symlink => {
                                Err(std::io::Error::other(tr!("the link leads nowhere")))
                            }
                            _ => Ok(behind),
                        })
                        .read_ctx(looking);
                    let behind = match behind {
                        Ok(behind) => behind,
                        Err(error) => {
                            let name = skipped_label(&display_name, &title);
                            return self.go_on_without(&source, &name, false, error);
                        }
                    };
                    match behind.kind {
                        // A link to a directory is skipped; that is what guards against cycles.
                        Kind::Dir | Kind::Symlink => return Ok(()),
                        Kind::Other => {
                            self.plan.skipped.push(skipped_label(&display_name, &title));
                            return Ok(());
                        }
                        Kind::File => {}
                    }
                    self.plan.total_bytes += behind.size;
                    self.plan.items.push(CopyItem::File {
                        source,
                        target,
                        display_name,
                        size: behind.size,
                        modified: behind.modified,
                    });
                    return Ok(());
                }
            }
        }

        if info.kind == Kind::Dir {
            // Sorted, so a plan over one tree is always the same list: the progress dialog
            // shows it, and the tests compare against it.
            let children = gfile::list_children(&source, self.cancellable)
                .read_ctx(|| tr!("Reading the directory {}", format_path_for_display(&source)));
            let children = match children {
                Ok(children) => children,
                // Not even what of it could be listed: a folder copied in part, with nothing in
                // it to say so, would pass for the whole one.
                Err(error) => {
                    let name = skipped_label(&display_name, &title);
                    return self.go_on_without(&source, &name, true, error);
                }
            };
            self.plan.misnamed.extend(
                children
                    .passed_over
                    .iter()
                    .map(|name| format!("{display_name}/{}", name.to_string_lossy())),
            );
            // Reversed onto the stack, so that the first comes off it first.
            for child in children.entries.into_iter().rev() {
                let arrival = name_for_copy(&child.name, &child.titles);
                stack.push(Pending {
                    source: source.join(&child.name),
                    target: target.join(&arrival),
                    display_name: format!("{display_name}/{}", arrival.to_string_lossy()),
                    title: title_shown(&arrival, &child.titles),
                    info: child.info,
                });
            }
            // Pushed before its contents, and pushed even when there are none: an empty
            // directory is part of what the user asked to copy.
            self.plan.items.push(CopyItem::Directory { source, target });
            return Ok(());
        }

        if info.kind == Kind::Other {
            self.plan.skipped.push(skipped_label(&display_name, &title));
            return Ok(());
        }

        self.plan.total_bytes += info.size;
        self.plan.items.push(CopyItem::File {
            source,
            target,
            display_name,
            size: info.size,
            modified: info.modified,
        });

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree deeper than recursion could go on a small stack is planned whole, in order:
    /// each folder before what is in it.
    #[test]
    fn a_tree_of_any_depth_is_planned() {
        use crate::utils::deep;
        let tmp = tempfile::TempDir::new().unwrap();
        let top = deep::tree(tmp.path());
        let target = tmp.path().join("copy");
        std::fs::create_dir(&target).unwrap();
        let plan = deep::on_a_small_stack(move || {
            build_copy_plan(&[top], &target, SymlinkMode::Preserve, &crate::gfile::never())
                .unwrap()
                .items
                .len()
        });
        assert_eq!(plan, deep::DEPTH + 1);
    }

    /// A copy of what could be listed was a whole one for all anybody knew, and "Replace" went
    /// on to delete the folder it replaced.
    #[test]
    fn a_folder_not_read_to_its_end_is_no_plan() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, target) = (dir(tmp.path(), "source"), dir(tmp.path(), "target"));
        let below = dir(&source, "below");
        for n in 0..5 {
            file(&below, &n.to_string(), b"");
        }
        let plan = crate::gfile::broken::during(&below, 2, || {
            build_copy_plan(&[source], &target, SymlinkMode::Preserve, &crate::gfile::never())
        });
        let error = plan.unwrap_err().to_string();
        assert!(error.contains(below.to_str().unwrap()), "{error}");
    }

    /// What cannot be read is left out by the answer, and the rest is planned: a folder with
    /// everything in it, a link that leads nowhere.
    #[test]
    fn the_plan_goes_on_without_what_the_user_skips() {
        use crate::unreadable::{Answer, tests::answering};
        use std::os::unix::fs::symlink;
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, target) = (dir(tmp.path(), "source"), dir(tmp.path(), "target"));
        for name in ["a", "broken", "z"] {
            file(&dir(&source, name), "x.txt", b"12");
        }
        symlink("nowhere", source.join("link")).unwrap();
        let gone = tmp.path().join("gone");
        let reporter = MultiFileProgressReporter::new();
        let build = |answers: &HashMap<PathBuf, Standing>| {
            crate::gfile::broken::during(&source.join("broken"), 0, || {
                build_copy_plan_named(
                    &[gone.clone(), source.clone()],
                    &target,
                    None,
                    SymlinkMode::FollowFiles,
                    &[],
                    Unreadable::Asked(&reporter, answers),
                    &crate::gfile::never(),
                )
                .unwrap()
            })
        };
        let names = |unread: &[Unread]| {
            unread.iter().map(|unread| (unread.name.clone(), unread.folder)).collect::<Vec<_>>()
        };

        let (asked, plan) = answering(&reporter, |_| Some(Answer::Skip), || build(&HashMap::new()));

        assert_eq!(files_of(&plan), ["source/a/x.txt", "source/z/x.txt"]);
        assert_eq!(dirs_of(&plan), ["source", "a", "z"]);
        assert_eq!(plan.total_bytes, 4);
        let expected = [("gone", false), ("source/broken", true), ("source/link", false)]
            .map(|(name, folder)| (name.to_string(), folder));
        assert_eq!(names(&plan.unread), expected);
        assert!(plan.not_replaced.is_empty());
        assert!(asked.iter().map(|asked| &asked.what).eq(&plan.unread));
        assert!(asked.iter().all(|asked| asked.replacing.is_none()));

        // The folder is to replace another: with something of it left out, none of it goes.
        let there = gfile::query(&dir(&target, "source"), false, &crate::gfile::never()).unwrap();
        let answers = HashMap::from([(source.clone(), Standing::Replace(there))]);
        let (asked, plan) = answering(&reporter, |_| Some(Answer::Skip), || build(&answers));

        assert!(plan.is_empty() && plan.total_bytes == 0, "{plan:?}");
        assert_eq!(names(&plan.unread), expected[..2]);
        assert_eq!(plan.not_replaced, [target.join("source")]);
        let replacing: Vec<_> = asked.iter().map(|asked| asked.replacing.as_deref()).collect();
        assert_eq!(replacing, [None, Some("source")]);
    }

    /// The look before a merge passes over it, and asks nothing: a folder that may not be listed
    /// used to end the look, and with it the question about all the files already there.
    #[test]
    fn a_look_leaves_out_what_it_cannot_read() {
        let tmp = tempfile::TempDir::new().unwrap();
        let (source, target) = (dir(tmp.path(), "source"), dir(tmp.path(), "target"));
        for name in ["a", "broken"] {
            file(&dir(&source, name), "x.txt", b"12");
        }
        let plan = crate::gfile::broken::during(&source.join("broken"), 0, || {
            build_copy_plan_named(
                std::slice::from_ref(&source),
                &target,
                None,
                SymlinkMode::Preserve,
                &[],
                Unreadable::LeftOut,
                &crate::gfile::never(),
            )
        });
        let plan = plan.unwrap();
        assert_eq!(files_of(&plan), ["source/a/x.txt"]);
        assert!(plan.unread.is_empty());
    }

    /// "Stop" is no plan at all.
    #[test]
    fn a_walk_stopped_at_a_question_is_cancelled() {
        let tmp = tempfile::TempDir::new().unwrap();
        let reporter = MultiFileProgressReporter::new();
        let (asked, plan) = crate::unreadable::tests::answering(
            &reporter,
            |_| None,
            || {
                build_copy_plan_named(
                    &[tmp.path().join("gone")],
                    tmp.path(),
                    None,
                    SymlinkMode::Preserve,
                    &[],
                    Unreadable::Asked(&reporter, &HashMap::new()),
                    &reporter.cancellable,
                )
            },
        );
        assert_eq!(asked.len(), 1);
        assert!(plan.unwrap_err().is_cancelled());
    }

    /// Each file used to be asked about by itself, a round trip on a server.
    #[test]
    fn a_plan_asks_about_folders_and_not_about_the_files_in_them() {
        let tmp = tempfile::TempDir::new().unwrap();
        let target = dir(tmp.path(), "target");
        let asked = |files: usize| {
            let source = dir(tmp.path(), &files.to_string());
            for n in 0..files {
                file(&source, &n.to_string(), b"12");
            }
            let sources = [source];
            let (asked, plan) = crate::gfile::asked::by(|| {
                build_copy_plan(&sources, &target, SymlinkMode::Preserve, &crate::gfile::never())
            });
            assert_eq!(plan.unwrap().total_bytes, 2 * files as u64);
            asked
        };
        assert_eq!((asked(5), asked(50)), (2, 2));
    }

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

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

        assert_eq!(files_of(&plan), vec!["a.txt"]);
        assert_eq!(plan.total_bytes, 5);
        assert_eq!(plan.items[0].target(), dst.join("a.txt"));
    }

    /// A path ending in a new name, as the F5 dialog takes it: the copy is called so.
    #[test]
    fn a_single_file_can_arrive_under_a_name_of_its_own() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = file(tmp.path(), "a.txt", b"12345");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan_named(
            &[src],
            &dst,
            Some(OsStr::new("b.txt")),
            SymlinkMode::Preserve,
            &[],
            Unreadable::LeftOut,
            &crate::gfile::never(),
        )
        .unwrap();

        assert_eq!(plan.items.len(), 1);
        assert_eq!(plan.items[0].target(), dst.join("b.txt"));
    }

    /// A folder renamed so takes its contents with it, under the new name.
    #[test]
    fn a_single_folder_can_arrive_under_a_name_of_its_own() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan_named(
            &[src],
            &dst,
            Some(OsStr::new("copy")),
            SymlinkMode::Preserve,
            &[],
            Unreadable::LeftOut,
            &crate::gfile::never(),
        )
        .unwrap();

        let targets: Vec<_> = plan.items.iter().map(|item| item.target().to_path_buf()).collect();
        assert_eq!(targets, vec![dst.join("copy"), dst.join("copy").join("a.txt")]);
    }

    /// Several sources keep their names: a name for one of them would be a guess.
    #[test]
    fn a_name_is_not_given_to_several() {
        let tmp = tempfile::TempDir::new().unwrap();
        let a = file(tmp.path(), "a.txt", b"a");
        let b = file(tmp.path(), "b.txt", b"b");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan_named(
            &[a, b],
            &dst,
            Some(OsStr::new("c.txt")),
            SymlinkMode::Preserve,
            &[],
            Unreadable::LeftOut,
            &crate::gfile::never(),
        )
        .unwrap();

        assert_eq!(files_of(&plan), vec!["a.txt", "b.txt"]);
    }

    /// The defect this whole module exists for: an empty directory contributed nothing
    /// to the old file-only list, so copying it did nothing while reporting success.
    #[test]
    fn plan_keeps_an_empty_directory() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "empty");
        let dst = dir(tmp.path(), "dst");

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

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

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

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

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

        let targets: Vec<_> = plan.items.iter().map(|i| i.target().to_path_buf()).collect();
        for (index, item) in plan.items.iter().enumerate() {
            if let Some(parent) = item.target().parent()
                && let Some(parent_index) = targets.iter().position(|t| t == parent)
            {
                assert!(
                    parent_index < index,
                    "{} comes before its parent",
                    item.target().display()
                );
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

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

        let links: Vec<_> =
            plan.items.iter().filter(|i| matches!(i, CopyItem::Symlink { .. })).collect();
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

        let plan =
            build_copy_plan(&[link], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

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

        let plan =
            build_copy_plan(&[link], &dst, SymlinkMode::Skip, &crate::gfile::never()).unwrap();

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

        let plan = build_copy_plan(&[src], &dst, SymlinkMode::FollowFiles, &crate::gfile::never())
            .unwrap();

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
            let plan =
                build_copy_plan(std::slice::from_ref(&src), &dst, mode, &crate::gfile::never())
                    .unwrap();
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

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();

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

        let plan =
            build_copy_plan(&[loose, src], &dst, SymlinkMode::Preserve, &crate::gfile::never())
                .unwrap();

        assert_eq!(files_of(&plan), vec!["loose.txt", "tree/sub/deep.txt"]);
    }

    #[test]
    fn plan_pairs_every_file_with_its_destination() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(
            std::slice::from_ref(&src),
            &dst,
            SymlinkMode::Preserve,
            &crate::gfile::never(),
        )
        .unwrap();
        let pairs: Vec<_> = plan.file_pairs().collect();

        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, src.join("a.txt"));
        assert_eq!(pairs[0].1, dst.join("tree/a.txt"));
    }

    /// Something with no contents of its own is left out and named, not copied as an
    /// empty file or read until the copy fails — or, for a FIFO, until forever. A socket
    /// stands in for all of them, a Google document included: std can make one, and GIO
    /// calls it what it calls the others.
    #[test]
    fn what_has_no_contents_is_left_out_and_named() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = dir(tmp.path(), "tree");
        file(&src, "a.txt", b"a");
        let _socket = std::os::unix::net::UnixListener::bind(src.join("socket")).unwrap();
        let dst = dir(tmp.path(), "dst");

        let plan = build_copy_plan(
            std::slice::from_ref(&src),
            &dst,
            SymlinkMode::Preserve,
            &crate::gfile::never(),
        )
        .unwrap();

        assert_eq!(files_of(&plan), vec!["tree/a.txt"]);
        assert_eq!(plan.skipped, vec!["tree/socket"]);
        let messages = plan.left_out_messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("tree/socket"));
    }

    #[test]
    fn a_plan_that_left_nothing_out_says_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = file(tmp.path(), "a.txt", b"a");
        let dst = dir(tmp.path(), "dst");

        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();
        assert!(plan.skipped.is_empty() && plan.misnamed.is_empty());
        assert!(!plan.leaves_out());
        assert!(plan.left_out_messages().is_empty());
    }

    /// Each kind of what was left out is said in a sentence of its own: one name, or how
    /// many.
    #[test]
    fn what_was_left_out_is_said_by_its_kind() {
        let plan = CopyPlan { misnamed: vec!["dir/..".to_string()], ..CopyPlan::default() };
        let messages = plan.left_out_messages();
        assert_eq!(messages.len(), 1);
        assert!(messages[0].contains("\"dir/..\""), "{messages:?}");
        assert!(plan.leaves_out());

        let plan = CopyPlan {
            skipped: vec!["tree/socket".to_string()],
            misnamed: vec!["dir/..".to_string(), "dir/sub/..".to_string()],
            ..CopyPlan::default()
        };
        let messages = plan.left_out_messages();
        assert_eq!(messages.len(), 2);
        assert!(messages[0].contains("tree/socket"), "{messages:?}");
        assert!(messages[1].starts_with('2'), "{messages:?}");
    }

    fn titles(copy_name: Option<&str>, display_name: Option<&str>) -> gfile::Titles {
        gfile::Titles {
            copy_name: copy_name.map(str::to_string),
            display_name: display_name.map(str::to_string),
        }
    }

    /// Google Drive: the path ends in the id, and the copy is named after the title the
    /// backend gives as `standard::copy-name`.
    #[test]
    fn a_copy_takes_the_copy_name_the_backend_gives() {
        let id = OsStr::new("1AbC-dEfGhIjKlMnOpQrStUvWxYz01234");
        assert_eq!(
            name_for_copy(
                id,
                &titles(
                    Some("Floor plan - 1AbC-dEfGhIjKlMnOpQrStUvWxYz01234.png"),
                    Some("Floor plan.png")
                )
            ),
            "Floor plan - 1AbC-dEfGhIjKlMnOpQrStUvWxYz01234.png"
        );
        assert_eq!(name_for_copy(id, &titles(None, None)), id);
    }

    /// Drive's two top folders have a display name and no copy name.
    #[test]
    fn without_a_copy_name_the_display_name_stands_in() {
        assert_eq!(
            name_for_copy(OsStr::new("GVfsSharedWithMe"), &titles(None, Some("Shared with me"))),
            "Shared with me"
        );
    }

    /// The display name of a name that is not UTF-8 is not a name at all.
    #[test]
    fn a_name_that_is_not_utf8_keeps_its_bytes_whatever_the_display_name() {
        use std::os::unix::ffi::OsStrExt;

        let name = OsStr::from_bytes(b"bad\xff.txt");
        assert_eq!(
            name_for_copy(name, &titles(None, Some("bad\u{FFFD}.txt (invalid encoding)"))),
            name
        );
    }

    /// A title is free text. Joined to a path as it stands, a slash in it would name a
    /// folder that does not exist, and the two dots would climb out of the target.
    #[test]
    fn a_copy_name_that_is_no_file_name_is_not_used_as_one() {
        let id = OsStr::new("0BaBcDeFgHiJkLmNoPqRsTuVwXyZ");
        assert_eq!(
            name_for_copy(id, &titles(Some("2024/03 report.pdf"), None)),
            "2024_03 report.pdf"
        );
        for unusable in ["", ".", ".."] {
            assert_eq!(name_for_copy(id, &titles(Some(unusable), None)), id);
        }
    }

    /// Locally the copy name is the name itself, so nothing changes for a local file —
    /// which is why the rule needs no branch on where the file lives.
    #[test]
    fn a_local_file_arrives_under_its_own_name() {
        let tmp = tempfile::TempDir::new().unwrap();
        let src = file(tmp.path(), "notes.txt", b"x");
        assert_eq!(arrival_name(&src, &crate::gfile::never()).unwrap(), "notes.txt");
    }

    /// GIO gives no copy name for a name that is not valid UTF-8, and its display name
    /// would be "bad\u{FFFD}.txt (invalid encoding)". The bytes have to survive as they are.
    #[test]
    fn a_name_in_a_broken_encoding_arrives_byte_for_byte() {
        use std::os::unix::ffi::OsStrExt;

        let tmp = tempfile::TempDir::new().unwrap();
        let name = OsStr::from_bytes(b"bad\xff.txt");
        let src = tmp.path().join(name);
        std::fs::write(&src, b"x").unwrap();
        let dst = dir(tmp.path(), "dst");

        assert_eq!(arrival_name(&src, &crate::gfile::never()).unwrap(), name);
        let plan =
            build_copy_plan(&[src], &dst, SymlinkMode::Preserve, &crate::gfile::never()).unwrap();
        assert_eq!(plan.file_pairs().next().unwrap().1, dst.join(name));
    }
}
