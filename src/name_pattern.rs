// SPDX-License-Identifier: GPL-3.0-or-later

//! What a group of rows is marked by: masks, as the search takes them, or a regular
//! expression — Total Commander's Num+ and Midnight Commander's `+`. A plain function of
//! the text and the switches, so the rules are unit tests; the marking itself is the
//! panel's (`file_panel::marks`).

use crate::file_panel::sorting::name_key;
use crate::search::{masks_as_written, parse_masks, Mask};

/// A pattern a name is matched against.
#[derive(Debug)]
pub enum Pattern {
    /// Masks separated by `;`, any of them: with `*`, `?` or `[` the whole name, else a
    /// part of it. `folded`: compared with the case taken out of both.
    Masks { masks: Vec<Mask>, folded: bool },
    /// Found anywhere in the name; `^` and `$` hold it to the whole of it.
    Regex(regex::Regex),
}

impl Pattern {
    /// The pattern `text` is, read as masks or as a regular expression. A blank text is no
    /// pattern; a regular expression that is not one is refused with what is wrong in it —
    /// in the `regex` crate's words, English: it has no translation of them.
    pub fn new(text: &str, regex: bool, case_sensitive: bool) -> Result<Option<Pattern>, String> {
        if text.trim().is_empty() {
            return Ok(None);
        }
        if !regex {
            let masks = if case_sensitive { masks_as_written(text) } else { parse_masks(text) };
            return Ok(Some(Pattern::Masks { masks, folded: !case_sensitive }));
        }
        regex::RegexBuilder::new(text)
            .case_insensitive(!case_sensitive)
            .build()
            .map(|regex| Some(Pattern::Regex(regex)))
            .map_err(|error| what_is_wrong(&error))
    }

    pub fn matches(&self, name: &str) -> bool {
        match self {
            Pattern::Masks { masks, folded } => {
                let key = if *folded { name_key(name) } else { name.to_string() };
                masks.iter().any(|mask| mask.matches(&key))
            }
            Pattern::Regex(regex) => regex.is_match(name),
        }
    }
}

/// The last line of the crate's message: the one that says what is wrong. The lines above
/// it repeat the expression and point into it, which a one-line caption cannot show.
fn what_is_wrong(error: &regex::Error) -> String {
    let message = error.to_string();
    let last = message.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or(&message);
    last.trim().trim_start_matches("error:").trim().to_string()
}

/// Whether a row belongs to the group `pattern` makes: never "..", which stands for no
/// file; a folder only when folders are not left out.
pub fn in_group(
    name: &str,
    is_dir: bool,
    is_parent: bool,
    files_only: bool,
    pattern: &Pattern,
) -> bool {
    turned_by_inverting(is_dir, is_parent, files_only) && pattern.matches(name)
}

/// Whether Num* turns a row over: the rows a group could take, whatever their names.
pub fn turned_by_inverting(is_dir: bool, is_parent: bool, files_only: bool) -> bool {
    !(is_parent || (files_only && is_dir))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str, regex: bool, case_sensitive: bool) -> Pattern {
        Pattern::new(text, regex, case_sensitive).unwrap().unwrap()
    }

    fn fits(text: &str, name: &str) -> bool {
        pattern(text, false, false).matches(name)
    }

    #[test]
    fn a_mask_with_a_wildcard_takes_the_whole_name() {
        assert!(fits("*.txt", "notes.txt"));
        assert!(!fits("*.txt", "notes.txt.bak"));
        assert!(fits("a?c", "abc"));
        assert!(fits("[ab]*", "beta"));
    }

    #[test]
    fn a_mask_without_one_is_a_part_of_the_name() {
        assert!(fits("report", "2024-report.pdf"));
        assert!(!fits("report", "summary.pdf"));
    }

    #[test]
    fn masks_are_separated_by_semicolons() {
        let both = pattern("*.txt; *.md", false, false);
        assert!(both.matches("a.txt"));
        assert!(both.matches("b.md"));
        assert!(!both.matches("c.rs"));
    }

    #[test]
    fn masks_take_the_case_out_unless_asked_to_keep_it() {
        assert!(fits("*.TXT", "notes.txt"));
        assert!(fits("ОТЧЁТ", "отчёт.odt"));
        let kept = pattern("*.TXT", false, true);
        assert!(kept.matches("NOTES.TXT"));
        assert!(!kept.matches("notes.txt"));
    }

    #[test]
    fn a_regular_expression_is_found_anywhere_in_the_name() {
        let digits = pattern(r"\d{4}", true, false);
        assert!(digits.matches("photo-2024-05.jpg"));
        assert!(!digits.matches("photo.jpg"));
        let whole = pattern(r"^a\d$", true, false);
        assert!(whole.matches("a1"));
        assert!(!whole.matches("a1.txt"));
        assert!(!whole.matches("ba1"));
    }

    #[test]
    fn a_regular_expression_takes_the_case_out_unless_asked_to_keep_it() {
        assert!(pattern("^readme", true, false).matches("README.md"));
        assert!(pattern("^чтение", true, false).matches("Чтение.txt"));
        assert!(!pattern("^readme", true, true).matches("README.md"));
    }

    #[test]
    fn a_regular_expression_that_is_not_one_says_what_is_wrong() {
        let wrong = Pattern::new("a(", true, false).unwrap_err();
        assert!(!wrong.is_empty());
        assert!(!wrong.contains('\n'), "{wrong}");
        assert!(!wrong.starts_with("error"), "{wrong}");
        // The same text is a mask: a part of the name.
        assert!(fits("a(", "a(1).txt"));
    }

    #[test]
    fn a_blank_text_is_no_pattern() {
        assert!(Pattern::new("", false, false).unwrap().is_none());
        assert!(Pattern::new("  ", true, false).unwrap().is_none());
        assert!(Pattern::new(" ; ", false, false).unwrap().is_some_and(|p| !p.matches("a")));
    }

    #[test]
    fn the_group_leaves_out_the_parent_and_with_files_only_the_folders() {
        let any = pattern(".", true, false);
        assert!(in_group("docs", true, false, false, &any));
        assert!(!in_group("docs", true, false, true, &any));
        assert!(in_group("a.txt", false, false, true, &any));
        assert!(!in_group("..", true, true, false, &any));
    }

    #[test]
    fn inverting_turns_over_what_a_group_could_take() {
        assert!(turned_by_inverting(false, false, true));
        assert!(turned_by_inverting(true, false, false));
        assert!(!turned_by_inverting(true, false, true));
        assert!(!turned_by_inverting(true, true, false));
    }
}
