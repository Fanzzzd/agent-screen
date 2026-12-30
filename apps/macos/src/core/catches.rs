//! The catches `Core` keeps on the apps its displays started.

use super::Core;
use crate::mac::catch::{Catch, Hold};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::kept_catches::KeptCatches;

/// Dropped from here, a catch moves no window any more, whether its app
/// has taken it yet or not (`Hold`).
pub(crate) type Kept = KeptCatches<Hold, Catch>;

impl Core {
    /// Note the windows the user made in display `id`'s apps, which the
    /// kept catches left alone.
    pub(crate) fn sync_user_made(&mut self, id: DisplayId) {
        let made: Vec<u32> = self.kept_catches.on(id).flat_map(Catch::skipped).collect();
        self.displays.mark_user_made(id, made);
    }

    /// Prove those of `targets` that a kept catch on display `id` judged the
    /// session opened. A window no catch has judged stays unproven.
    pub(crate) fn prove_opened(&mut self, id: DisplayId, targets: &[WindowTarget]) {
        self.sync_user_made(id);
        let opened: Vec<WindowTarget> = self
            .kept_catches
            .on(id)
            .flat_map(Catch::opened)
            .filter(|window| targets.contains(window))
            .collect();
        self.displays.prove_opened(id, &opened);
    }
}
