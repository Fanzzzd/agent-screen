//! Shorter forms of a window's element tree, as `get_window_state` writes
//! it: one element a line, "[n] role ..." indented two spaces a level, the
//! app's menu titles last. A tree of a mail app ran to 200 elements, over
//! 6,000 tokens, and every element action sent it again (#30).

mod snapshot;
#[cfg(test)]
mod tests;

#[cfg(not(test))]
use crate::prelude::*;
use rustc_hash::FxHashSet;

pub use snapshot::{
    BaselineKey, Completeness, Delivery, MAX_BASELINES, TreeBaselines, TreeSnapshot,
    TruncationReasons,
};

/// Which part of a window a read covers. Depth is relative to its root,
/// and counts numbered elements; unnamed containers do not add a level.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Scope {
    pub root: Option<usize>,
    pub max_depth: Option<usize>,
}

pub const MAX_ELEMENTS: usize = 400;
pub const MAX_VISITS: usize = 3000;
pub const MAX_DEPTH: usize = 40;

/// A node read by the platform adapter. Unnamed containers keep their
/// children at the same output depth. None skips a node and its children.
pub struct Branch<E> {
    pub named: bool,
    pub children: Vec<E>,
}

#[derive(Debug, Default)]
pub struct Walk {
    pub named: usize,
    pub visited: usize,
    /// Safety budgets or deadlines that stopped the read (not the caller's
    /// `max_depth` scope parameter).
    pub truncation: TruncationReasons,
    pub depth_limited: bool,
    /// Elements whose children the depth limit left unread, in reading
    /// order, so the tree can mark which branches have more inside.
    pub cuts: Vec<Cut>,
}

impl Walk {
    pub const fn completeness(&self) -> Completeness {
        Completeness::from_reasons(self.truncation)
    }

    pub const fn is_truncated(&self) -> bool {
        !self.truncation.is_empty()
    }
}

/// A named element whose children were not read.
#[derive(Debug, PartialEq, Eq)]
pub struct Cut {
    /// The element's place among the named elements read, from 0.
    pub after: usize,
    /// The depth its children would have had.
    pub depth: usize,
    pub children: usize,
}

/// The line that marks a branch the depth limit left unread.
pub fn cut_line(cut: &Cut) -> String {
    format!(
        "{}… more inside: {} {} not read",
        "  ".repeat(cut.depth),
        cut.children,
        if cut.children == 1 {
            "child"
        } else {
            "children"
        }
    )
}

/// Bounded depth-first traversal used by accessibility snapshots. The
/// depth cut happens before descendants are read, so an earlier long
/// list cannot spend the element budget on rows the caller omitted.
pub fn walk<E>(
    root: E,
    max_depth: Option<usize>,
    read: impl FnMut(&E, usize) -> Option<Branch<E>>,
) -> Walk {
    walk_until(root, max_depth, || false, read)
}

/// Bounded depth-first traversal with a caller-provided time-budget check.
/// When `expired()` returns `true`, traversal stops immediately and records
/// [`TruncationReasons::TIME_BUDGET`].
pub fn walk_until<E>(
    root: E,
    max_depth: Option<usize>,
    mut expired: impl FnMut() -> bool,
    mut read: impl FnMut(&E, usize) -> Option<Branch<E>>,
) -> Walk {
    let mut result = Walk::default();
    let mut pending = vec![(root, 0)];
    while let Some((element, depth)) = pending.pop() {
        if expired() {
            result.truncation |= TruncationReasons::TIME_BUDGET;
            break;
        }
        if result.named == MAX_ELEMENTS || result.visited == MAX_VISITS {
            result.truncation |= TruncationReasons::NODE_CAP;
            break;
        }
        if depth > MAX_DEPTH {
            result.truncation |= TruncationReasons::DEPTH_CAP;
            continue;
        }
        result.visited += 1;
        let Some(branch) = read(&element, depth) else {
            continue;
        };
        result.named += usize::from(branch.named);
        let next_depth = depth + usize::from(branch.named);
        if max_depth.is_some_and(|limit| next_depth > limit) {
            if !branch.children.is_empty() {
                result.depth_limited = true;
                // Only a named element reaches past the limit: an unnamed
                // one keeps its children at its own depth.
                result.cuts.push(Cut {
                    after: result.named - 1,
                    depth: next_depth,
                    children: branch.children.len(),
                });
            }
        } else {
            pending.extend(
                branch
                    .children
                    .into_iter()
                    .rev()
                    .map(|child| (child, next_depth)),
            );
        }
    }
    result
}

/// Whether a current parent chain reaches the requested window. Detached
/// nodes, another window and malformed cycles fail closed.
pub fn within<E: Clone + Eq + core::hash::Hash>(
    element: E,
    window: &E,
    mut parent: impl FnMut(&E) -> Option<E>,
) -> bool {
    let mut seen = FxHashSet::default();
    let mut current = Some(element);
    for _ in 0..MAX_VISITS {
        let Some(element) = current else { return false };
        if &element == window {
            return true;
        }
        if !seen.insert(element.clone()) {
            return false;
        }
        current = parent(&element);
    }
    false
}

/// Characters of a label or value the tree shows.
pub const TEXT_CHARS: usize = 80;

/// A label or value as one tree line shows it: trimmed, line breaks and
/// other control characters as spaces, so a multi-line value can't start
/// lines that look like elements, and at most `TEXT_CHARS` characters.
/// None when nothing is left.
pub fn preview(text: &str) -> Option<String> {
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| {
        trimmed
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .take(TEXT_CHARS)
            .collect()
    })
}

/// An element's number, from a line such as "    [12] button \"OK\"".
pub(super) fn number(line: &str) -> Option<usize> {
    let rest = line.trim_start().strip_prefix('[')?;
    rest.split_once(']')?.0.parse().ok()
}

/// The numbers of the elements a tree names `name`: by their label, or by
/// their value where they have none. A control goes before text of the same
/// name, which is its caption or its own words.
pub fn named(tree: &str, name: &str) -> Vec<usize> {
    let Some(name) = preview(name) else {
        return Vec::new();
    };
    let label = format!("\"{name}\"");
    let value = format!("value={label}");
    let (mut texts, mut controls) = (Vec::new(), Vec::new());
    for line in tree.lines() {
        let Some((role, said)) = role_and_rest(line) else {
            continue;
        };
        let whole = |rest: &str| rest.is_empty() || rest.starts_with(' ');
        let has = |what: &str| said.strip_prefix(what).is_some_and(whole);
        if let Some(number) = number(line).filter(|_| has(&label) || has(&value)) {
            if role == "statictext" {
                texts.push(number);
            } else if !role.starts_with("window") {
                controls.push(number);
            }
        }
    }
    if controls.is_empty() { texts } else { controls }
}

/// The table or list row an element is in, or is, by the tree's indents.
pub fn row_of(tree: &str, element: usize) -> Option<usize> {
    let indent = |line: &str| line.len() - line.trim_start().len();
    let lines: Vec<&str> = tree.lines().collect();
    let at = lines.iter().position(|l| number(l) == Some(element))?;
    let mut depth = usize::MAX;
    for line in lines[..=at].iter().rev() {
        if indent(line) >= depth {
            continue;
        }
        depth = indent(line);
        let (role, _) = role_and_rest(line)?;
        if role == "row" || role.starts_with("row(") {
            return number(line);
        }
    }
    None
}

/// A line's role, with its subrole, and what the tree says after it.
fn role_and_rest(line: &str) -> Option<(&str, &str)> {
    let (_, line) = line.trim_start().strip_prefix('[')?.split_once("] ")?;
    Some(line.split_once(' ').unwrap_or((line, "")))
}

/// What changed from one complete tree of a window to the next, by element
/// number. Equivalent to `TreeSnapshot::complete(before).diff(&TreeSnapshot::complete(after))`.
/// Callers with potentially truncated snapshots must use [`TreeSnapshot::diff`].
pub fn changes(before: &str, after: &str) -> Option<String> {
    TreeSnapshot::complete(before).diff(&TreeSnapshot::complete(after))
}
