//! Which windows of a display's apps are the user's (ADR 0007): one
//! attribution that the strays listing, the launch watch and the claims
//! heal all read.

use super::Core;
use crate::model::DisplayId;
use std::collections::HashSet;

impl Core {
    /// Note the windows the display's catches left with the user, as made
    /// by them, on the display's record.
    pub(crate) fn sync_user_made(&mut self, id: DisplayId) {
        let made: Vec<u32> = self
            .kept_catches
            .iter()
            .filter(|(display, _)| *display == id)
            .flat_map(|(_, k)| k.skipped())
            .collect();
        if let Some(d) = self.displays.get_mut(id) {
            d.user_made.extend(made);
        }
    }

    /// The windows of the display's apps that are the user's: made by them,
    /// taken back, or left with them undecided. A started app's process
    /// never makes one of these the agent's.
    pub(crate) fn users_windows(&mut self, id: DisplayId) -> HashSet<u32> {
        self.sync_user_made(id);
        let undecided = self
            .kept_catches
            .iter()
            .filter(|(display, _)| *display == id)
            .flat_map(|(_, k)| k.undecided());
        let left = self
            .left_alone
            .iter()
            .filter(|(display, _)| *display == id)
            .map(|(_, w)| *w);
        let mut theirs: HashSet<u32> = undecided.chain(left).collect();
        if let Some(d) = self.displays.get(id) {
            theirs.extend(d.user_made.iter().chain(&d.returned).copied());
        }
        theirs
    }

    /// What the displays hold for the claims heal (`stranding::Held`),
    /// with every display's user windows (`users_windows`) left out.
    pub(crate) fn held_for_heal(&mut self) -> agent_screen_model::stranding::Held {
        #[expect(
            clippy::needless_collect,
            reason = "the ids end the borrow of the displays before `users_windows` takes self mutably"
        )]
        let ids: Vec<DisplayId> = self.displays.list.iter().map(|d| d.id).collect();
        let users: Vec<u32> = ids
            .into_iter()
            .flat_map(|id| self.users_windows(id))
            .collect();
        let mut held = agent_screen_model::stranding::Held::of(&self.displays);
        held.users.extend(users);
        held
    }
}
