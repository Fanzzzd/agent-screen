//! `wait_for_change`'s rules: what an agent waits for in a window's element
//! tree, when a wait fires, how long it may last and how often the app
//! reads the tree. Trees are `get_window_state`'s text form; `tree::changes`
//! makes the + / ~ / - list.

#[cfg(test)]
mod tests;

use crate::host::{HashMap, HashSet};
#[cfg(not(test))]
use crate::prelude::*;
use crate::tree::{Completeness, TreeSnapshot};
use core::time::Duration;
use serde_json::Value;

/// Seconds a wait lasts when the agent gives none: long enough for a page
/// load or a sent message to settle, short enough that a wait for the wrong
/// thing hands the turn back soon.
pub const DEFAULT_TIMEOUT: f64 = 30.0;
/// The longest wait. A longer one holds the agent's turn with no news; it
/// can call again to keep waiting.
pub const MAX_TIMEOUT: f64 = 120.0;
/// The shortest gap between two reads of the tree. Each read costs the app
/// a round trip per element, on its main thread.
pub const POLL: Duration = Duration::from_millis(500);
/// The longest gap a quiet window backs off to, unless reads are slower.
pub const MAX_QUIET_GAP: Duration = Duration::from_secs(2);
/// How much the gap grows after each read that found the tree as before.
pub const BACK_OFF: Duration = Duration::from_millis(100);
/// Lines of unmatched changes a timed-out wait lists.
pub const SUMMARY_LINES: usize = 20;

/// How long a wait may last: the default when none is given, at most
/// `MAX_TIMEOUT`. 0 reads once.
pub fn timeout(requested: Option<f64>) -> Result<Duration, String> {
    match requested {
        None => Ok(Duration::from_secs_f64(DEFAULT_TIMEOUT)),
        Some(s) if s.is_nan() || s < 0.0 => Err("timeout_seconds must be 0 or more".into()),
        Some(s) => Ok(Duration::from_secs_f64(s.min(MAX_TIMEOUT))),
    }
}

/// The pause after a read that took `read`, when the `quiet` reads before
/// it found the tree unchanged: three times the read, so the app spends at
/// most a quarter of its main thread answering while it makes the update
/// being waited for, and at least `POLL`, growing by `BACK_OFF` a quiet
/// read up to `MAX_QUIET_GAP`.
pub fn poll_gap(read: Duration, quiet: u32) -> Duration {
    let floor = (POLL + BACK_OFF * quiet).min(MAX_QUIET_GAP);
    (read * 3).max(floor)
}

/// An element to wait for: its role, text it shows, or both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Match {
    /// Lowercase, without AX: "button", "statictext". Matches an element's
    /// role or subrole.
    pub role: Option<String>,
    /// Lowercase; part of the element's label or value.
    pub text: Option<String>,
}

impl Match {
    fn from_json(name: &str, value: &Value) -> Result<Option<Self>, String> {
        let object = match value {
            Value::Null => return Ok(None),
            Value::Object(object) => object,
            _ => return Err(format!("{name} takes an object with role, text or both")),
        };
        if let Some(key) = object
            .keys()
            .find(|k| !matches!(k.as_str(), "role" | "text"))
        {
            return Err(format!("{name} takes role and text, not {key}"));
        }
        let field = |key: &str| match object.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(s)) => Ok(Some(s.trim().to_string()).filter(|s| !s.is_empty())),
            Some(_) => Err(format!("{name}.{key} must be a string")),
        };
        let role = field("role")?.map(|r| {
            let r = r.strip_prefix("AX").unwrap_or(&r);
            r.to_lowercase()
        });
        let text = field("text")?.map(|t| t.to_lowercase());
        if role.is_none() && text.is_none() {
            return Err(format!("{name} needs role, text or both"));
        }
        Ok(Some(Self { role, text }))
    }

    /// Whether a tree line's element matches. Text is looked for in the
    /// label and in the value, each on its own, as the tree shows them: the
    /// first 80 characters.
    pub fn matches(&self, line: &str) -> bool {
        let Some(element) = Element::parse(line) else {
            return false;
        };
        let (label, value) = element.label_and_value();
        self.role
            .as_ref()
            .is_none_or(|r| *r == element.role || Some(r.as_str()) == element.subrole)
            && self.text.as_ref().is_none_or(|t| {
                [label, value]
                    .into_iter()
                    .flatten()
                    .any(|s| s.to_lowercase().contains(t.as_str()))
            })
    }
}

/// What a wait fires on. Any condition that holds fires it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conditions {
    /// Any element appears, changes or goes away.
    pub changed: bool,
    /// An element matching appears.
    pub appears: Option<Match>,
    /// An element matching goes away.
    pub disappears: Option<Match>,
}

impl Conditions {
    /// From `{ changed, appears: { role, text }, disappears: { role, text } }`,
    /// every key optional. With neither appears nor disappears, any change
    /// fires.
    pub fn from_json(value: &Value) -> Result<Self, String> {
        let empty = serde_json::Map::new();
        let object = match value {
            Value::Null => &empty,
            Value::Object(object) => object,
            _ => return Err("conditions must be an object".into()),
        };
        if let Some(key) = object
            .keys()
            .find(|k| !matches!(k.as_str(), "changed" | "appears" | "disappears"))
        {
            return Err(format!("unknown condition {key}"));
        }
        let get = |key: &str| object.get(key).unwrap_or(&Value::Null);
        let appears = Match::from_json("appears", get("appears"))?;
        let disappears = Match::from_json("disappears", get("disappears"))?;
        let changed = match get("changed") {
            Value::Null => appears.is_none() && disappears.is_none(),
            Value::Bool(b) => *b,
            _ => return Err("changed must be true or false".into()),
        };
        if !changed && appears.is_none() && disappears.is_none() {
            return Err(
                "nothing to wait for: leave changed out, or give appears or disappears".into(),
            );
        }
        Ok(Self {
            changed,
            appears,
            disappears,
        })
    }
}

/// A condition that held, with the elements that made it hold: new lines
/// for appeared, old lines for disappeared, none for changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fired {
    Appeared(Vec<String>),
    Disappeared(Vec<String>),
    Changed,
}

impl Fired {
    /// Its name on the control socket and in the agent's result.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Appeared(_) => "appeared",
            Self::Disappeared(_) => "disappeared",
            Self::Changed => "changed",
        }
    }

    pub fn elements(&self) -> &[String] {
        match self {
            Self::Appeared(lines) | Self::Disappeared(lines) => lines,
            Self::Changed => &[],
        }
    }
}

/// The conditions that hold for `after` against `before`, in the order
/// appeared, disappeared, changed; empty when none does.
///
/// An element appears when the after tree has more elements matching with
/// the same role, label and value than the before tree had. When `before`
/// is truncated, only elements whose numbers were visited in `before` can
/// prove an appearance so unseen recovery nodes never falsely fire
/// `appeared`. Disappearing never holds when either read is truncated: an
/// element past the truncation boundary is unseen, not gone. `changed` uses
/// [`TreeSnapshot::diff`], suppressing unprovable `+` on truncated `before`
/// and unprovable `-` on truncated `after`.
pub fn check_snapshots(
    conditions: &Conditions,
    before: &TreeSnapshot,
    after: &TreeSnapshot,
) -> Vec<Fired> {
    let mut fired = Vec::new();
    if let Some(m) = &conditions.appears {
        let lines = if before.is_complete() {
            gained(m, &before.tree, &after.tree)
        } else {
            gained_visited(m, &before.tree, &after.tree)
        };
        if !lines.is_empty() {
            fired.push(Fired::Appeared(lines));
        }
    }
    if let Some(m) = conditions
        .disappears
        .as_ref()
        .filter(|_| before.is_complete() && after.is_complete())
    {
        let lines = gained(m, &after.tree, &before.tree);
        if !lines.is_empty() {
            fired.push(Fired::Disappeared(lines));
        }
    }
    if conditions.changed && before.diff(after).is_some() {
        fired.push(Fired::Changed);
    }
    fired
}

/// Convenience wrapper over [`check_snapshots`] for callers comparing a read
/// (possibly truncated) against a complete baseline.
pub fn check(conditions: &Conditions, before: &str, after: &str, truncated: bool) -> Vec<Fired> {
    check_snapshots(
        conditions,
        &TreeSnapshot::complete(before),
        &TreeSnapshot::new(after, Completeness::from_legacy_truncated(truncated)),
    )
}

/// A tree read during a wait, paired with its [`Completeness`].
pub type Read = TreeSnapshot;

/// One wait's reads: the baseline, the last read and how many reads in a
/// row found the tree as before.
///
/// If a wait starts on a truncated baseline, unseen nodes revealed by the
/// first complete read do not falsely fire `appeared` or `changed`; when
/// that recovery read fires nothing, it promotes the wait's baseline to
/// `Complete` so subsequent reads can fire `appeared`, `disappears`, and
/// `changed` normally within the same wait.
#[derive(Debug)]
pub struct Watch {
    conditions: Conditions,
    /// Detection baseline; promotes to `Complete` on the first complete read
    /// that does not fire a condition so `disappears` works within the wait.
    baseline: Option<Read>,
    /// Reporting baseline for `changes()`; preserves pre-promotion visited
    /// lines via [`TreeSnapshot::overlay_prior`] so observable edits made
    /// before or during promotion are never erased on timeout.
    report_baseline: Option<Read>,
    last: Option<Read>,
    quiet: u32,
    any_truncation: Completeness,
}

impl Watch {
    /// A wait from the agent's last tree, or from its first read when
    /// `baseline` is None.
    pub fn new(conditions: Conditions, baseline: Option<Read>) -> Self {
        let any_truncation = baseline
            .as_ref()
            .map_or(Completeness::Complete, |b| b.completeness);
        let report_baseline = baseline.clone();
        Self {
            conditions,
            baseline,
            report_baseline,
            last: None,
            quiet: 0,
            any_truncation,
        }
    }

    /// Take a read: the conditions it fires, none for the first read of a
    /// wait with no baseline.
    pub fn read(&mut self, read: Read) -> Vec<Fired> {
        self.any_truncation = self.any_truncation.merge(read.completeness);
        let fired = match &self.baseline {
            None => {
                self.baseline = Some(read.clone());
                self.report_baseline = Some(read.clone());
                Vec::new()
            }
            Some(before) => {
                let fired = check_snapshots(&self.conditions, before, &read);
                if fired.is_empty() && before.is_truncated() {
                    if read.is_complete() {
                        let report = self
                            .report_baseline
                            .as_ref()
                            .map_or_else(|| read.clone(), |prior| read.overlay_prior(prior));
                        self.baseline = Some(read.clone());
                        self.report_baseline = Some(report);
                    } else {
                        // Record first-seen lines for newly visited IDs across
                        // intermediate partial reads while keeping existing
                        // first-seen lines intact.
                        let expanded = read.overlay_prior(before);
                        let report = self
                            .report_baseline
                            .as_ref()
                            .map_or_else(|| expanded.clone(), |prior| read.overlay_prior(prior));
                        self.baseline = Some(expanded);
                        self.report_baseline = Some(report);
                    }
                }
                fired
            }
        };
        let same = self.last.as_ref().is_some_and(|l| l.tree == read.tree);
        self.quiet = if same { self.quiet + 1 } else { 0 };
        self.last = Some(read);
        fired
    }

    pub fn last(&self) -> Option<&Read> {
        self.last.as_ref()
    }

    /// Reads in a row that found the tree as the one before.
    pub fn quiet(&self) -> u32 {
        self.quiet
    }

    /// Whether the baseline or any read was truncated: for the notice only.
    pub fn any_cut(&self) -> bool {
        self.any_truncation.is_truncated()
    }

    /// Combined completeness across the baseline and every read in this wait.
    pub fn any_completeness(&self) -> Completeness {
        self.any_truncation
    }

    /// What changed from the baseline to the last read. Never emits `-`
    /// deletions when the last read is truncated or `+` additions when the
    /// baseline is truncated, while preserving observable edits across
    /// truncated-to-complete promotion.
    pub fn changes(&self) -> Option<String> {
        self.report_baseline.as_ref()?.diff(self.last.as_ref()?)
    }

    /// Whether a complete baseline has no element `disappears` matches, so
    /// nothing could disappear.
    pub fn disappears_absent(&self) -> bool {
        self.conditions
            .disappears
            .as_ref()
            .zip(self.baseline.as_ref())
            .is_some_and(|(m, b)| b.is_complete() && count(m, &b.tree) == 0)
    }
}

/// How many elements of `tree` match: a timed-out wait says when the
/// element to disappear was never there.
pub fn count(m: &Match, tree: &str) -> usize {
    tree.lines().filter(|l| m.matches(l)).count()
}

/// One element line matching a condition.
struct Hit {
    number: Option<usize>,
    /// Role and text: what counting compares.
    key: String,
    line: String,
}

fn hits(m: &Match, tree: &str) -> Vec<Hit> {
    tree.lines()
        .filter(|l| m.matches(l))
        .filter_map(|l| {
            let e = Element::parse(l)?;
            Some(Hit {
                number: e.number,
                key: e.key(),
                line: l.trim_start().to_string(),
            })
        })
        .collect()
}

/// Restrict `gained` to elements whose numbers were visited in `from` so a
/// recovery read after a truncated baseline does not fire `Appeared` on
/// previously unseen elements beyond the cut.
fn gained_visited(m: &Match, from: &str, to: &str) -> Vec<String> {
    let visited: HashSet<usize> = from.lines().filter_map(crate::tree::number).collect();
    let filtered_to: String = to
        .lines()
        .filter(|l| crate::tree::number(l).is_some_and(|n| visited.contains(&n)))
        .collect::<Vec<_>>()
        .join("\n");
    gained(m, from, &filtered_to)
}

/// The lines of `to` matching `m` beyond what `from` has with the same
/// content, numbers `from` doesn't have first.
fn gained(m: &Match, from: &str, to: &str) -> Vec<String> {
    let old = hits(m, from);
    let new = hits(m, to);
    let mut had: HashMap<&str, usize> = HashMap::new();
    for hit in &old {
        *had.entry(&hit.key).or_default() += 1;
    }
    let old_numbers: HashSet<usize> = old.iter().filter_map(|h| h.number).collect();
    let mut by_key: HashMap<&str, Vec<&Hit>> = HashMap::new();
    let mut order: Vec<&str> = Vec::new();
    for hit in &new {
        let group = by_key.entry(&hit.key).or_default();
        if group.is_empty() {
            order.push(&hit.key);
        }
        group.push(hit);
    }
    let mut out = Vec::new();
    for key in order {
        let mut group = by_key.remove(key).unwrap_or_default();
        let extra = group
            .len()
            .saturating_sub(had.get(key).copied().unwrap_or(0));
        // Stable: numbers new to `to` first, tree order otherwise.
        group.sort_by_key(|h| h.number.is_some_and(|n| old_numbers.contains(&n)));
        out.extend(group.into_iter().take(extra).map(|h| h.line.clone()));
    }
    out
}

/// Whether a timed-out wait shows every one of these changes: only then
/// does its tree become the one the agent got, so changes left out of the
/// summary still show in the next comparison.
pub fn shown_whole(changes: Option<&str>) -> bool {
    changes.is_none_or(|c| c.lines().count() <= SUMMARY_LINES)
}

/// At most `n` lines of `text`, then how many were left out.
pub fn first_lines(text: &str, n: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if lines.len() <= n {
        return text.to_string();
    }
    format!("{}\n… and {} more", lines[..n].join("\n"), lines.len() - n)
}

/// One element line taken apart: "[12] button(sub) \"OK\" value=\"x\"
/// disabled focused at (10,20) 30×40".
struct Element<'a> {
    number: Option<usize>,
    role: &'a str,
    subrole: Option<&'a str>,
    /// Label and value, as the line writes them.
    text: &'a str,
}

impl<'a> Element<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let rest = line.trim_start().strip_prefix('[')?;
        let (number, rest) = rest.split_once("] ")?;
        let number = number.parse().ok();
        let (token, mut text) = rest.split_once(' ').unwrap_or((rest, ""));
        let (role, subrole) = match token.split_once('(') {
            Some((role, sub)) => (role, Some(sub.trim_end_matches(')'))),
            None => (token, None),
        };
        // The frame comes last and never holds a quote.
        if let Some(at) = text
            .rfind(" at (")
            .or_else(|| text.starts_with("at (").then_some(0))
            && !text[at..].contains('"')
        {
            text = &text[..at];
        }
        for flag in [" focused", " disabled"] {
            text = text.strip_suffix(flag).unwrap_or(text);
        }
        for flag in ["focused", "disabled"] {
            if text == flag {
                text = "";
            }
        }
        Some(Self {
            number,
            role,
            subrole,
            text: text.trim(),
        })
    }

    /// The label and the value without their quotes: "\"OK\" value=\"x\"",
    /// "\"OK\"" or "value=\"x\"".
    fn label_and_value(&self) -> (Option<&'a str>, Option<&'a str>) {
        let text = self.text;
        if let Some(value) = text.strip_prefix("value=\"") {
            return (None, Some(value.strip_suffix('"').unwrap_or(value)));
        }
        let Some(quoted) = text.strip_prefix('"') else {
            return (None, None);
        };
        match quoted.rfind("\" value=\"") {
            Some(at) => {
                let value = &quoted[at + 9..];
                (
                    Some(&quoted[..at]),
                    Some(value.strip_suffix('"').unwrap_or(value)),
                )
            }
            None => (Some(quoted.strip_suffix('"').unwrap_or(quoted)), None),
        }
    }

    /// What an element is for counting: role and text, not where it is.
    fn key(&self) -> String {
        format!(
            "{}({}) {}",
            self.role,
            self.subrole.unwrap_or(""),
            self.text
        )
    }
}
