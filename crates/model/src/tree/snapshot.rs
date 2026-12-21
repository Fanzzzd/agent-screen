//! Completeness tracking, diffing, and baseline storage for accessibility tree
//! snapshots.
//!
//! A snapshot is either [`Completeness::Complete`] (every node in its requested
//! [`Scope`] was visited) or [`Completeness::Truncated`] (traversal stopped at
//! a safety cap, deadline, or subtree read error). Diffing against a truncated
//! `after` snapshot never emits `-` deletions because absent nodes may still
//! exist beyond the truncation boundary, and [`TreeBaselines`] never replaces a
//! complete baseline with a truncated read.

use crate::host::HashMap;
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

    /// What changed from `self` (before) to `after`, by element number.
    ///
    /// Additions (`+`) and edits (`~`) are always reported for elements visited
    /// in `after`. Deletions (`-`) are emitted ONLY when `after` is
    /// [`Completeness::Complete`]: when `after` is truncated, absent numbers may
    /// still exist past the truncation boundary and must never be reported as
    /// deleted.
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
                None => out.push(format!("+ {line}")),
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
}

/// Key for a stored baseline tree snapshot: `(display_id, window_id, scope)`.
pub type BaselineKey = (i64, i64, Scope);

/// Stores the last tree snapshot per `(display, window, scope)` for diffs and
/// `wait_for_change` baselines without letting truncated reads corrupt complete
/// baselines.
#[derive(Debug, Default)]
pub struct TreeBaselines {
    entries: HashMap<BaselineKey, TreeSnapshot>,
}

impl TreeBaselines {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a new snapshot and return the baseline to diff it against.
    ///
    /// Invariant: a [`Completeness::Truncated`] snapshot never replaces an
    /// existing [`Completeness::Complete`] baseline. Keeping the complete
    /// baseline prevents both false `-` deletions now and false `+` churn when
    /// a later read completes. A `Complete` snapshot always promotes a
    /// `Truncated` baseline, and `Truncated -> Truncated` advances to the newer
    /// truncated snapshot.
    pub fn record(
        &mut self,
        display: i64,
        window: i64,
        scope: Scope,
        snapshot: TreeSnapshot,
    ) -> Option<TreeSnapshot> {
        let key = (display, window, scope);
        if let Some(existing) = self.entries.get(&key)
            && existing.is_complete()
            && snapshot.is_truncated()
        {
            return Some(existing.clone());
        }
        self.entries.insert(key, snapshot)
    }

    pub fn get(&self, display: i64, window: i64, scope: Scope) -> Option<&TreeSnapshot> {
        self.entries.get(&(display, window, scope))
    }

    /// Drop every cached baseline for a window (for example, when it closes or
    /// leaves the display).
    pub fn invalidate_window(&mut self, display: i64, window: i64) {
        self.entries
            .retain(|&(d, w, _), _| !(d == display && w == window));
    }

    /// Drop every cached baseline for a display (for example, when the display
    /// ends or is removed).
    pub fn invalidate_display(&mut self, display: i64) {
        self.entries.retain(|&(d, _, _), _| d != display);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
    }
}
