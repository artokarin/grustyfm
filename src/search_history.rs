// SPDX-License-Identifier: GPL-3.0-or-later

//! The searches asked for lately: what the search dialog offers to ask again.
//!
//! Ten at most, the latest first; a search asked for again moves to the top rather than
//! coming twice. A search is all of its fields — the name, the text, the switches, the size
//! and the date — but not where it ran: the same question is asked of many folders.
//!
//! Kept in `$XDG_STATE_HOME/grustyfm/searches` (see [`crate::state_file`]) under
//! `save-history`, as the history of folders is ([`crate::places`]): turned off, the file
//! and the memory are erased and nothing is recorded; the history window's "clear" clears
//! this too.

use gtk::prelude::*;
use gtk::{gio, glib};
use std::cell::RefCell;
use tracing::warn;

use crate::search::{AgeUnit, DateFields, Day, Fields, SizeUnit};

/// The file, under [`crate::state_file`].
const FILE_NAME: &str = "searches";

/// How many searches are kept.
const MAX_SEARCHES: usize = 10;

/// What the file holds: its format's version, then per search the name, the text, case,
/// hidden files, the two sizes as `(amount, unit)`, and the date as `(kind, amount, unit,
/// from, to)` — kind 0 any, 1 not older than, 2 between; a day `(year, month, day)`. Units
/// are positions in [`SizeUnit::ALL`] and [`AgeUnit::ALL`].
const FILE_TYPE: &str = "(ua(ssbbm(tu)m(tu)(uuum(iii)m(iii))))";
const FILE_VERSION: u32 = 1;

type Size = Option<(u64, u32)>;
type Date = (
    u32,
    u32,
    u32,
    Option<(i32, i32, i32)>,
    Option<(i32, i32, i32)>,
);
type Row = (String, String, bool, bool, Size, Size, Date);

/// The searches, the latest first.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Searches(Vec<Fields>);

impl Searches {
    pub fn list(&self) -> &[Fields] {
        &self.0
    }

    /// Puts `fields` on top: the same search again moves up, and the oldest past the tenth
    /// goes.
    pub fn record(&mut self, fields: &Fields) {
        self.0.retain(|kept| kept != fields);
        self.0.insert(0, fields.clone());
        self.0.truncate(MAX_SEARCHES);
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }

    pub fn serialize(&self) -> String {
        let rows: Vec<Row> = self.0.iter().map(row_of).collect();
        (FILE_VERSION, rows).to_variant().print(false).to_string()
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let ty = glib::VariantTy::new(FILE_TYPE).map_err(|error| error.to_string())?;
        let variant = glib::Variant::parse(Some(ty), text).map_err(|error| error.to_string())?;
        let (version, rows) = variant
            .get::<(u32, Vec<Row>)>()
            .ok_or_else(|| format!("not of the type {FILE_TYPE}"))?;
        if version != FILE_VERSION {
            return Err(format!("version {version}, not {FILE_VERSION}"));
        }
        let mut searches = Searches::default();
        // Recorded oldest first, so that the latest ends on top and a repeat stands once.
        for fields in rows.into_iter().filter_map(fields_of).rev() {
            searches.record(&fields);
        }
        Ok(searches)
    }
}

fn row_of(fields: &Fields) -> Row {
    let size = |bound: Option<(u64, SizeUnit)>| {
        bound.map(|(amount, unit)| (amount, position(&SizeUnit::ALL, unit)))
    };
    let day = |day: &Option<Day>| day.map(|day| (day.year, day.month, day.day));
    let date = match &fields.date {
        DateFields::Any => (0, 0, 0, None, None),
        DateFields::NotOlder { amount, unit } => {
            (1, *amount, position(&AgeUnit::ALL, *unit), None, None)
        }
        DateFields::Between { from, to } => (2, 0, 0, day(from), day(to)),
    };
    (
        fields.names.clone(),
        fields.text.clone(),
        fields.case_sensitive,
        fields.hidden,
        size(fields.min_size),
        size(fields.max_size),
        date,
    )
}

/// A search read back; `None` for a row that names a unit or a kind this build does not
/// know, which is left out rather than read as something else.
fn fields_of(row: Row) -> Option<Fields> {
    let (names, text, case_sensitive, hidden, min_size, max_size, date) = row;
    let size = |bound: Size| -> Option<Option<(u64, SizeUnit)>> {
        match bound {
            None => Some(None),
            Some((amount, unit)) => Some(Some((amount, *SizeUnit::ALL.get(unit as usize)?))),
        }
    };
    let day = |day: Option<(i32, i32, i32)>| day.map(|(year, month, day)| Day { year, month, day });
    let date = match date {
        (0, ..) => DateFields::Any,
        (1, amount, unit, ..) => DateFields::NotOlder {
            amount,
            unit: *AgeUnit::ALL.get(unit as usize)?,
        },
        (2, _, _, from, to) => DateFields::Between {
            from: day(from),
            to: day(to),
        },
        _ => return None,
    };
    Some(Fields {
        names,
        text,
        case_sensitive,
        hidden,
        min_size: size(min_size)?,
        max_size: size(max_size)?,
        date,
    })
}

fn position<T: PartialEq>(all: &[T], wanted: T) -> u32 {
    all.iter().position(|unit| *unit == wanted).unwrap_or(0) as u32
}

/// The searches as this process holds them.
#[derive(Default)]
struct Store {
    searches: Searches,
    /// Whether the setting keeps a history at all.
    enabled: bool,
    pending: crate::state_file::Pending,
}

thread_local! {
    // Main thread only: the dialog records and asks, and it runs there.
    static STORE: RefCell<Store> = RefCell::default();
}

/// Reads the searches in, and follows the setting from now on. Once, at the
/// application's startup: every window shares what this process holds.
pub fn load(settings: &gio::Settings) {
    apply_setting(settings.boolean(crate::places::SAVE_KEY), true);
    settings.connect_changed(Some(crate::places::SAVE_KEY), |settings, key| {
        apply_setting(settings.boolean(key), false);
    });
}

fn apply_setting(enabled: bool, starting: bool) {
    STORE.with_borrow_mut(|store| {
        store.enabled = enabled;
        if enabled {
            if starting {
                store.searches = read_file();
            }
            return;
        }
        store.searches.clear();
        store.pending.cancel();
    });
    if !enabled {
        crate::state_file::remove(FILE_NAME);
    }
}

fn read_file() -> Searches {
    let Some(text) = crate::state_file::read(FILE_NAME) else {
        return Searches::default();
    };
    Searches::parse(&text).unwrap_or_else(|error| {
        warn!(%error, "The searches are not readable; starting afresh");
        Searches::default()
    })
}

/// Notes a search that was asked for.
pub fn record(fields: &Fields) {
    let recorded = STORE.with_borrow_mut(|store| {
        if store.enabled {
            store.searches.record(fields);
        }
        store.enabled
    });
    if recorded {
        save_soon();
    }
}

/// The searches kept, the latest first.
pub fn list() -> Vec<Fields> {
    STORE.with_borrow(|store| store.searches.list().to_vec())
}

/// Forgets every search.
pub fn clear() {
    STORE.with_borrow_mut(|store| store.searches.clear());
    save_soon();
}

/// Writes the searches now if a write is waiting. At exit.
pub fn flush() {
    if STORE.with_borrow_mut(|store| store.pending.cancel()) {
        save();
    }
}

fn save_soon() {
    STORE.with_borrow_mut(|store| {
        if store.enabled {
            store.pending.soon(save_now);
        }
    });
}

fn save_now() {
    STORE.with_borrow_mut(|store| store.pending.fired());
    save();
}

fn save() {
    let (enabled, text) = STORE.with_borrow(|store| {
        let text = (!store.searches.0.is_empty()).then(|| store.searches.serialize());
        (store.enabled, text)
    });
    if enabled {
        crate::state_file::write(FILE_NAME, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &str) -> Fields {
        Fields {
            names: names.to_string(),
            ..Fields::default()
        }
    }

    #[test]
    fn the_latest_comes_first_and_a_repeat_moves_up() {
        let mut searches = Searches::default();
        searches.record(&named("*.rs"));
        searches.record(&named("*.md"));
        searches.record(&named("*.rs"));
        assert_eq!(searches.list(), [named("*.rs"), named("*.md")]);
    }

    #[test]
    fn only_ten_are_kept() {
        let mut searches = Searches::default();
        for i in 0..15 {
            searches.record(&named(&format!("{i}")));
        }
        assert_eq!(searches.list().len(), MAX_SEARCHES);
        assert_eq!(searches.list()[0], named("14"));
        assert_eq!(searches.list()[9], named("5"));
    }

    #[test]
    fn every_field_comes_back_from_the_file() {
        let mut searches = Searches::default();
        searches.record(&Fields {
            names: "*.rs; *.toml".to_string(),
            text: "fn \"main\"".to_string(),
            case_sensitive: true,
            hidden: true,
            min_size: Some((5, SizeUnit::Megabytes)),
            max_size: Some((2, SizeUnit::Gigabytes)),
            date: DateFields::NotOlder {
                amount: 3,
                unit: AgeUnit::Weeks,
            },
        });
        searches.record(&Fields {
            names: "отчёт".to_string(),
            date: DateFields::Between {
                from: Some(Day {
                    year: 2026,
                    month: 3,
                    day: 10,
                }),
                to: None,
            },
            ..Fields::default()
        });
        searches.record(&named(""));
        let text = searches.serialize();
        assert_eq!(Searches::parse(&text), Ok(searches));
    }

    #[test]
    fn a_broken_file_or_another_version_is_refused() {
        assert!(Searches::parse("nonsense").is_err());
        assert!(Searches::parse("(2, @a(ssbbm(tu)m(tu)(uuum(iii)m(iii))) [])").is_err());
        assert_eq!(
            Searches::parse("(1, @a(ssbbm(tu)m(tu)(uuum(iii)m(iii))) [])"),
            Ok(Searches::default())
        );
    }

    #[test]
    fn a_unit_this_build_does_not_know_leaves_its_search_out() {
        let text =
            "(1, [('a', '', false, false, just (1, 9), nothing, (0, 0, 0, nothing, nothing)), \
                    ('b', '', false, false, nothing, nothing, (7, 0, 0, nothing, nothing)), \
                    ('c', '', false, false, nothing, nothing, (0, 0, 0, nothing, nothing))])";
        let searches = Searches::parse(text).unwrap();
        assert_eq!(searches.list(), [named("c")]);
    }
}
