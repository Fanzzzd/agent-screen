use super::{
    Avail, DisplayId, Entry, Ev, Event, Pst, Slot, St, Turn, Waiter, Want, WindowId, holder_state,
    peer,
};
use crate::held::{Held, Place};
use crate::model::Displays;
#[cfg(not(test))]
use crate::prelude::*;

impl<H> Displays<H> {
    /// The holder's state for a waiter.
    fn turn_pst(&self, window: WindowId, slot: &Slot, now_ms: u64) -> Pst {
        if self.turn_holder(slot.holder).takeover {
            return Pst::User;
        }
        match slot.turn {
            Turn::Done => Pst::Done,
            Turn::Free => Pst::Free,
            Turn::Use => match self.turn_avail(window, now_ms) {
                Some(Avail::Visit) => Pst::Idle,
                _ => Pst::Use,
            },
        }
    }

    /// The `turns` entries display `reader` reads now: every window whose
    /// state involves it, or only `only`, and every change its session has
    /// not heard yet, which counts as heard from now on.
    pub fn turn_entries(
        &mut self,
        reader: DisplayId,
        only: Option<WindowId>,
        now_ms: u64,
    ) -> Vec<Entry> {
        let mine = |d: &Self, id: DisplayId| id == reader || d.same_session(id, reader);
        let (heard, kept): (Vec<Event>, Vec<Event>) = core::mem::take(&mut self.turns.events)
            .into_iter()
            .partition(|e| mine(self, e.to));
        self.turns.events = kept;
        let secs = |since: u64| now_ms.saturating_sub(since) / 1000;
        let mut entries: Vec<Entry> = Vec::new();
        for (&w, slot) in self.turns.slots() {
            let event = heard.iter().find(|e| e.w == w);
            if only.is_some_and(|o| o != w) && event.is_none() {
                continue;
            }
            let mut entry = if slot.holder == reader {
                let others: Vec<&Waiter> = slot
                    .waiters
                    .iter()
                    .filter(|x| x.display != reader && !x.expired(now_ms))
                    .collect();
                let mut e = Entry::bare(w, &slot.app, St::of(slot.turn));
                e.n = others.len();
                let live_next = self.next_waiter(slot, now_ms);
                if let Some(first) = live_next.or_else(|| others.first().copied()) {
                    let peer_label = self.peer_of(first.display);
                    e.peer.clone_from(&peer_label);
                    e.s = Some(secs(first.since_ms));
                }
                if let Some(next) = live_next
                    && (next.purpose.is_some() || next.expect_secs.is_some())
                {
                    e.want = Some(Want {
                        peer: self.peer_of(next.display).unwrap_or_default(),
                        purpose: next.purpose.clone(),
                        s: next.expect_secs,
                    });
                }
                e.from = slot
                    .away
                    .as_ref()
                    .filter(|a| a.from != reader)
                    .and_then(|a| self.peer_of(a.from));
                (e.n > 0 || e.from.is_some() || event.is_some()).then_some(e)
            } else if let Some(away) = slot.away.as_ref().filter(|a| a.from == reader) {
                let mut e = Entry::bare(w, &slot.app, St::Away);
                e.peer = self.peer_of(slot.holder);
                e.s = Some(secs(away.since_ms));
                e.purpose.clone_from(&slot.purpose);
                e.eta = slot.eta_secs(now_ms);
                Some(e)
            } else if let Some(waiter) = slot
                .waiters
                .iter()
                .find(|x| x.display == reader && !x.expired(now_ms))
            {
                let mut e = Entry::bare(w, &slot.app, St::Wait);
                e.peer = self.peer_of(slot.holder);
                e.pst = Some(self.turn_pst(w, slot, now_ms));
                e.s = Some(secs(waiter.since_ms));
                e.purpose.clone_from(&slot.purpose);
                e.eta = slot.eta_secs(now_ms);
                Some(e)
            } else {
                None
            };
            if entry.is_none()
                && let Some(event) = event
            {
                entry = Some(Entry::bare(
                    w,
                    &slot.app,
                    match event.ev {
                        Ev::Left => St::Gone,
                        Ev::Went => St::Away,
                        Ev::Got | Ev::Back => St::Use,
                    },
                ));
            }
            if let Some(mut e) = entry {
                if let Some(event) = event {
                    e.ev = Some(event.ev);
                    e.why = event.why;
                    if e.peer.is_none() {
                        e.peer.clone_from(&event.peer);
                    }
                    if e.s.is_none() {
                        e.s = event.s;
                    }
                }
                entries.push(e);
            }
        }
        // A change to a window that has no slot left.
        for event in &heard {
            if entries.iter().any(|e| e.w == event.w) {
                continue;
            }
            let mut e = Entry::bare(
                event.w,
                &event.app,
                match event.ev {
                    Ev::Left => St::Gone,
                    Ev::Went => St::Away,
                    Ev::Got | Ev::Back => St::Use,
                },
            );
            e.peer.clone_from(&event.peer);
            e.s = event.s;
            e.ev = Some(event.ev);
            e.why = event.why;
            entries.push(e);
        }
        entries
    }

    /// The `held` entry for window `window` of `app` that `held` names, at
    /// monotonic `now_ms`, read fresh from the holder's display: what
    /// `launch_app` says when the running app's window is with another live
    /// session. None for a Review Display, or a holder that has ended.
    pub fn turn_entry(
        &self,
        held: &Held,
        window: WindowId,
        app: &str,
        now_ms: u64,
    ) -> Option<Entry> {
        if held.place == Place::Review {
            return None;
        }
        let d = self.get(held.display).filter(|d| d.is_live())?;
        let owner = d.owner.as_ref()?;
        let status = self.holder_status_at(d.id, now_ms)?;
        let (pst, s) = holder_state(&status.liveness, d.takeover);
        let mut e = Entry::bare(window, app, St::Held);
        e.peer = Some(peer(&owner.client, &owner.title));
        e.pst = Some(match self.turns.slot(window).map(|s| s.turn) {
            Some(Turn::Free) => Pst::Free,
            Some(Turn::Done) => Pst::Done,
            _ => pst,
        });
        e.s = Some(s);
        if let Some(slot) = self.turns.slot(window) {
            e.purpose.clone_from(&slot.purpose);
            e.eta = slot.eta_secs(now_ms);
        }
        Some(e)
    }
}
