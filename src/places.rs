//! The places the panels have been to: what the path entry suggests, and what the history
//! window lists.
//!
//! A place is remembered by where it leads and by what it is called. `location` is what
//! [`crate::location::interpret`] takes back — a local path, a share's real URI (on Google
//! Drive made of ids), or a folder inside an archive as the entry shows it, which the entry
//! knows how to open. `title` is the text the entry shows for it, Drive titles and all: that
//! is what the user types, so that is what is searched.
//!
//! Places are ranked as Firefox ranks its history, by *frecency*: each of the last ten
//! visits counts for less the older it is, and the sum is scaled up to the number of visits
//! there have ever been. Old visits fade by themselves, so nothing has to age the list; it is
//! only kept to [`MAX_PLACES`], and what goes is what ranks lowest — old and visited once.
//!
//! A word typed with no slash in it is searched as zoxide searches: the words have to appear
//! in the path in that order, and the last one in the folder's own name. Otherwise `home`
//! would bring up every place under it.
//!
//! The history is kept in `$XDG_STATE_HOME/grustyfm/history`, written a moment after it
//! changes and at exit. It is held only while the `save-history` setting is on: turned off,
//! the history is erased, file and memory alike, and nothing is recorded until it is turned
//! back on.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tr::tr;
use tracing::warn;

/// The GSettings key that keeps the history.
pub const SAVE_KEY: &str = "save-history";

/// How many places are kept at most.
const MAX_PLACES: usize = 1000;

/// How many visits of a place are kept to rank it by — as many as Firefox samples.
const MAX_RECENT: usize = 10;

/// How long the file waits after a change before it is written: walking down a tree is a
/// visit per step, and one write covers them all.
const SAVE_DELAY: Duration = Duration::from_secs(2);

/// What the file holds: its format's version, then `(location, title, visits, recent)` per
/// place. The version is what lets a later format tell an old file from a broken one.
const FILE_TYPE: &str = "(ua(ssuax))";
const FILE_VERSION: u32 = 1;

const DAY: i64 = 24 * 60 * 60;

/// One place, and when it was visited.
#[derive(Debug, Clone, PartialEq)]
pub struct Place {
    pub location: String,
    pub title: String,
    /// Every visit there has been.
    pub visits: u32,
    /// The latest visits in unix seconds, oldest first, at most [`MAX_RECENT`].
    pub recent: Vec<i64>,
}

impl Place {
    /// When it was last visited, in unix seconds.
    pub fn last_visit(&self) -> i64 {
        self.recent.last().copied().unwrap_or(0)
    }

    /// What it is called on its own: its folder's name, or the server at a share's top.
    pub fn name(&self) -> String {
        let trimmed = self.title.trim_end_matches('/');
        match trimmed.rfind('/') {
            Some(slash) if slash + 1 < trimmed.len() => trimmed[slash + 1..].to_owned(),
            // "/" over "/" says nothing; the volumes dropdown's name for it does.
            _ if trimmed.is_empty() => tr!("Filesystem root"),
            _ => trimmed.to_owned(),
        }
    }

    /// How highly it ranks at `now`: Firefox's frecency, without its bonuses for how a page
    /// was reached — a folder is reached one way.
    pub fn frecency(&self, now: i64) -> f64 {
        if self.recent.is_empty() {
            return 0.0;
        }
        let sampled: f64 = self.recent.iter().map(|&at| weight(now - at)).sum();
        sampled * f64::from(self.visits) / self.recent.len() as f64
    }
}

/// What one visit is worth, by its age in seconds — Firefox's buckets.
fn weight(age: i64) -> f64 {
    match age / DAY {
        days if days < 4 => 100.0,
        days if days < 14 => 70.0,
        days if days < 31 => 50.0,
        days if days < 90 => 30.0,
        _ => 10.0,
    }
}

/// The places, in the order they were first visited.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Places {
    list: Vec<Place>,
}

impl Places {
    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Place> {
        self.list.iter()
    }

    /// Notes a visit. The title is the latest one: on Drive a folder can be renamed, and
    /// its title is learnt again by the time it is visited.
    pub fn visit(&mut self, location: &str, title: &str, now: i64) {
        if let Some(place) = self.list.iter_mut().find(|place| place.location == location) {
            place.title = title.to_owned();
            place.visits = place.visits.saturating_add(1);
            place.recent.push(now);
            if place.recent.len() > MAX_RECENT {
                place.recent.remove(0);
            }
            return;
        }

        self.list.push(Place {
            location: location.to_owned(),
            title: title.to_owned(),
            visits: 1,
            recent: vec![now],
        });
        if self.list.len() > MAX_PLACES {
            self.evict_one(now);
        }
    }

    /// Drops the place that ranks lowest — never the one just visited, which is last.
    fn evict_one(&mut self, now: i64) {
        let candidates = &self.list[..self.list.len() - 1];
        let lowest = candidates
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| a.frecency(now).total_cmp(&b.frecency(now)))
            .map(|(index, _)| index);
        if let Some(index) = lowest {
            self.list.remove(index);
        }
    }

    /// Forgets one place. `true` if it was there.
    pub fn forget(&mut self, location: &str) -> bool {
        let before = self.list.len();
        self.list.retain(|place| place.location != location);
        self.list.len() != before
    }

    pub fn clear(&mut self) {
        self.list.clear();
    }

    /// Every place, highest frecency first.
    #[cfg(test)]
    pub fn ranked(&self, now: i64) -> Vec<&Place> {
        let mut ranked: Vec<&Place> = self.list.iter().collect();
        ranked.sort_by(|a, b| b.frecency(now).total_cmp(&a.frecency(now)));
        ranked
    }

    /// The places that words typed with no slash in them mean, highest frecency first.
    /// See [`words_match`].
    pub fn search_words(&self, text: &str, now: i64) -> Vec<&Place> {
        let words: Vec<String> = text.split_whitespace().map(str::to_lowercase).collect();
        if words.is_empty() {
            return Vec::new();
        }
        let mut found: Vec<&Place> = self
            .list
            .iter()
            .filter(|place| words_match(&place.title, &words))
            .collect();
        found.sort_by(|a, b| b.frecency(now).total_cmp(&a.frecency(now)));
        found
    }

    /// The places whose title begins with `prefix`, without regard to case, highest
    /// frecency first.
    pub fn under(&self, prefix: &str, now: i64) -> Vec<&Place> {
        let prefix = prefix.to_lowercase();
        let mut found: Vec<&Place> = self
            .list
            .iter()
            .filter(|place| place.title.to_lowercase().starts_with(&prefix))
            .collect();
        found.sort_by(|a, b| b.frecency(now).total_cmp(&a.frecency(now)));
        found
    }

    /// The folder in `folder` to write out for a name begun as `start`: of the folders in
    /// it whose name begins so, without regard to case, the one most visited — itself or
    /// anywhere below it — in its own spelling.
    ///
    /// Summed over what lies below, because that is the question being asked: typing
    /// `/home/u/pr` means "where do I go in here", and the folder visited only on the way to
    /// a deeper one is still the way there. `None` when nothing visited begins so — or when
    /// `start` is already the whole name, where there is nothing left to write.
    pub fn autofill_child(&self, folder: &str, start: &str, now: i64) -> Option<String> {
        if start.is_empty() {
            return None;
        }
        let prefix = format!("{}/", folder.trim_end_matches('/')).to_lowercase();
        let start = start.to_lowercase();

        let mut children: Vec<(String, f64)> = Vec::new();
        for place in &self.list {
            let Some(rest) = strip_prefix_ignoring_case(&place.title, &prefix) else {
                continue;
            };
            let Some(child) = rest.split('/').next().filter(|child| !child.is_empty()) else {
                continue;
            };
            if !child.to_lowercase().starts_with(&start) {
                continue;
            }
            match children.iter_mut().find(|(name, _)| name == child) {
                Some((_, sum)) => *sum += place.frecency(now),
                None => children.push((child.to_owned(), place.frecency(now))),
            }
        }

        let (best, _) = children
            .into_iter()
            .max_by(|(_, a), (_, b)| a.total_cmp(b))?;
        (best.to_lowercase() != start).then_some(best)
    }

    /// The text of the file.
    pub fn serialize(&self) -> String {
        let places: Vec<(String, String, u32, Vec<i64>)> = self
            .list
            .iter()
            .map(|place| {
                (
                    place.location.clone(),
                    place.title.clone(),
                    place.visits,
                    place.recent.clone(),
                )
            })
            .collect();
        (FILE_VERSION, places).to_variant().print(false).to_string()
    }

    /// Reads the text of the file back.
    pub fn parse(text: &str) -> Result<Self, String> {
        let ty = glib::VariantTy::new(FILE_TYPE).map_err(|error| error.to_string())?;
        let variant = glib::Variant::parse(Some(ty), text).map_err(|error| error.to_string())?;
        let (version, places) = variant
            .get::<(u32, Vec<(String, String, u32, Vec<i64>)>)>()
            .ok_or_else(|| format!("not of the type {FILE_TYPE}"))?;
        if version != FILE_VERSION {
            return Err(format!("version {version}, not {FILE_VERSION}"));
        }

        // A file written by hand may name a place twice; the first one stands.
        let mut seen = std::collections::HashSet::new();
        let list = places
            .into_iter()
            .filter(|(location, ..)| seen.insert(location.clone()))
            .map(|(location, title, visits, mut recent)| {
                recent.sort_unstable();
                if recent.len() > MAX_RECENT {
                    recent.drain(..recent.len() - MAX_RECENT);
                }
                Place {
                    location,
                    title,
                    visits: visits.max(recent.len() as u32),
                    recent,
                }
            })
            .filter(|place| !place.recent.is_empty())
            .collect();
        Ok(Self { list })
    }
}

/// Whether `words`, lower-cased, mean `title`: each appears in it after the one before, and
/// the last one in its last component.
///
/// zoxide's rule. Firefox matches a word anywhere, and that suits pages, which have titles
/// of their own; a folder's path holds every folder above it, so `home` would match every
/// place there is.
fn words_match(title: &str, words: &[String]) -> bool {
    word_match_ranges(title, words).is_some()
}

/// Where `words` matched `title` by the rule of [`words_match`], in characters `(from,
/// to)` — the first place each could go — or `None` where they do not. What the path entry
/// draws in bold.
pub fn word_match_ranges(title: &str, words: &[String]) -> Option<Vec<(usize, usize)>> {
    let (last, before) = words.split_last()?;
    let starts: Vec<usize> = title.char_indices().map(|(byte, _)| byte).collect();
    // The first place at or after character `from` where `word` is, in characters.
    let find = |word: &str, from: usize| {
        let wanted = word.to_lowercase();
        (from..starts.len()).find_map(|at| {
            let rest = &title[starts[at]..];
            strip_prefix_ignoring_case(rest, &wanted)
                .map(|after| (at, at + rest.chars().count() - after.chars().count()))
        })
    };

    let mut ranges = Vec::with_capacity(words.len());
    let mut from = 0;
    for word in before {
        let found = find(word, from)?;
        from = found.1;
        ranges.push(found);
    }

    let trimmed = title.trim_end_matches('/');
    let name_starts = trimmed
        .rfind('/')
        .map_or(0, |slash| trimmed[..slash].chars().count() + 1);
    let found = find(last, from.max(name_starts))?;
    (found.1 <= trimmed.chars().count()).then(|| {
        ranges.push(found);
        ranges
    })
}

/// `text` without `prefix`, which is already lower-cased, if it begins so in any case.
pub(crate) fn strip_prefix_ignoring_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    let mut rest = text;
    let mut wanted = prefix;
    while !wanted.is_empty() {
        let mut chars = rest.chars();
        let next = chars.next()?;
        let lower: String = next.to_lowercase().collect();
        wanted = wanted.strip_prefix(lower.as_str())?;
        rest = chars.as_str();
    }
    Some(rest)
}

// === Where a path is remembered as ===

/// What to remember `path` by: `(location, title)`, or `None` for a path the entry could not
/// take back — one that is not UTF-8, or on a share that has gone.
pub fn remembered_as(path: &Path) -> Option<(String, String)> {
    let title = crate::utils::format_path_for_display(path);
    let location = if crate::archive::is_inside(path) {
        // As the entry shows it: `/home/u/backup.zip/inner`, which opens the archive.
        title.clone()
    } else if crate::remote::is_remote(path) {
        crate::remote::uri_of(path)?
    } else {
        path.to_str()?.to_owned()
    };
    Some((location, title))
}

// === The history of this process ===

/// The history as this process holds it.
#[derive(Default)]
struct Store {
    places: Places,
    /// Whether the setting keeps a history at all.
    enabled: bool,
    /// The write waiting for its moment.
    save_pending: Option<glib::SourceId>,
}

thread_local! {
    // Main thread only: every visit is recorded from a read's completion, every question is
    // asked by the path entry or the history window, and all of those run on it.
    static STORE: RefCell<Store> = RefCell::default();
}

/// The file the history is kept in.
fn history_file() -> PathBuf {
    glib::user_state_dir().join("grustyfm").join("history")
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs() as i64)
}

/// Reads the history in, and follows the setting from now on. Once, from the window.
pub fn load(settings: &gio::Settings) {
    apply_setting(settings.boolean(SAVE_KEY), true);
    settings.connect_changed(Some(SAVE_KEY), |settings, _| {
        apply_setting(settings.boolean(SAVE_KEY), false);
    });
}

fn apply_setting(enabled: bool, starting: bool) {
    STORE.with_borrow_mut(|store| {
        store.enabled = enabled;
        if enabled {
            if starting {
                store.places = read_file();
            }
            return;
        }
        // Not kept at all: neither here nor on the disk.
        store.places.clear();
        if let Some(pending) = store.save_pending.take() {
            pending.remove();
        }
    });
    if !enabled {
        remove_file();
    }
}

fn read_file() -> Places {
    let file = history_file();
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Places::default(),
        Err(error) => {
            warn!(file = %file.display(), %error, "The history could not be read");
            return Places::default();
        }
    };
    Places::parse(&text).unwrap_or_else(|error| {
        warn!(file = %file.display(), %error, "The history is not readable; starting afresh");
        Places::default()
    })
}

/// Whether there is a history being kept.
pub fn enabled() -> bool {
    STORE.with_borrow(|store| store.enabled)
}

/// Notes that a panel has gone to `path`.
pub fn record(path: &Path) {
    if !enabled() {
        return;
    }
    let Some((location, title)) = remembered_as(path) else {
        return;
    };
    STORE.with_borrow_mut(|store| store.places.visit(&location, &title, now()));
    save_soon();
}

/// Answers a question about the history, without copying it.
pub fn with<R>(question: impl FnOnce(&Places, i64) -> R) -> R {
    STORE.with_borrow(|store| question(&store.places, now()))
}

/// Forgets one place, because the user said to.
pub fn forget(location: &str) {
    let forgotten = STORE.with_borrow_mut(|store| store.places.forget(location));
    if forgotten {
        save_soon();
    }
}

/// Forgets every place.
pub fn clear() {
    STORE.with_borrow_mut(|store| store.places.clear());
    save_soon();
}

/// Writes the history now if a write is waiting. At exit.
pub fn flush() {
    let pending = STORE.with_borrow_mut(|store| store.save_pending.take());
    if let Some(pending) = pending {
        pending.remove();
        save();
    }
}

fn save_soon() {
    STORE.with_borrow_mut(|store| {
        if store.save_pending.is_some() || !store.enabled {
            return;
        }
        store.save_pending = Some(glib::timeout_add_local_once(SAVE_DELAY, || {
            STORE.with_borrow_mut(|store| store.save_pending = None);
            save();
        }));
    });
}

fn save() {
    let (enabled, text) = STORE.with_borrow(|store| {
        let text = (!store.places.is_empty()).then(|| store.places.serialize());
        (store.enabled, text)
    });
    if !enabled {
        return;
    }
    let Some(text) = text else {
        remove_file();
        return;
    };

    let file = history_file();
    if let Some(dir) = file.parent() {
        if let Err(error) = std::fs::create_dir_all(dir) {
            warn!(dir = %dir.display(), %error, "The history could not be saved");
            return;
        }
    }
    // Written aside and renamed into place: a crash halfway leaves the old history.
    if let Err(error) = glib::file_set_contents(&file, text.as_bytes()) {
        warn!(file = %file.display(), %error, "The history could not be saved");
    }
}

fn remove_file() {
    let file = history_file();
    match std::fs::remove_file(&file) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => warn!(file = %file.display(), %error, "The history could not be removed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    fn places(visits: &[(&str, i64)]) -> Places {
        let mut places = Places::default();
        for (location, at) in visits {
            places.visit(location, location, *at);
        }
        places
    }

    fn titles(found: &[&Place]) -> Vec<String> {
        found.iter().map(|place| place.title.clone()).collect()
    }

    #[test]
    fn a_recent_visit_counts_for_more_than_an_old_one() {
        let recent = places(&[("/recent", NOW - DAY)]);
        let old = places(&[("/old", NOW - 100 * DAY)]);
        assert_eq!(recent.list[0].frecency(NOW), 100.0);
        assert_eq!(old.list[0].frecency(NOW), 10.0);
    }

    #[test]
    fn visits_add_up() {
        let places = places(&[("/a", NOW), ("/a", NOW), ("/b", NOW)]);
        assert_eq!(places.len(), 2);
        assert_eq!(places.list[0].visits, 2);
        assert_eq!(titles(&places.ranked(NOW)), ["/a", "/b"]);
    }

    /// Only the last ten are sampled, and they stand for all of them.
    #[test]
    fn many_visits_are_sampled_by_the_last_ten() {
        let mut places = Places::default();
        for _ in 0..30 {
            places.visit("/a", "/a", NOW - 200 * DAY);
        }
        for _ in 0..10 {
            places.visit("/a", "/a", NOW);
        }
        let place = &places.list[0];
        assert_eq!(place.visits, 40);
        assert_eq!(place.recent.len(), MAX_RECENT);
        assert_eq!(place.frecency(NOW), 100.0 * 10.0 * 40.0 / 10.0);
    }

    #[test]
    fn a_title_follows_the_latest_visit() {
        let mut places = Places::default();
        places.visit("google-drive://u/1abc", "google-drive://u/Old", NOW);
        places.visit("google-drive://u/1abc", "google-drive://u/New", NOW);
        assert_eq!(places.list[0].title, "google-drive://u/New");
    }

    #[test]
    fn the_lowest_ranked_place_makes_room() {
        let mut places = Places::default();
        for i in 0..MAX_PLACES {
            // One old place, the rest recent.
            let at = if i == 7 { NOW - 365 * DAY } else { NOW };
            places.visit(&format!("/p{i}"), &format!("/p{i}"), at);
        }
        places.visit("/new", "/new", NOW);
        assert_eq!(places.len(), MAX_PLACES);
        assert!(!places.iter().any(|place| place.location == "/p7"));
        assert!(places.iter().any(|place| place.location == "/new"));
    }

    #[test]
    fn the_new_place_is_never_the_one_to_go() {
        let mut places = Places::default();
        for i in 0..MAX_PLACES {
            places.visit(&format!("/p{i}"), &format!("/p{i}"), NOW);
        }
        // Older than all of them, so the lowest — and still kept.
        places.visit("/old", "/old", NOW - 365 * DAY);
        assert!(places.iter().any(|place| place.location == "/old"));
    }

    #[test]
    fn forgetting_and_clearing() {
        let mut places = places(&[("/a", NOW), ("/b", NOW)]);
        assert!(places.forget("/a"));
        assert!(!places.forget("/a"));
        assert_eq!(places.len(), 1);
        places.clear();
        assert!(places.is_empty());
    }

    #[test]
    fn the_last_word_is_looked_for_in_the_folders_own_name() {
        let places = places(&[
            ("/home/u/projects/src/infra", NOW),
            ("/home/u/projects/src/infra/deploy", NOW),
            ("/home/u/infrared", NOW),
        ]);
        assert_eq!(
            titles(&places.search_words("infra", NOW)),
            ["/home/u/projects/src/infra", "/home/u/infrared"]
        );
        // Everything is under home, and none of it is named so.
        assert!(places.search_words("home", NOW).is_empty());
    }

    #[test]
    fn words_come_in_their_order() {
        let places = places(&[("/home/u/projects/src/infra", NOW), ("/srv/infra/pro", NOW)]);
        assert_eq!(
            titles(&places.search_words("pro inf", NOW)),
            ["/home/u/projects/src/infra"]
        );
        assert_eq!(titles(&places.search_words("INF PRO", NOW)), ["/srv/infra/pro"]);
        assert!(places.search_words("   ", NOW).is_empty());
    }

    #[test]
    fn a_share_is_searched_by_its_address_too() {
        let places = places(&[("sftp://example-server/mnt/storage", NOW), ("sftp://example-server", NOW)]);
        assert_eq!(titles(&places.search_words("exam", NOW)), ["sftp://example-server"]);
        assert_eq!(
            titles(&places.search_words("exam stor", NOW)),
            ["sftp://example-server/mnt/storage"]
        );
    }

    #[test]
    fn places_under_a_prefix_are_found_whatever_the_case() {
        let places = places(&[
            ("/home/u/Projects/src", NOW),
            ("/home/u/pro", NOW - 100 * DAY),
            ("/home/u/music", NOW),
        ]);
        assert_eq!(
            titles(&places.under("/home/u/pr", NOW)),
            ["/home/u/Projects/src", "/home/u/pro"]
        );
    }

    #[test]
    fn the_child_written_out_is_the_most_visited_way_down() {
        let places = places(&[
            ("/home/u/projects/src/infra", NOW),
            ("/home/u/projects/src/infra", NOW),
            ("/home/u/prints", NOW),
            ("/home/u/Music", NOW),
        ]);
        assert_eq!(
            places.autofill_child("/home/u", "pr", NOW).as_deref(),
            Some("projects")
        );
        // Its own spelling, whatever the case typed.
        assert_eq!(
            places.autofill_child("/home/u/", "mu", NOW).as_deref(),
            Some("Music")
        );
        assert_eq!(
            places.autofill_child("/home/u/projects", "s", NOW).as_deref(),
            Some("src")
        );
    }

    #[test]
    fn visits_below_a_child_add_up() {
        let places = places(&[
            ("/data/alpha/x", NOW),
            ("/data/alpha/y", NOW),
            ("/data/alps", NOW),
            ("/data/alps", NOW - 30 * DAY),
        ]);
        // alpha: 100 + 100; alps: (100 + 50) * 2 / 2.
        assert_eq!(places.autofill_child("/data", "al", NOW).as_deref(), Some("alpha"));
    }

    #[test]
    fn nothing_is_written_out_where_nothing_was_visited_or_nothing_is_left() {
        let places = places(&[("/home/u/projects", NOW)]);
        assert_eq!(places.autofill_child("/home/u", "", NOW), None);
        assert_eq!(places.autofill_child("/home/u", "x", NOW), None);
        assert_eq!(places.autofill_child("/home/u", "Projects", NOW), None);
        assert_eq!(places.autofill_child("/home", "u/pr", NOW), None);
    }

    #[test]
    fn the_root_and_a_share_are_folders_like_any() {
        let places = places(&[("/etc/ssh", NOW), ("sftp://example-server/mnt/storage", NOW)]);
        assert_eq!(places.autofill_child("/", "e", NOW).as_deref(), Some("etc"));
        assert_eq!(
            places.autofill_child("sftp://example-server/mnt", "st", NOW).as_deref(),
            Some("storage")
        );
    }

    #[test]
    fn a_place_is_called_by_its_folders_name() {
        let named = |title: &str| places(&[(title, NOW)]).list[0].name();
        assert_eq!(named("/home/u/projects/"), "projects");
        assert_eq!(named("sftp://example-server"), "example-server");
        assert_eq!(named("sftp://example-server/mnt"), "mnt");
        // In the C locale of a unit test, the msgid.
        assert_eq!(named("/"), "Filesystem root");
    }

    #[test]
    fn the_file_reads_back_as_it_was_written() {
        let mut places = Places::default();
        places.visit("/home/u/it's \"quoted\"", "/home/u/it's \"quoted\"", NOW - DAY);
        places.visit("/home/u/Проекты\\x", "/home/u/Проекты\\x", NOW);
        places.visit(
            "google-drive://u@example.com/0AB/1xyz",
            "google-drive://u@example.com/Мой диск/Отчёты",
            NOW,
        );
        places.visit("/home/u/Проекты\\x", "/home/u/Проекты\\x", NOW);

        let text = places.serialize();
        assert_eq!(Places::parse(&text), Ok(places));
    }

    #[test]
    fn an_empty_history_reads_back_too() {
        let text = Places::default().serialize();
        assert_eq!(Places::parse(&text), Ok(Places::default()));
    }

    #[test]
    fn a_broken_file_is_an_error_not_a_panic() {
        assert!(Places::parse("").is_err());
        assert!(Places::parse("(1, [('/a', '/a', 1, [").is_err());
        assert!(Places::parse("[1, 2, 3]").is_err());
        // A version this build does not know.
        assert!(Places::parse("(2, @a(ssuax) [])").is_err());
    }

    #[test]
    fn a_place_with_no_visits_is_dropped_on_reading() {
        let text = "(1, [('/a', '/a', 3, @ax []), ('/b', '/b', 1, [5])])";
        let places = Places::parse(text).unwrap();
        assert_eq!(titles(&places.ranked(NOW)), ["/b"]);
    }
}
