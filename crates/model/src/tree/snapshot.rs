//! Completeness tracking, diffing, and baseline storage for accessibility tree
//! snapshots.
//!
//! A snapshot is either [`Completeness::Complete`] (every node in its requested
//! [`Scope`] was visited) or [`Completeness::Truncated`] (traversal stopped at
//! a safety cap, deadline, or subtree read error). Diffing against a truncated
//! `after` snapshot never emits `-` deletions because absent nodes may still
//! exist beyond the truncation boundary, and [`TreeBaselines`] never replaces a
//! complete baseline with a truncated read.

#[cfg(not(test))]
use crate::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde_json::Value;

use super::{Scope, number};

bitflags::bitflags! {
    /// Why an accessibility tree snapshot did not visit every node in its scope.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
    pub struct TruncationReasons: u8 {
        /// Traversal hit the element, visit, or child-count safety budget.
        const NODE_CAP = 1 << 0;
        /// Traversal reached the maximum nesting depth safety cap.
        const DEPTH_CAP = 1 << 1;
        /// Traversal stopped because a read deadline or time budget expired.
        const TIME_BUDGET = 1 << 2;
        /// One or more subtrees failed to read from the platform accessibility API.
        const PARTIAL_READ = 1 << 3;
    }
}

impl TruncationReasons {
    /// Wire-protocol string tags in canonical order.
    pub fn to_tags(self) -> Vec<&'static str> {
        let mut tags = Vec::new();
        if self.contains(Self::NODE_CAP) {
            tags.push("node_cap");
        }
        if self.contains(Self::DEPTH_CAP) {
            tags.push("depth_cap");
        }
        if self.contains(Self::TIME_BUDGET) {
            tags.push("time_budget");
        }
        if self.contains(Self::PARTIAL_READ) {
            tags.push("partial_read");
        }
        tags
    }

    /// Owned wire-protocol string tags in canonical order.
    pub fn to_owned_tags(self) -> Vec<String> {
        self.to_tags().into_iter().map(String::from).collect()
    }

    /// Parse a single wire-protocol tag; unknown tags return `None`.
    pub fn from_tag(tag: &str) -> Option<Self> {
        match tag {
            "node_cap" => Some(Self::NODE_CAP),
            "depth_cap" => Some(Self::DEPTH_CAP),
            "time_budget" => Some(Self::TIME_BUDGET),
            "partial_read" => Some(Self::PARTIAL_READ),
            _ => None,
        }
    }

    /// Parse wire-protocol tags into a bitmask, ignoring unrecognized tags.
    pub fn from_tags<'a>(tags: impl IntoIterator<Item = &'a str>) -> Self {
        let mut out = Self::empty();
        for tag in tags {
            if let Some(reason) = Self::from_tag(tag) {
                out |= reason;
            }
        }
        out
    }

    /// Short human-readable summary of the truncation reasons for agent output.
    pub fn describe(self) -> String {
        let mut parts = Vec::new();
        if self.contains(Self::NODE_CAP) {
            parts.push("element budget");
        }
        if self.contains(Self::DEPTH_CAP) {
            parts.push("depth limit");
        }
        if self.contains(Self::TIME_BUDGET) {
            parts.push("time budget");
        }
        if self.contains(Self::PARTIAL_READ) {
            parts.push("partial read error");
        }
        parts.join(", ")
    }
}

/// Whether a [`TreeSnapshot`] visited its entire requested [`Scope`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Completeness {
    /// Every element in the requested scope was visited without hitting a safety
    /// cap, time budget, or subtree read error.
    #[default]
    Complete,
    /// Traversal did not visit every element in the requested scope. An empty
    /// [`TruncationReasons`] represents truncation reported without specific
    /// reason tags (for example, by an older peer or an unknown future tag).
    Truncated(TruncationReasons),
}

impl Completeness {
    pub const fn is_complete(self) -> bool {
        matches!(self, Self::Complete)
    }

    pub const fn is_truncated(self) -> bool {
        matches!(self, Self::Truncated(_))
    }

    pub const fn reasons(self) -> TruncationReasons {
        match self {
            Self::Complete => TruncationReasons::empty(),
            Self::Truncated(reasons) => reasons,
        }
    }

    /// Build from a bitmask: empty means `Complete`, non-empty means `Truncated`.
    pub const fn from_reasons(reasons: TruncationReasons) -> Self {
        if reasons.is_empty() {
            Self::Complete
        } else {
            Self::Truncated(reasons)
        }
    }

    /// Build from a legacy `truncated: bool` field with no reason breakdown.
    pub const fn from_legacy_truncated(truncated: bool) -> Self {
        if truncated {
            Self::Truncated(TruncationReasons::empty())
        } else {
            Self::Complete
        }
    }

    /// Decode from wire fields (`truncated` + optional `truncationReasons` array).
    /// Fails closed: a non-empty reasons array marks the snapshot `Truncated`
    /// even if all tags are unrecognized or `truncated` was omitted.
    pub fn from_wire_json(truncated: Option<bool>, reasons: Option<&Value>) -> Self {
        if let Some(Value::Array(items)) = reasons
            && !items.is_empty()
        {
            let parsed = TruncationReasons::from_tags(items.iter().filter_map(Value::as_str));
            return Self::Truncated(parsed);
        }
        Self::from_legacy_truncated(truncated.unwrap_or(false))
    }

    /// Decode from typed wire fields (`truncated: bool` and `Vec<String>`).
    /// Fails closed on any non-empty reason list.
    pub fn from_wire_parts(truncated: bool, reason_tags: &[String]) -> Self {
        if !reason_tags.is_empty() {
            let parsed = TruncationReasons::from_tags(reason_tags.iter().map(String::as_str));
            return Self::Truncated(parsed);
        }
        Self::from_legacy_truncated(truncated)
    }

    /// Combine two completeness values: complete only when both are complete.
    #[must_use]
    pub const fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::Complete, Self::Complete) => Self::Complete,
            (a, b) => Self::Truncated(a.reasons().union(b.reasons())),
        }
    }

    /// Add one or more truncation reasons, upgrading `Complete` to `Truncated`
    /// when `reason` is non-empty.
    #[must_use]
    pub const fn with_reason(self, reason: TruncationReasons) -> Self {
        if reason.is_empty() {
            self
        } else {
            Self::Truncated(self.reasons().union(reason))
        }
    }

    pub fn wire_tags(self) -> Vec<&'static str> {
        self.reasons().to_tags()
    }

    pub fn wire_owned_tags(self) -> Vec<String> {
        self.reasons().to_owned_tags()
    }
}

/// One accessibility tree read paired with its [`Completeness`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeSnapshot {
    pub tree: String,
    pub completeness: Completeness,
}

impl TreeSnapshot {
    pub fn new(tree: impl Into<String>, completeness: Completeness) -> Self {
        Self {
            tree: tree.into(),
            completeness,
        }
    }

    pub fn complete(tree: impl Into<String>) -> Self {
        Self::new(tree, Completeness::Complete)
    }

    pub fn truncated(tree: impl Into<String>, reasons: TruncationReasons) -> Self {
        Self::new(tree, Completeness::Truncated(reasons))
    }

    pub const fn is_complete(&self) -> bool {
        self.completeness.is_complete()
    }

    pub const fn is_truncated(&self) -> bool {
        self.completeness.is_truncated()
    }

    pub const fn reasons(&self) -> TruncationReasons {
        self.completeness.reasons()
    }

    /// A row edit can describe an update only if order, nesting and
    /// unnumbered lines (such as depth limits) still match.
    pub fn same_layout(&self, after: &Self) -> bool {
        self.layout().eq(after.layout())
    }

    fn layout(&self) -> impl Iterator<Item = &str> {
        self.tree
            .lines()
            .map(|line| match (number(line), line.split_once(']')) {
                (Some(_), Some((prefix, _))) => prefix,
                _ => line,
            })
    }

    /// Whether `whole` has every row of this tree, in the same order.
    fn is_part_of(&self, whole: &Self) -> bool {
        let mut rows = whole.layout();
        self.layout().all(|row| rows.any(|other| other == row))
    }

    /// What changed from `self` (before) to `after`, by element number.
    ///
    /// Edits (`~`) are always reported for elements visited in both snapshots.
    /// Additions (`+`) are emitted only when `self` is [`Completeness::Complete`]:
    /// when `self` is truncated, newly visible numbers may have already existed
    /// beyond its truncation boundary. Deletions (`-`) are emitted only when
    /// `after` is [`Completeness::Complete`]: when `after` is truncated, absent
    /// numbers may still exist past its truncation boundary.
    pub fn diff(&self, after: &Self) -> Option<String> {
        let old: FxHashMap<usize, &str> = self
            .tree
            .lines()
            .filter_map(|l| Some((number(l)?, l.trim_start())))
            .collect();
        let mut seen = FxHashSet::default();
        let mut out = Vec::new();
        for line in after.tree.lines() {
            let Some(n) = number(line) else { continue };
            seen.insert(n);
            let line = line.trim_start();
            match old.get(&n) {
                None if self.is_complete() => out.push(format!("+ {line}")),
                None => {}
                Some(was) if *was != line => out.push(format!("~ {line}")),
                Some(_) => {}
            }
        }
        if after.is_complete() {
            for line in self.tree.lines() {
                if let Some(n) = number(line)
                    && !seen.contains(&n)
                {
                    out.push(format!("- {}", line.trim_start()));
                }
            }
        }
        (!out.is_empty()).then(|| out.join("\n"))
    }

    /// Merge visited numbered elements from a truncated `partial` snapshot into
    /// `self`, keeping any unseen elements from `self`.
    ///
    /// Element numbers are stable across truncated reads (unseen IDs are never
    /// retired and new elements receive fresh IDs); each element number is
    /// emitted at most once so reordered or shifted partial reads cannot
    /// duplicate entries, and any later complete snapshot replaces the merged
    /// baseline wholesale.
    ///
    /// When `self` is [`Completeness::Complete`], the merged snapshot remains
    /// [`Completeness::Complete`] because it still reflects every known element
    /// updated with all observed edits/additions. When `self` is
    /// [`Completeness::Truncated`], completeness remains truncated with combined
    /// reasons.
    #[must_use]
    pub fn merge_partial(&self, partial: &Self) -> Self {
        let mut updates: FxHashMap<usize, &str> = FxHashMap::default();
        let mut partial_order: Vec<usize> = Vec::new();
        for line in partial.tree.lines() {
            let Some(n) = number(line) else { continue };
            if updates.insert(n, line).is_none() {
                partial_order.push(n);
            }
        }
        let mut kept = FxHashSet::default();
        let mut merged = Vec::new();
        for line in self.tree.lines() {
            if let Some(n) = number(line) {
                if kept.insert(n) {
                    merged.push(updates.get(&n).copied().unwrap_or(line));
                }
            } else {
                merged.push(line);
            }
        }
        for n in partial_order {
            if kept.insert(n)
                && let Some(&line) = updates.get(&n)
            {
                merged.push(line);
            }
        }
        let completeness = match self.completeness {
            Completeness::Complete => Completeness::Complete,
            Completeness::Truncated(_) => self.completeness.merge(partial.completeness),
        };
        Self::new(merged.join("\n"), completeness)
    }

    /// Build a reporting baseline when promoting from a truncated `prior`
    /// baseline to a complete `self` snapshot: retain `prior`'s lines for every
    /// element number already observed in `prior` (so observable edits and
    /// deletions on visited elements remain visible in subsequent diffs), and
    /// keep `self`'s lines for previously unseen elements (so recovery never
    /// invents fake `+` additions).
    #[must_use]
    pub fn overlay_prior(&self, prior: &Self) -> Self {
        self.merge_partial(prior)
    }
}

/// Maximum stored baselines per session.
pub const MAX_BASELINES: usize = 64;
/// Total allocated bytes of the cached tree strings per session.
pub(super) const MAX_TREE_BYTES: usize = 1024 * 1024;

/// Display, window and requested subtree and depth.
pub type BaselineKey = (i64, i64, Scope);

/// Which numbers a reply makes available for a future compact read.
#[derive(Clone, Copy)]
pub enum Delivery {
    State,
    Changes,
    WaitOnly,
}

/// Window reads ordered from least to most recently used.
#[derive(Debug)]
pub struct TreeBaselines {
    entries: Vec<(BaselineKey, TreeSnapshot, bool)>,
    max_entries: usize,
}

impl Default for TreeBaselines {
    fn default() -> Self {
        Self::with_capacity(MAX_BASELINES)
    }
}

impl TreeBaselines {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries,
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn position(&self, key: &BaselineKey) -> Option<usize> {
        self.entries.iter().rposition(|(k, ..)| k == key)
    }

    /// Return the prior baseline. Partial reads update only the rows visited.
    pub fn record(
        &mut self,
        display: i64,
        window: i64,
        scope: Scope,
        snapshot: TreeSnapshot,
    ) -> Option<TreeSnapshot> {
        self.update((display, window, scope), snapshot, Delivery::State)
    }

    /// Waits can compare against any observation. Only return a baseline for
    /// compact output when the agent could reconstruct its numbered rows.
    pub fn update(
        &mut self,
        key: BaselineKey,
        snapshot: TreeSnapshot,
        delivery: Delivery,
    ) -> Option<TreeSnapshot> {
        if self.max_entries == 0 {
            return None;
        }
        let previous = self.position(&key).map(|i| self.entries.remove(i));
        let before = previous
            .as_ref()
            .filter(|(_, _, shown)| *shown)
            .map(|(_, tree, _)| tree);
        let unchanged = before == Some(&snapshot);
        let merged = previous
            .as_ref()
            .filter(|(_, _, shown)| *shown || matches!(delivery, Delivery::WaitOnly))
            .filter(|_| snapshot.is_truncated())
            .map(|(_, tree, _)| tree.merge_partial(&snapshot));
        let next = merged.as_ref().unwrap_or(&snapshot);
        let shown = match delivery {
            Delivery::State => snapshot.is_part_of(next),
            Delivery::Changes => {
                before.is_none_or(|before| before.is_complete() && before.same_layout(next))
            }
            Delivery::WaitOnly => unchanged,
        };
        let next = merged.unwrap_or(snapshot);
        let before = previous.and_then(|(_, tree, visible)| visible.then_some(tree));
        let mut bytes = next.tree.capacity();
        if bytes > MAX_TREE_BYTES {
            return before;
        }
        let keep = self
            .entries
            .iter()
            .rev()
            .take(self.max_entries - 1)
            .take_while(|(_, tree, _)| {
                bytes += tree.tree.capacity();
                bytes <= MAX_TREE_BYTES
            })
            .count();
        self.entries.drain(..self.entries.len() - keep);
        self.entries.push((key, next, shown));
        before
    }

    /// Refresh this baseline's recency.
    pub fn get(&mut self, display: i64, window: i64, scope: Scope) -> Option<&TreeSnapshot> {
        let i = self.position(&(display, window, scope))?;
        self.entries[i..].rotate_left(1);
        self.entries.last().map(|(_, snapshot, _)| snapshot)
    }

    pub fn peek(&self, display: i64, window: i64, scope: Scope) -> Option<&TreeSnapshot> {
        self.position(&(display, window, scope))
            .map(|i| &self.entries[i].1)
    }

    pub fn forget(&mut self, key: &BaselineKey) {
        self.entries.retain(|(k, ..)| k != key);
    }

    pub fn invalidate_window(&mut self, display: i64, window: i64) {
        self.entries
            .retain(|&((d, w, _), ..)| d != display || w != window);
    }

    pub fn invalidate_display(&mut self, display: i64) {
        self.entries.retain(|&((d, _, _), ..)| d != display);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
