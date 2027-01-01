//! Looks an element up by the name a window's view shows for it.

use crate::numbers::title::invisible;
#[cfg(not(test))]
use crate::prelude::*;

/// One listed element, in the order and at the depth the tree gives it.
#[derive(Clone, Copy, Debug)]
pub struct Entry<'a> {
    pub role: &'a str,
    /// Its label, or its text where it has no label. Whole, not as cut for a
    /// tree line.
    pub words: Option<&'a str>,
    pub depth: usize,
}

/// Why a name tells no one element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Miss {
    Nothing,
    Several(usize),
}

/// The place of the one element whose whole name is `name`. A control goes
/// before a group or heading of the same name, and those before text: each is
/// a caption of the one before it, or holds its words.
pub fn find(entries: &[Entry<'_>], name: &str) -> Result<usize, Miss> {
    let name = plain(name);
    if name.is_empty() {
        return Err(Miss::Nothing);
    }
    let (mut controls, mut captions, mut texts) = (Vec::new(), Vec::new(), Vec::new());
    for (i, entry) in entries.iter().enumerate() {
        if entry.words.is_none_or(|words| plain(words) != name) {
            continue;
        }
        match entry.role {
            "AXWindow" | "AXSheet" | "AXWebArea" => {}
            "AXStaticText" => texts.push(i),
            "AXGroup" | "AXHeading" => captions.push(i),
            _ => controls.push(i),
        }
    }
    let found = [controls, captions, texts]
        .into_iter()
        .find(|places| !places.is_empty())
        .unwrap_or_default();
    match found[..] {
        [] => Err(Miss::Nothing),
        [one] => Ok(one),
        ref several => Err(Miss::Several(several.len())),
    }
}

/// Whether the first of `entries`, read from it down, has the whole name
/// `name`, or is the row of something in it that has.
pub fn says(entries: &[Entry<'_>], name: &str) -> bool {
    let name = plain(name);
    entries.iter().enumerate().any(|(i, entry)| {
        entry.words.is_some_and(|words| plain(words) == name)
            && (i == 0 || row_of(entries, i) == Some(0))
    })
}

/// The table or list row the element at `place` is in, or is.
pub fn row_of(entries: &[Entry<'_>], place: usize) -> Option<usize> {
    let mut depth = usize::MAX;
    for (i, entry) in entries.get(..=place)?.iter().enumerate().rev() {
        if entry.depth >= depth {
            continue;
        }
        if entry.role == "AXRow" {
            return Some(i);
        }
        depth = entry.depth;
    }
    None
}

/// `text` as a tree line shows it, without the line's limit on its length.
fn plain(text: &str) -> String {
    let shown: String = text
        .chars()
        .filter(|c| !invisible(*c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    shown.trim().into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(role: &'static str, words: &'static str, depth: usize) -> Entry<'static> {
        Entry {
            role,
            words: (!words.is_empty()).then_some(words),
            depth,
        }
    }

    #[test]
    fn a_name_finds_its_control_before_text_of_that_name() {
        let form = [
            entry("AXWindow", "Save", 0),
            entry("AXStaticText", "Email", 1),
            entry("AXTextField", "Email", 1),
            entry("AXButton", "Save", 1),
            entry("AXButton", "Save as", 1),
            entry("AXStaticText", "Total", 1),
            entry("AXButton", "Open", 1),
            entry("AXButton", "Open", 1),
            entry("AXButton", "Delete\" permanently", 1),
            entry("AXButton", "Two\nlines\u{200E}", 1),
            entry("AXGroup", "", 1),
            entry("AXGroup", "Status", 1),
            entry("AXStaticText", "Status", 2),
            entry("AXPopUpButton", "Status", 1),
            entry("AXHeading", "Sign in", 1),
            entry("AXStaticText", "Sign in", 2),
            entry("AXButton", "Sign in", 1),
            entry("AXHeading", "Report", 1),
            entry("AXStaticText", "Report", 2),
        ];
        for (name, found) in [
            ("Status", Ok(13)),
            ("Sign in", Ok(16)),
            ("Report", Ok(17)),
            ("Email", Ok(2)),
            (" Save ", Ok(3)),
            ("Total", Ok(5)),
            ("Open", Err(Miss::Several(2))),
            ("Delete", Err(Miss::Nothing)),
            ("Delete\" permanently", Ok(8)),
            ("Two lines", Ok(9)),
            ("save", Err(Miss::Nothing)),
            ("", Err(Miss::Nothing)),
        ] {
            assert_eq!(find(&form, name), found, "{name:?}");
        }
    }

    #[test]
    fn names_that_start_alike_stay_apart_however_long() {
        let start = "x".repeat(super::super::TEXT_CHARS);
        let (one, two) = (format!("{start} one"), format!("{start} two"));
        let button = |words| Entry {
            role: "AXButton",
            words: Some(words),
            depth: 0,
        };
        assert_eq!(find(&[button(&one)], &two), Err(Miss::Nothing));
        assert_eq!(find(&[button(&one)], &start), Err(Miss::Nothing));
        assert_eq!(find(&[button(&one), button(&two)], &two), Ok(1));
    }

    #[test]
    fn a_name_in_a_row_finds_the_row() {
        let table = [
            entry("AXTable", "Tasks", 0),
            entry("AXRow", "", 1),
            entry("AXCell", "", 2),
            entry("AXStaticText", "Lunch", 3),
            entry("AXRow", "", 1),
            entry("AXButton", "Done", 1),
        ];
        assert_eq!(row_of(&table, 3), Some(1));
        assert_eq!(row_of(&table, 4), Some(4));
        assert_eq!(row_of(&table, 5), None);
        assert_eq!(row_of(&table, 9), None);
    }

    #[test]
    fn a_row_says_what_it_holds_itself_and_not_what_a_row_in_it_holds() {
        let lunch = entry("AXStaticText", "Lunch", 3);
        let row = [entry("AXRow", "", 1), entry("AXCell", "", 2), lunch];
        assert!(says(&row, " Lunch"));
        assert!(!says(&row, "Dinner"));
        let outer = [entry("AXRow", "", 1), entry("AXRow", "", 2), lunch];
        assert!(!says(&outer, "Lunch"));
        assert!(says(&outer[1..], "Lunch"));
        assert!(says(&[lunch], "Lunch"));
        assert!(!says(&[entry("AXGroup", "", 0), lunch], "Lunch"));
        assert!(!says(&[], "Lunch"));
    }
}
