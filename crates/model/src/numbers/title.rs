//! Window titles without what changes while the view stays the same.

#[cfg(not(test))]
use crate::prelude::*;
use alloc::sync::Arc;
use once_cell::race::OnceBox;

/// The plain title of one view of a window. Every stamp of the view shares
/// it, so the first title any of them reads holds for all.
#[derive(Clone, Debug, Default)]
pub(super) struct Title(Arc<OnceBox<String>>);

impl Title {
    pub(super) fn of(title: &str) -> Self {
        let known = Self::default();
        known.names(title);
        known
    }

    /// Whether a window titled `now` can show the view. The first title
    /// read names it.
    pub(super) fn names(&self, now: &str) -> bool {
        let now = plain(now);
        *self.0.get_or_init(|| Box::new(now.clone())) == now
    }
}

/// `title` without unread badges, clocks, percentages, spinners and
/// unsaved marks. Every other symbol is part of a name.
pub(super) fn plain(title: &str) -> String {
    let title: String = title.chars().filter(|c| !invisible(*c)).collect();
    let mut words: Vec<&str> = title.split_whitespace().collect();
    let leading = words
        .iter()
        .take_while(|w| status(w) || unbadged(w).is_empty())
        .count();
    words.drain(..leading);
    // A name made of such marks alone.
    if words.is_empty() {
        return title.trim().to_string();
    }
    while words.len() > 1 && words.last().is_some_and(|w| unsaved(w)) {
        words.pop();
    }
    // Before the app's name, as in "notes.txt * - Editor".
    let mut kept: Vec<&str> = Vec::with_capacity(words.len());
    for (n, word) in words.iter().enumerate() {
        let marks = unsaved(word) && words.get(n + 1).is_some_and(|next| dash(next));
        if !marks && !meter(word) {
            kept.push(word);
        }
    }
    if let Some(first) = kept.first_mut() {
        *first = unbadged(first.trim_start_matches(UNSAVED));
    }
    if let Some(last) = kept.last_mut() {
        *last = last.trim_end_matches(UNSAVED);
    }
    kept.retain(|w| !w.is_empty());
    kept.join(" ")
}

/// The marks editors put on a title with unsaved changes.
const UNSAVED: [char; 3] = ['*', '\u{25CF}', '\u{2022}'];

fn unsaved(word: &str) -> bool {
    word.chars().all(|c| UNSAVED.contains(&c))
}

fn dash(word: &str) -> bool {
    matches!(word, "-" | "\u{2013}" | "\u{2014}")
}

/// A word that shows status only where it begins a title: an unsaved or
/// attention mark, or a spinner's frame.
fn status(word: &str) -> bool {
    unsaved(word)
        || matches!(word, "!" | "|" | "/" | "-" | "\\" | "\u{2733}")
        || word.chars().all(|c| {
            matches!(c, '\u{2800}'..='\u{28FF}' | '\u{25D0}'..='\u{25D3}' | '\u{25F4}'..='\u{25F7}')
        })
}

/// Direction marks, zero-width spaces and variation selectors, which apps
/// wrap names in. The joiners U+200C and U+200D are part of a name's
/// spelling, as in an emoji made of several.
pub(super) fn invisible(c: char) -> bool {
    matches!(
        c,
        '\u{200B}' | '\u{200E}' | '\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2069}'
            | '\u{FE0E}'
            | '\u{FE0F}'
            | '\u{FEFF}'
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
            ("✳ Claude", "⠐ Claude"),
            ("◐ build", "◓ build"),
            ("main.rs • - Editor", "main.rs - Editor"),
            ("notes.txt * — Kate", "notes.txt — Kate"),
            ("●main.rs", "main.rs"),
            ("✳\u{FE0F} Claude", "Claude"),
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
            ("Team ❤️", "Team ⭐"),
            ("Team 👩\u{200D}💻", "Team 👩💻"),
            ("می\u{200C}روم", "میروم"),
            ("★", "☆"),
            ("Team ★", "Team ☆"),
            ("Team ★", "Team"),
            ("★ Team", "☆ Team"),
            ("Team ▲", "Team ▼"),
            ("Team →", "Team ←"),
            ("Team ✻", "Team ✽"),
            ("Team ◐", "Team ◓"),
            ("Team ○", "Team ●"),
            ("Red ■ Team", "Red □ Team"),
            ("Alice · Bob", "Alice Bob"),
            ("Alice • Bob", "Alice Bob"),
            ("C - Sharp", "C Sharp"),
            ("Room 101", "Room 102"),
            ("localhost:3000", "localhost:4000"),
            ("项目群", "测试群"),
            ("", "Alice"),
        ] {
            assert_ne!(plain(one), plain(other), "{one} / {other}");
        }
    }
}
