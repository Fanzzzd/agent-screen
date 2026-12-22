//! Window titles without what changes while the view stays the same.

#[cfg(not(test))]
use crate::prelude::*;

/// `title` without unread badges, clocks, percentages, spinners and
/// unsaved marks. Emoji stay: chats are named with them.
pub(super) fn plain(title: &str) -> String {
    let words: String = title
        .chars()
        .filter(|c| !invisible(*c) && !glyph(*c))
        .collect();
    let mut words: Vec<&str> = words
        .split_whitespace()
        .filter(|w| !matches!(*w, "|" | "/" | "-" | "\\" | "*"))
        .collect();
    // A name made of symbols alone.
    if words.is_empty() {
        return title.trim().to_string();
    }
    words.retain(|w| !meter(w));
    if let Some(first) = words.first_mut() {
        *first = unbadged(first.trim_start_matches(['*', '!']));
    }
    if let Some(last) = words.last_mut() {
        *last = last.trim_end_matches('*');
    }
    words.retain(|w| !w.is_empty());
    words.join(" ")
}

/// Direction marks, joiners and variation selectors, which apps wrap
/// names in.
pub(super) fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FE0E}'
            | '\u{FE0F}'
            | '\u{FEFF}'
    )
}

/// Bullets, arrows, dingbats, shapes and braille, which draw status and
/// spinners.
fn glyph(c: char) -> bool {
    matches!(
        c,
        '\u{00B7}'
            | '\u{2022}'
            | '\u{2023}'
            | '\u{2219}'
            | '\u{2190}'..='\u{21FF}'
            | '\u{2300}'..='\u{23FF}'
            | '\u{2500}'..='\u{28FF}'
            | '\u{2B00}'..='\u{2BFF}'
    )
}

/// A percentage or a clock, such as "45%", "(3:07)" or "10:42:05".
fn meter(word: &str) -> bool {
    let word = word.trim_matches(['(', ')', '[', ']', ',', ';']);
    if let Some(number) = word.strip_suffix('%') {
        return number.starts_with(|c: char| c.is_ascii_digit())
            && number
                .chars()
                .all(|c| c.is_ascii_digit() || matches!(c, '.' | ','));
    }
    let digits = |part: &str| part.chars().all(|c| c.is_ascii_digit());
    let mut parts = word.split(':');
    let hours = parts.next().unwrap_or_default();
    let rest: Vec<&str> = parts.collect();
    (1..=3).contains(&hours.len())
        && digits(hours)
        && matches!(rest.len(), 1 | 2)
        && rest.iter().all(|part| part.len() == 2 && digits(part))
}

/// `word` without the unread count at its start, such as "(3)" or "[99+]".
fn unbadged(word: &str) -> &str {
    let badge = |open: char, close: char| {
        let (count, rest) = word.strip_prefix(open)?.split_once(close)?;
        let count = count.strip_suffix('+').unwrap_or(count);
        (!count.is_empty() && count.chars().all(|c| c.is_ascii_digit())).then_some(rest)
    };
    badge('(', ')').or_else(|| badge('[', ']')).unwrap_or(word)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_counters_and_marks_leave_the_same_title() {
        for (before, after) in [
            ("Inbox", "(3) Inbox"),
            ("(3) Inbox", "(99+) Inbox"),
            ("[2]Inbox", "Inbox"),
            ("main.rs", "● main.rs"),
            ("notes.txt", "*notes.txt"),
            ("notes.txt *", "notes.txt"),
            ("! Slack", "* Slack"),
            ("⠋ build", "⠙ build"),
            ("✳ Claude", "✻ Claude"),
            ("| build", "\\ build"),
            ("Export 45%", "Export 46.5%"),
            ("Recording 0:59", "Recording 10:00"),
            ("Recording (01:02:03)", "Recording (01:02:04)"),
            ("\u{202A}Alice\u{202C}", "Alice"),
            ("45%", "46%"),
        ] {
            assert_eq!(plain(before), plain(after), "{before} / {after}");
        }
    }

    #[test]
    fn names_stay_apart() {
        for (one, other) in [
            ("Alice", "Bob"),
            ("report (1).pdf", "report (2).pdf"),
            ("Project (3)", "Project (4)"),
            ("Team 🎉", "Team 🚀"),
            ("★", "☆"),
            ("Room 101", "Room 102"),
            ("localhost:3000", "localhost:4000"),
            ("项目群", "测试群"),
            ("", "Alice"),
        ] {
            assert_ne!(plain(one), plain(other), "{one} / {other}");
        }
    }
}
