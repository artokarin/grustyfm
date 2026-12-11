// SPDX-License-Identifier: GPL-3.0-or-later

//! What a search of the tree asks for, and whether a file answers it.
//!
//! [`Fields`] is the search as the dialog holds it — what was typed, what was ticked — and
//! what the history keeps. [`Query`] is that read once, when the search starts: the masks
//! parsed, the sizes in bytes, the dates in unix seconds, "not older than a month" turned
//! into a day of the calendar. Everything here but [`file_contains`] is a plain function, so
//! the rules are unit tests; the walk itself is the panel's (`file_panel::search`), since
//! the rows it finds are built as a listing's are.

use gio::prelude::*;
use std::io::Read;
use std::path::{Path, PathBuf};
use tr::tr;

use crate::file_entry::EntryData;
use crate::file_panel::sorting::name_key;

/// How much of a file is read at a time when looking for text in it.
const BLOCK: usize = 64 * 1024;
/// A NUL byte this near the start makes a file binary, which a text search skips — as
/// `grep -I` does.
const BINARY_PROBE: usize = 8 * 1024;

/// The units a size is given in: the list's own, which counts in 1024s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SizeUnit {
    #[default]
    Kilobytes,
    Megabytes,
    Gigabytes,
}

impl SizeUnit {
    pub const ALL: [SizeUnit; 3] = [
        SizeUnit::Kilobytes,
        SizeUnit::Megabytes,
        SizeUnit::Gigabytes,
    ];

    pub fn bytes(self) -> u64 {
        match self {
            SizeUnit::Kilobytes => 1 << 10,
            SizeUnit::Megabytes => 1 << 20,
            SizeUnit::Gigabytes => 1 << 30,
        }
    }

    /// As the size column writes it.
    pub fn label(self) -> String {
        match self {
            SizeUnit::Kilobytes => tr!("file size unit" => "kB"),
            SizeUnit::Megabytes => tr!("file size unit" => "MB"),
            SizeUnit::Gigabytes => tr!("file size unit" => "GB"),
        }
    }
}

/// What "not older than" counts in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum AgeUnit {
    Minutes,
    Hours,
    #[default]
    Days,
    Weeks,
    Months,
    Years,
}

impl AgeUnit {
    pub const ALL: [AgeUnit; 6] = [
        AgeUnit::Minutes,
        AgeUnit::Hours,
        AgeUnit::Days,
        AgeUnit::Weeks,
        AgeUnit::Months,
        AgeUnit::Years,
    ];

    /// The unit after "not older than" and `n`, in the form the number asks for: "1 day",
    /// "5 days" — in Russian the genitive, hence the context.
    pub fn label(self, n: u32) -> String {
        match self {
            AgeUnit::Minutes => tr!("not older than" => "minute" | "minutes" % n),
            AgeUnit::Hours => tr!("not older than" => "hour" | "hours" % n),
            AgeUnit::Days => tr!("not older than" => "day" | "days" % n),
            AgeUnit::Weeks => tr!("not older than" => "week" | "weeks" % n),
            AgeUnit::Months => tr!("not older than" => "month" | "months" % n),
            AgeUnit::Years => tr!("not older than" => "year" | "years" % n),
        }
    }

    /// `now`, `n` of these back — by the calendar, so a month back from 31 March is the
    /// last day of February.
    fn back_from(self, now: &glib::DateTime, n: u32) -> Option<glib::DateTime> {
        let n = i32::try_from(n).ok()?;
        match self {
            AgeUnit::Minutes => now.add_minutes(-n),
            AgeUnit::Hours => now.add_hours(-n),
            AgeUnit::Days => now.add_days(-n),
            AgeUnit::Weeks => now.add_weeks(-n),
            AgeUnit::Months => now.add_months(-n),
            AgeUnit::Years => now.add_years(-n),
        }
        .ok()
    }
}

/// A day of the calendar, as the date picker gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Day {
    pub year: i32,
    pub month: i32,
    pub day: i32,
}

impl Day {
    /// Its first second, in the local time zone.
    pub fn start(self) -> Option<glib::DateTime> {
        glib::DateTime::from_local(self.year, self.month, self.day, 0, 0, 0.0).ok()
    }
}

/// When the files were last modified.
#[derive(Clone, Debug, PartialEq, Default)]
pub enum DateFields {
    #[default]
    Any,
    NotOlder {
        amount: u32,
        unit: AgeUnit,
    },
    /// Both days included; either may be left open.
    Between {
        from: Option<Day>,
        to: Option<Day>,
    },
}

/// A search as the dialog holds it.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct Fields {
    /// Masks, separated by `;`.
    pub names: String,
    /// Text the files have to contain; empty for none.
    pub text: String,
    pub case_sensitive: bool,
    pub hidden: bool,
    /// At least this much — none for no lower bound.
    pub min_size: Option<(u64, SizeUnit)>,
    /// At most this much.
    pub max_size: Option<(u64, SizeUnit)>,
    pub date: DateFields,
}

impl Fields {
    /// What the search is called where there is room for a few words: the back button's
    /// menu, the history of searches.
    pub fn describe(&self) -> String {
        let names = self.names.trim();
        let text = self.text.trim();
        match (names.is_empty(), text.is_empty()) {
            (false, true) => names.to_string(),
            (true, false) => tr!("containing \"{}\"", text),
            (false, false) => tr!("{} containing \"{}\"", names, text),
            (true, true) => tr!("all files"),
        }
    }

    /// The search, read for running from `root` at `now`; or why it cannot run.
    pub fn query(&self, root: PathBuf, now: &glib::DateTime) -> Result<Query, String> {
        let bytes = |bound: Option<(u64, SizeUnit)>| {
            bound
                .filter(|(amount, _)| *amount > 0)
                .map(|(amount, unit)| amount.saturating_mul(unit.bytes()))
        };
        let (min_size, max_size) = (bytes(self.min_size), bytes(self.max_size));
        if let (Some(min), Some(max)) = (min_size, max_size) {
            if min > max {
                return Err(tr!("The smallest size is larger than the largest"));
            }
        }

        let (modified_from, modified_to) = match &self.date {
            DateFields::Any => (None, None),
            DateFields::NotOlder { amount, unit } => {
                let since = unit
                    .back_from(now, *amount)
                    .ok_or_else(|| tr!("The date is out of range"))?;
                (Some(since.to_unix()), None)
            }
            DateFields::Between { from, to } => {
                if let (Some(from), Some(to)) = (from, to) {
                    if (from.year, from.month, from.day) > (to.year, to.month, to.day) {
                        return Err(tr!("The first date is after the last"));
                    }
                }
                let start = |day: &Day| day.start().map(|at| at.to_unix());
                // The last day whole: up to the second before the next one begins.
                let end = |day: &Day| {
                    day.start()
                        .and_then(|at| at.add_days(1).ok())
                        .map(|at| at.to_unix() - 1)
                };
                (from.as_ref().and_then(start), to.as_ref().and_then(end))
            }
        };

        let text = self.text.trim();
        Ok(Query {
            root,
            masks: parse_masks(&self.names),
            text: (!text.is_empty()).then(|| TextQuery {
                needle: text.to_string(),
                case_sensitive: self.case_sensitive,
            }),
            min_size,
            max_size,
            modified_from,
            modified_to,
            hidden: self.hidden,
        })
    }
}

/// Text to look for inside the files.
#[derive(Clone, Debug, PartialEq)]
pub struct TextQuery {
    pub needle: String,
    pub case_sensitive: bool,
}

/// A search, ready to run.
#[derive(Clone, Debug, PartialEq)]
pub struct Query {
    pub root: PathBuf,
    /// Any of them; none means any name.
    pub masks: Vec<Mask>,
    pub text: Option<TextQuery>,
    pub min_size: Option<u64>,
    pub max_size: Option<u64>,
    /// Unix seconds, both ends included.
    pub modified_from: Option<i64>,
    pub modified_to: Option<i64>,
    pub hidden: bool,
}

impl Query {
    /// Whether a name — as [`name_key`] lowers it — is one the search wants.
    pub fn matches_name(&self, key: &str) -> bool {
        self.masks.is_empty() || self.masks.iter().any(|mask| mask.matches(key))
    }

    /// Whether what is known of an entry without reading it fits: its kind, its size, its
    /// date. A size or a text asked for leaves out all but regular files: a folder has
    /// neither, and a FIFO or a device has no size and is not to be read — `open` on a
    /// FIFO waited for a writer for ever, and Stop could not end it.
    pub fn accepts(&self, entry: &EntryData) -> bool {
        let wants_files = self.text.is_some() || self.min_size.is_some() || self.max_size.is_some();
        if wants_files && !entry.is_file() {
            return false;
        }
        let size = entry.details.size;
        if self
            .min_size
            .is_some_and(|min| size.is_none_or(|size| size < min))
        {
            return false;
        }
        if self
            .max_size
            .is_some_and(|max| size.is_none_or(|size| size > max))
        {
            return false;
        }
        let modified = entry.details.modified;
        if self
            .modified_from
            .is_some_and(|from| modified.is_none_or(|at| at < from))
        {
            return false;
        }
        if self
            .modified_to
            .is_some_and(|to| modified.is_none_or(|at| at > to))
        {
            return false;
        }
        true
    }
}

/// One mask of the name field.
#[derive(Clone, Debug, PartialEq)]
pub enum Mask {
    /// With `*`, `?` or `[` in it: the whole name has to fit, as in a shell.
    Glob(Vec<char>),
    /// Anything else is a part of the name, as Total Commander takes `report` for
    /// `*report*`.
    Part(String),
}

impl Mask {
    /// `key` is the name lowered, as [`name_key`] does it.
    pub fn matches(&self, key: &str) -> bool {
        match self {
            Mask::Glob(pattern) => {
                let text: Vec<char> = key.chars().collect();
                glob_matches(pattern, &text)
            }
            Mask::Part(part) => key.contains(part.as_str()),
        }
    }
}

/// The masks in the name field: separated by `;`, case aside. Blank ones count for nothing,
/// so an empty field is any name.
pub fn parse_masks(text: &str) -> Vec<Mask> {
    masks_in(text, name_key)
}

/// The masks in `text` as they are written, case and all: matched against a name as it is,
/// they tell `A.txt` from `a.txt`.
pub fn masks_as_written(text: &str) -> Vec<Mask> {
    masks_in(text, str::to_string)
}

fn masks_in(text: &str, key: impl Fn(&str) -> String) -> Vec<Mask> {
    text.split(';')
        .map(str::trim)
        .filter(|mask| !mask.is_empty())
        .map(|mask| {
            let mask = key(mask);
            if mask.contains(['*', '?', '[']) {
                Mask::Glob(mask.chars().collect())
            } else {
                Mask::Part(mask)
            }
        })
        .collect()
}

/// A shell's matching: `*` any run of characters, `?` one, `[abc]`, `[a-z]` and `[!a-z]`
/// one of a set or not. A `[` that is never closed stands for itself.
fn glob_matches(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t) = (0, 0);
    // The last `*` met, and where in the text it was last made to stop.
    let mut star: Option<(usize, usize)> = None;
    while t < text.len() {
        if p < pattern.len() {
            match pattern[p] {
                '*' => {
                    star = Some((p, t));
                    p += 1;
                    continue;
                }
                '?' => {
                    p += 1;
                    t += 1;
                    continue;
                }
                '[' => match class(pattern, p, text[t]) {
                    Some((true, next)) => {
                        p = next;
                        t += 1;
                        continue;
                    }
                    Some((false, _)) => {}
                    None if text[t] == '[' => {
                        p += 1;
                        t += 1;
                        continue;
                    }
                    None => {}
                },
                c if c == text[t] => {
                    p += 1;
                    t += 1;
                    continue;
                }
                _ => {}
            }
        }
        // No match here: the last `*` takes one more character, if there was one.
        match star {
            Some((star_p, star_t)) => {
                star = Some((star_p, star_t + 1));
                p = star_p + 1;
                t = star_t + 1;
            }
            None => return false,
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Whether `c` is in the set that opens at `pattern[open]`, and where the pattern goes on
/// after it; `None` for a `[` that is never closed.
fn class(pattern: &[char], open: usize, c: char) -> Option<(bool, usize)> {
    let mut i = open + 1;
    let negated = matches!(pattern.get(i), Some('!' | '^'));
    if negated {
        i += 1;
    }
    let mut found = false;
    let mut first = true;
    loop {
        let &item = pattern.get(i)?;
        // A `]` straight after the opening is a member, not the end.
        if item == ']' && !first {
            return Some((found != negated, i + 1));
        }
        first = false;
        match (pattern.get(i + 1), pattern.get(i + 2)) {
            (Some('-'), Some(&last)) if last != ']' => {
                found |= (item..=last).contains(&c);
                i += 3;
            }
            _ => {
                found |= item == c;
                i += 1;
            }
        }
    }
}

/// Finds a piece of text in what a file holds.
pub struct TextMatcher {
    regex: regex::bytes::Regex,
    /// How much of a block is kept for the next, so that text across the join is found:
    /// the longest the needle can be in bytes, case folded.
    overlap: usize,
}

impl TextMatcher {
    pub fn new(query: &TextQuery) -> Self {
        let regex = regex::bytes::RegexBuilder::new(&regex::escape(&query.needle))
            .case_insensitive(!query.case_sensitive)
            .build()
            .expect("an escaped literal is a valid pattern");
        TextMatcher {
            regex,
            // A character is at most four bytes in UTF-8, and case folding maps one to one.
            overlap: query.needle.chars().count() * 4,
        }
    }

    /// Whether `reader` holds the text. A binary file never does; neither does one the
    /// search was stopped in.
    pub fn find_in(
        &self,
        mut reader: impl Read,
        cancellable: &gio::Cancellable,
    ) -> std::io::Result<bool> {
        let mut block = vec![0u8; BLOCK];
        let mut window: Vec<u8> = Vec::with_capacity(BLOCK + self.overlap);
        let mut first = true;
        loop {
            if cancellable.is_cancelled() {
                return Ok(false);
            }
            let read = read_full(&mut reader, &mut block)?;
            if read == 0 {
                return Ok(false);
            }
            if first {
                if block[..read.min(BINARY_PROBE)].contains(&0) {
                    return Ok(false);
                }
                first = false;
            }
            window.extend_from_slice(&block[..read]);
            if self.regex.is_match(&window) {
                return Ok(true);
            }
            let keep = self.overlap.min(window.len());
            window.drain(..window.len() - keep);
        }
    }
}

/// Reads until `buffer` is full or the file ends: a share hands a block back in pieces, and
/// the binary probe wants the first 8 KB whole.
fn read_full(reader: &mut impl Read, buffer: &mut [u8]) -> std::io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match reader.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Whether the file at `path` holds the text. One that cannot be read does not, nor does one
/// that is no regular file by the time it is opened.
///
/// A file on a server is read through GIO, from its backend, as every operation on one is;
/// one on this machine — an archive's too, over its FUSE mount — by [`open_regular`].
pub fn file_contains(path: &Path, matcher: &TextMatcher, cancellable: &gio::Cancellable) -> bool {
    let found = if crate::remote::is_remote(path) {
        crate::gfile::file(path)
            .read(Some(cancellable))
            .map_err(crate::gfile::to_io)
            .and_then(|stream| {
                matcher.find_in(
                    GioReader {
                        stream,
                        cancellable: cancellable.clone(),
                    },
                    cancellable,
                )
            })
    } else {
        open_regular(path).and_then(|file| matcher.find_in(file, cancellable))
    };
    found.unwrap_or(false)
}

/// Opens a file of this machine's for reading — if it is still a regular file. The walk
/// asked what it was (`Query::accepts`), but what is there may have changed since, and a
/// FIFO's `open` waits for a writer for ever: so it is opened without waiting, looked at,
/// and only a regular file read, as usual, waiting. `O_NOCTTY`, or a terminal opened would
/// become this process's own; `O_NOATIME` where the file is ours, so that looking does not
/// change the "Accessed" column.
fn open_regular(path: &Path) -> std::io::Result<std::fs::File> {
    use std::os::unix::fs::OpenOptionsExt;
    use std::os::unix::io::AsRawFd;

    let open = |flags| {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(flags | libc::O_NONBLOCK | libc::O_NOCTTY)
            .open(path)
    };
    let file = open(libc::O_NOATIME).or_else(|_| open(0))?;
    if !file.metadata()?.file_type().is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "not a regular file",
        ));
    }
    // A regular file never keeps a read waiting, but a FUSE daemon is told the flags and may
    // take them at their word.
    let fd = file.as_raw_fd();
    // SAFETY: plain fcntl calls on a descriptor the file owns and keeps open.
    let waiting = unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        flags >= 0 && libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) == 0
    };
    if !waiting {
        return Err(std::io::Error::last_os_error());
    }
    Ok(file)
}

/// A GIO stream as a `Read`, with a cancellable that reaches the backend.
struct GioReader {
    stream: gio::FileInputStream,
    cancellable: gio::Cancellable,
}

impl Read for GioReader {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.stream
            .read(buffer, Some(&self.cancellable))
            .map_err(crate::gfile::to_io)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::file_entry::Details;

    fn masks(text: &str) -> Query {
        Fields {
            names: text.to_string(),
            ..Fields::default()
        }
        .query(PathBuf::from("/"), &glib::DateTime::now_local().unwrap())
        .unwrap()
    }

    fn finds(names: &str, name: &str) -> bool {
        masks(names).matches_name(&name_key(name))
    }

    #[test]
    fn a_mask_with_a_wildcard_fits_the_whole_name() {
        assert!(finds("*.rs", "main.rs"));
        assert!(!finds("*.rs", "main.rs.bak"));
        assert!(finds("m?in.*", "main.rs"));
        assert!(!finds("m?in.*", "mn.rs"));
        assert!(finds("*", "anything"));
        assert!(finds("a*b*c", "a-x-b-y-c"));
        assert!(!finds("a*b*c", "a-x-c-y-b"));
    }

    #[test]
    fn a_mask_without_one_is_a_part_of_the_name() {
        assert!(finds("port", "report.txt"));
        assert!(finds("REPORT", "Report.txt"));
        assert!(!finds("port", "main.rs"));
    }

    #[test]
    fn case_is_aside_in_every_alphabet() {
        assert!(finds("*.TXT", "notes.txt"));
        assert!(finds("отчёт", "Годовой ОТЧЁТ.odt"));
        assert!(finds("Я*", "ящик"));
    }

    #[test]
    fn masks_are_separated_by_semicolons_and_blank_ones_count_for_nothing() {
        assert!(finds("*.rs; *.toml", "Cargo.toml"));
        assert!(finds("*.rs;;", "main.rs"));
        assert!(!finds("*.rs; *.toml", "README.md"));
        assert!(finds("", "whatever"));
        assert!(finds(" ; ", "whatever"));
    }

    #[test]
    fn a_set_matches_one_character_of_it() {
        assert!(finds("file[0-9].txt", "file7.txt"));
        assert!(!finds("file[0-9].txt", "filex.txt"));
        assert!(finds("file[!0-9].txt", "filex.txt"));
        assert!(finds("[]]x", "]x"));
        assert!(finds("a[bc]d", "acd"));
        assert!(!finds("a[bc]d", "aed"));
    }

    #[test]
    fn a_bracket_never_closed_stands_for_itself() {
        assert!(finds("[draft*", "[draft] notes"));
        assert!(!finds("[draft*", "draft notes"));
    }

    fn file(size: Option<u64>, modified: Option<i64>) -> EntryData {
        EntryData {
            details: Details {
                size,
                modified,
                ..Details::default()
            },
            ..EntryData::default()
        }
    }

    fn folder() -> EntryData {
        EntryData {
            is_dir: true,
            ..EntryData::default()
        }
    }

    fn query(fields: Fields) -> Query {
        let now = glib::DateTime::from_local(2026, 3, 31, 12, 0, 0.0).unwrap();
        fields.query(PathBuf::from("/"), &now).unwrap()
    }

    #[test]
    fn sizes_are_counted_in_1024s_and_both_bounds_are_included() {
        let between = query(Fields {
            min_size: Some((1, SizeUnit::Kilobytes)),
            max_size: Some((2, SizeUnit::Kilobytes)),
            ..Fields::default()
        });
        assert!(!between.accepts(&file(Some(1023), None)));
        assert!(between.accepts(&file(Some(1024), None)));
        assert!(between.accepts(&file(Some(2048), None)));
        assert!(!between.accepts(&file(Some(2049), None)));
        assert_eq!(
            query(Fields {
                min_size: Some((3, SizeUnit::Gigabytes)),
                ..Fields::default()
            })
            .min_size,
            Some(3 << 30)
        );
    }

    #[test]
    fn a_size_of_nothing_is_no_bound() {
        let open = query(Fields {
            min_size: Some((0, SizeUnit::Megabytes)),
            max_size: Some((0, SizeUnit::Megabytes)),
            ..Fields::default()
        });
        assert_eq!((open.min_size, open.max_size), (None, None));
        assert!(open.accepts(&folder()));
    }

    #[test]
    fn a_size_or_a_text_leaves_folders_out_and_a_name_alone_does_not() {
        assert!(query(Fields {
            names: "*".into(),
            ..Fields::default()
        })
        .accepts(&folder()));
        let sized = query(Fields {
            min_size: Some((1, SizeUnit::Kilobytes)),
            ..Fields::default()
        });
        assert!(!sized.accepts(&folder()));
        let text = query(Fields {
            text: "needle".into(),
            ..Fields::default()
        });
        assert!(!text.accepts(&folder()));
        let broken = EntryData {
            is_broken: true,
            ..file(None, None)
        };
        assert!(!text.accepts(&broken));
    }

    /// A FIFO, a socket or a device is no file to read or to measure: `open` on a FIFO
    /// waited for a writer for ever. A place that keeps no modes has none of them.
    #[test]
    fn a_size_or_a_text_takes_regular_files_only() {
        let of_kind = |kind| EntryData {
            details: Details {
                mode: Some(kind | 0o644),
                ..Details::default()
            },
            ..EntryData::default()
        };
        let text = query(Fields {
            text: "needle".into(),
            ..Fields::default()
        });
        let sized = query(Fields {
            max_size: Some((1, SizeUnit::Kilobytes)),
            ..Fields::default()
        });
        for kind in [libc::S_IFIFO, libc::S_IFCHR, libc::S_IFBLK, libc::S_IFSOCK] {
            assert!(!text.accepts(&of_kind(kind)), "{kind:o} taken for the text");
            assert!(!sized.accepts(&of_kind(kind)), "{kind:o} taken for the size");
        }
        assert!(text.accepts(&of_kind(libc::S_IFREG)));
        assert!(text.accepts(&file(Some(3), None)), "no mode known");
        let named = query(Fields {
            names: "*".into(),
            ..Fields::default()
        });
        assert!(named.accepts(&of_kind(libc::S_IFIFO)), "a name alone finds anything");
    }

    #[test]
    fn the_smallest_size_may_not_be_larger_than_the_largest() {
        let fields = Fields {
            min_size: Some((2, SizeUnit::Megabytes)),
            max_size: Some((1, SizeUnit::Megabytes)),
            ..Fields::default()
        };
        assert!(fields
            .query(PathBuf::from("/"), &glib::DateTime::now_local().unwrap())
            .is_err());
    }

    #[test]
    fn not_older_counts_back_by_the_calendar() {
        let month = query(Fields {
            date: DateFields::NotOlder {
                amount: 1,
                unit: AgeUnit::Months,
            },
            ..Fields::default()
        });
        // A month back from noon on 31 March is noon on the last day of February.
        let since = glib::DateTime::from_local(2026, 2, 28, 12, 0, 0.0)
            .unwrap()
            .to_unix();
        assert_eq!(month.modified_from, Some(since));
        assert!(month.accepts(&file(Some(1), Some(since))));
        assert!(!month.accepts(&file(Some(1), Some(since - 1))));
        assert!(!month.accepts(&file(Some(1), None)));

        let hours = query(Fields {
            date: DateFields::NotOlder {
                amount: 3,
                unit: AgeUnit::Hours,
            },
            ..Fields::default()
        });
        let at_nine = glib::DateTime::from_local(2026, 3, 31, 9, 0, 0.0)
            .unwrap()
            .to_unix();
        assert_eq!(hours.modified_from, Some(at_nine));
    }

    #[test]
    fn between_two_days_takes_both_days_whole() {
        let day = |day| {
            Some(Day {
                year: 2026,
                month: 3,
                day,
            })
        };
        let between = query(Fields {
            date: DateFields::Between {
                from: day(10),
                to: day(12),
            },
            ..Fields::default()
        });
        let at = |day, hour, minute, second: f64| {
            glib::DateTime::from_local(2026, 3, day, hour, minute, second)
                .unwrap()
                .to_unix()
        };
        assert!(!between.accepts(&file(Some(1), Some(at(9, 23, 59, 59.0)))));
        assert!(between.accepts(&file(Some(1), Some(at(10, 0, 0, 0.0)))));
        assert!(between.accepts(&file(Some(1), Some(at(12, 23, 59, 59.0)))));
        assert!(!between.accepts(&file(Some(1), Some(at(13, 0, 0, 0.0)))));

        let since = query(Fields {
            date: DateFields::Between {
                from: day(10),
                to: None,
            },
            ..Fields::default()
        });
        assert_eq!(since.modified_to, None);
        assert!(since.accepts(&file(Some(1), Some(at(30, 0, 0, 0.0)))));
    }

    #[test]
    fn the_first_day_may_not_be_after_the_last() {
        let day = |day| {
            Some(Day {
                year: 2026,
                month: 3,
                day,
            })
        };
        let fields = Fields {
            date: DateFields::Between {
                from: day(12),
                to: day(10),
            },
            ..Fields::default()
        };
        assert!(fields
            .query(PathBuf::from("/"), &glib::DateTime::now_local().unwrap())
            .is_err());
    }

    #[test]
    fn a_search_is_described_by_what_was_typed() {
        let fields = |names: &str, text: &str| Fields {
            names: names.into(),
            text: text.into(),
            ..Fields::default()
        };
        assert_eq!(fields("*.rs", "").describe(), "*.rs");
        assert_eq!(fields("", "todo").describe(), "containing \"todo\"");
        assert_eq!(
            fields("*.rs", "todo").describe(),
            "*.rs containing \"todo\""
        );
        assert_eq!(fields(" ", "").describe(), "all files");
    }

    fn contains(content: &[u8], needle: &str, case_sensitive: bool) -> bool {
        let matcher = TextMatcher::new(&TextQuery {
            needle: needle.to_string(),
            case_sensitive,
        });
        matcher.find_in(content, &gio::Cancellable::new()).unwrap()
    }

    #[test]
    fn text_is_found_case_aside_unless_asked_otherwise() {
        assert!(contains(b"fn main() {}", "MAIN", false));
        assert!(!contains(b"fn main() {}", "MAIN", true));
        assert!(contains(b"fn main() {}", "main", true));
        assert!(contains("Привет, МИР".as_bytes(), "мир", false));
        assert!(!contains(b"nothing here", "needle", false));
    }

    #[test]
    fn text_across_two_blocks_is_found() {
        for split in [BLOCK - 3, BLOCK - 1, BLOCK, BLOCK + 1] {
            let mut content = vec![b'x'; split];
            content.extend_from_slice("ИГОЛКА".as_bytes());
            content.extend_from_slice(&vec![b'y'; BLOCK]);
            assert!(contains(&content, "иголка", false), "split at {split}");
        }
    }

    #[test]
    fn text_deep_in_a_large_file_is_found() {
        let mut content = vec![b'.'; 5 * BLOCK + 123];
        content.extend_from_slice(b"needle");
        assert!(contains(&content, "needle", true));
    }

    #[test]
    fn a_binary_file_holds_no_text() {
        let mut content = b"needle".to_vec();
        content.push(0);
        assert!(!contains(&content, "needle", false));
        // A NUL past the probe does not make it binary.
        let mut late = vec![b' '; BINARY_PROBE + 10];
        late.push(0);
        late.extend_from_slice(b"needle");
        assert!(contains(&late, "needle", false));
    }

    #[test]
    fn a_stopped_search_finds_nothing() {
        let matcher = TextMatcher::new(&TextQuery {
            needle: "needle".into(),
            case_sensitive: false,
        });
        let cancellable = gio::Cancellable::new();
        cancellable.cancel();
        assert!(!matcher.find_in(&b"needle"[..], &cancellable).unwrap());
    }

    #[test]
    fn a_file_on_disk_is_read_and_one_not_there_holds_nothing() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("a.txt");
        std::fs::write(&path, "some needle here").unwrap();
        let matcher = TextMatcher::new(&TextQuery {
            needle: "Needle".into(),
            case_sensitive: false,
        });
        let cancellable = gio::Cancellable::new();
        assert!(file_contains(&path, &matcher, &cancellable));
        assert!(!file_contains(
            &tmp.path().join("gone"),
            &matcher,
            &cancellable
        ));
    }

    /// Whatever stands where a file was by the time it is opened: a FIFO is opened without
    /// waiting for a writer, and not read. Run on a thread of its own, so that a wait for
    /// ever fails the test rather than hangs it.
    #[test]
    fn a_fifo_is_not_waited_on() {
        let tmp = tempfile::TempDir::new().unwrap();
        let fifo = tmp.path().join("pipe.txt");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        // SAFETY: a valid, NUL-terminated path.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o644) }, 0);
        let (done, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let matcher = TextMatcher::new(&TextQuery {
                needle: "needle".into(),
                case_sensitive: false,
            });
            done.send(file_contains(&fifo, &matcher, &gio::Cancellable::new())).ok();
        });
        let found = answer
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the FIFO was waited on");
        assert!(!found);
    }
}
