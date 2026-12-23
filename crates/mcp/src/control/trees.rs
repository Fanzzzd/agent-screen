//! The trees each session has seen, which later answers build on.

use super::{Control, SESSION_KEY};
use agent_screen_model::tree::{BaselineKey, Delivery, Scope, TreeBaselines, TreeSnapshot};
use rustc_hash::FxHashMap;

#[derive(Default)]
pub(super) struct Trees {
    sessions: FxHashMap<String, TreeBaselines>,
    /// Grows whenever a tree is dropped, so an answer read before cannot bring it back.
    epoch: u64,
}

/// The tree in an answer. Later answers build on it once `Control::saw` has it.
pub(crate) struct SeenTree {
    pub epoch: u64,
    pub key: BaselineKey,
    pub snapshot: TreeSnapshot,
    pub delivery: Delivery,
}

impl Control {
    fn with_trees<R>(&self, f: impl FnOnce(&mut TreeBaselines) -> R) -> R {
        const MAX_CACHED_SESSIONS: usize = 32;
        let key = SESSION_KEY.try_with(Clone::clone).unwrap_or_default();
        let sessions = &mut self.trees.lock().sessions;
        if sessions.len() >= MAX_CACHED_SESSIONS && !sessions.contains_key(&key) {
            return f(&mut TreeBaselines::with_capacity(0));
        }
        let trees = sessions.entry(key.clone()).or_default();
        let result = f(trees);
        if trees.is_empty() {
            sessions.remove(&key);
        }
        result
    }

    /// Drop every session's trees with the connection they were read over.
    pub(super) fn forget_trees(&self) {
        let mut trees = self.trees.lock();
        trees.sessions.clear();
        trees.epoch += 1;
    }

    pub(crate) fn tree_epoch(&self) -> u64 {
        self.trees.lock().epoch
    }

    /// The tree a compact answer can build on: one the agent has seen.
    pub(crate) fn seen_tree(&self, key: &BaselineKey) -> Option<TreeSnapshot> {
        self.with_trees(|trees| trees.shown(key).cloned())
    }

    /// Take an answer's tree as seen, unless trees were dropped since it was read.
    pub(crate) fn saw(&self, seen: SeenTree) {
        if seen.epoch != self.tree_epoch() {
            return;
        }
        self.with_trees(|trees| {
            trees.update(seen.key, seen.snapshot, seen.delivery);
        });
    }

    /// Record a window's latest tree snapshot and return the baseline to diff
    /// against. Truncated snapshots never overwrite a complete baseline.
    #[cfg(test)]
    pub fn record_tree(
        &self,
        display: i64,
        window: i64,
        scope: Scope,
        snapshot: TreeSnapshot,
    ) -> Option<TreeSnapshot> {
        self.with_trees(|trees| trees.record(display, window, scope, snapshot))
    }

    /// A window's latest stored tree snapshot in a scope.
    pub fn last_tree(&self, display: i64, window: i64, scope: Scope) -> Option<TreeSnapshot> {
        self.with_trees(|trees| trees.get(display, window, scope).cloned())
    }

    /// Drop every cached tree baseline for a window that closed or left.
    pub fn invalidate_window_trees(&self, display: i64, window: i64) {
        self.trees.lock().epoch += 1;
        self.with_trees(|trees| trees.invalidate_window(display, window));
    }

    /// Drop every cached tree baseline for a display that ended.
    pub fn invalidate_display_trees(&self, display: i64) {
        self.trees.lock().epoch += 1;
        self.with_trees(|trees| trees.invalidate_display(display));
    }
}
