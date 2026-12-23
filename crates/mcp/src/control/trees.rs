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
    fn with_trees<R>(&self, f: impl FnOnce(&mut TreeBaselines, &mut u64) -> R) -> R {
        const MAX_CACHED_SESSIONS: usize = 32;
        let key = SESSION_KEY.try_with(Clone::clone).unwrap_or_default();
        let Trees { sessions, epoch } = &mut *self.trees.lock();
        if sessions.len() >= MAX_CACHED_SESSIONS && !sessions.contains_key(&key) {
            return f(&mut TreeBaselines::with_capacity(0), epoch);
        }
        let trees = sessions.entry(key.clone()).or_default();
        let result = f(trees, epoch);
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
        self.with_trees(|trees, _| trees.shown(key).cloned())
    }

    /// Take an answer's tree as seen. When trees were dropped since it was read, it may be
    /// one of them, and what came before it is no longer what the agent saw last.
    pub(crate) fn saw(&self, seen: SeenTree) {
        self.with_trees(|trees, epoch| {
            if seen.epoch == *epoch {
                trees.update(seen.key, seen.snapshot, seen.delivery);
            } else {
                trees.forget(&seen.key);
            }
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
        self.with_trees(|trees, _| trees.record(display, window, scope, snapshot))
    }

    /// A window's latest stored tree snapshot in a scope.
    pub fn last_tree(&self, display: i64, window: i64, scope: Scope) -> Option<TreeSnapshot> {
        self.with_trees(|trees, _| trees.get(display, window, scope).cloned())
    }

    /// Drop every cached tree baseline for a window that closed or left.
    pub fn invalidate_window_trees(&self, display: i64, window: i64) {
        self.with_trees(|trees, epoch| {
            *epoch += 1;
            trees.invalidate_window(display, window);
        });
    }

    /// Drop every cached tree baseline for a display that ended.
    pub fn invalidate_display_trees(&self, display: i64) {
        self.with_trees(|trees, epoch| {
            *epoch += 1;
            trees.invalidate_display(display);
        });
    }
}
