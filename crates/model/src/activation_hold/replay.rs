use super::{
    Action, ArmGen, Context, Duration, Edge, InFlight, Key, Outcome, Phase, PressId, QUARANTINE,
    QuarantinedPress, QueuedKey, Release, TopState, Watch,
};

impl<E> TopState<E> {
    pub fn verification(&self) -> Option<(Watch, Duration)> {
        let h = self.hold.as_ref()?;
        (self.phase() == Phase::Verifying).then(|| (h.watch.clone(), h.deadline))
    }

    pub fn verifying(&self, generation: ArmGen) -> bool {
        self.phase() == Phase::Verifying
            && self
                .hold
                .as_ref()
                .is_some_and(|h| h.watch.id.1 == generation)
    }

    pub fn verified(&mut self, generation: ArmGen, ok: bool) {
        if self.verifying(generation) {
            if ok {
                self.closing = Some(Phase::Draining);
            } else {
                self.abort_current("verification failed");
            }
        }
    }

    pub fn expected_user(&self) -> Option<i32> {
        self.hold.as_ref().map(|h| h.watch.user)
    }

    pub fn can_wait_for_return(&self, ctx: Context) -> bool {
        self.hold.as_ref().is_some_and(|h| {
            !h.aborted
                && !h.saw_user_click
                && ctx.now < h.deadline
                && ctx.epoch == Some(h.watch.epoch)
                && (ctx.activations < h.watch.activations + 2 || h.watch.returned(ctx))
                && !self.user_switched(h.watch.id)
        })
    }

    pub fn can_send(&self, ctx: Context) -> bool {
        self.can_wait_for_return(ctx) && self.hold.as_ref().is_some_and(|h| h.watch.returned(ctx))
    }

    fn pop(&mut self) -> Option<QueuedKey<E>> {
        let h = self.hold.as_mut()?;
        h.batch
            .pop_front()
            .or_else(|| h.post_close_live.pop_front())
    }

    fn replace(&mut self, key: Key) {
        self.suppressed.retain(|(k, _)| *k != key);
        if let Some(i) = self.accepted.iter().position(|(k, ..)| *k == key) {
            let (_, _, pid) = self.accepted.swap_remove(i);
            self.releases.push(Release::Synthesize(pid, key));
        }
    }

    pub(super) fn suppress(&mut self, key: Key, p: PressId) {
        self.replace(key);
        self.suppressed.push((key, p));
        self.stats.discarded_keys += 1;
    }

    pub(super) fn origin(&mut self, key: Key) -> Option<i32> {
        let i = self.down_keys.iter().position(|(k, _)| *k == key)?;
        Some(self.down_keys.swap_remove(i).1)
    }

    pub(super) fn release_open(&mut self, key: Key, p: PressId, event: E) {
        self.suppressed.retain(|(_, id)| *id != p);
        if let Some(q) = self.quarantined.iter_mut().find(|q| q.press == Some(p)) {
            q.buffered_up = Some(event);
        } else if let Some(i) = self.accepted.iter().position(|(_, id, _)| *id == p) {
            let (_, _, dest) = self.accepted.swap_remove(i);
            self.releases.push(Release::Route(Some(dest), event));
        }
        if let Some(h) = &mut self.hold {
            h.open.retain(|entry| *entry != (key, p));
        }
    }

    fn discard(&mut self, item: QueuedKey<E>) {
        let QueuedKey {
            edge,
            key,
            press,
            event,
        } = item;
        match (edge, press) {
            (Edge::Down, Some(p)) => self.suppress(key, p),
            (Edge::Up, Some(p)) => self.release_open(key, p, event),
            (Edge::Up, None) => {
                let orig = self.origin(key);
                self.releases.push(Release::Route(orig, event));
            }
            _ => self.stats.discarded_keys += 1,
        }
    }

    pub(super) fn discard_remaining(&mut self) {
        while let Some(item) = self.pop() {
            self.discard(item);
        }
    }

    pub(super) fn end(&mut self) {
        debug_assert!(self.in_flight.is_none());
        debug_assert!(self.suppressed.iter().enumerate().all(|(i, (key, _))| {
            !self.suppressed[..i].iter().any(|(k, _)| k == key)
                && !self.accepted.iter().any(|(k, ..)| k == key)
        }));
        debug_assert!(
            self.accepted
                .iter()
                .enumerate()
                .all(|(i, (key, ..))| !self.accepted[..i].iter().any(|(k, ..)| k == key))
        );
        debug_assert!(
            self.suppressed_buttons
                .iter()
                .enumerate()
                .all(|(i, (b, _))| !self.suppressed_buttons[..i].iter().any(|(k, _)| k == b))
        );
        if let Some(h) = self.hold.take() {
            self.watches
                .retain(|w| w.id.0 != h.watch.id.0 || w.id.1 > h.watch.id.1);
            if !h.aborted && !h.saw_user_click {
                self.stats.last_end_reason = Some("returned");
            }
        }
        self.closing = None;
    }

    pub fn next_post(&mut self, ctx: Context, copy: impl Fn(&E) -> Option<E>) -> Option<(u32, E)> {
        if self.phase() != Phase::Draining || self.in_flight.is_some() {
            return None;
        }
        while let Some(item) = self.pop() {
            if !self.can_send(ctx) || self.last_seq == u32::MAX {
                self.discard(item);
                self.abort_current("delivery interrupted");
                return None;
            }
            if item.edge == Edge::Up
                && !self.accepted.iter().any(|(_, p, _)| Some(*p) == item.press)
            {
                self.discard(item);
                continue;
            }
            if item.edge == Edge::Down {
                self.replace(item.key);
            }
            self.last_seq += 1;
            let Some(event) = copy(&item.event) else {
                self.discard(item);
                self.abort_current("copy failed");
                return None;
            };
            self.in_flight = Some(InFlight {
                seq: self.last_seq,
                item,
                outcome: Outcome::Pending,
            });
            return Some((self.last_seq, event));
        }
        self.end();
        None
    }

    pub fn pending(&self, seq: u32) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|f| f.seq == seq && f.outcome == Outcome::Pending)
    }

    pub fn complete(&mut self, seq: u32, now: Duration) {
        if self.in_flight.as_ref().is_some_and(|f| f.seq == seq) {
            self.unconfirmed(now);
        }
    }

    pub(super) fn unconfirmed(&mut self, now: Duration) {
        let Some(f) = self.in_flight.take() else {
            return;
        };
        if f.outcome != Outcome::Pending {
            return;
        }
        let press = if f.item.edge == Edge::Down {
            f.item.press
        } else {
            None
        };
        self.discard(f.item);
        self.quarantined.push(QuarantinedPress {
            seq: f.seq,
            press,
            buffered_up: None,
        });
        self.quarantine_until = Some(now + QUARANTINE);
        self.stats.quarantined += 1;
        self.abort_current("unconfirmed");
    }

    pub fn echo(&mut self, seq: u32, target: i32, edge: Edge, ctx: Context) -> Action {
        if let Some(i) = self.quarantined.iter().position(|q| q.seq == seq) {
            self.quarantined.swap_remove(i);
            if self.quarantined.is_empty() {
                self.quarantine_until = None;
            }
            return Action::Drop;
        }
        if !self.pending(seq) {
            return if edge == Edge::Up {
                Action::Pass
            } else {
                Action::Drop
            };
        }
        let ok = self.can_send(ctx) && self.hold.as_ref().is_some_and(|h| h.watch.user == target);
        let Some(f) = &mut self.in_flight else {
            return Action::Drop;
        };
        let item = &f.item;
        f.outcome = Outcome::Accepted;
        if item.edge == Edge::Up {
            if let Some(i) = self
                .accepted
                .iter()
                .position(|(_, p, _)| Some(*p) == item.press)
            {
                let (_, _, dest) = self.accepted.swap_remove(i);
                self.stats.replayed += 1;
                if dest != target {
                    let Some(f) = self.in_flight.take() else {
                        return Action::Drop;
                    };
                    self.releases.push(Release::Route(Some(dest), f.item.event));
                    return Action::Drop;
                }
            }
            return Action::Pass;
        }
        if !ok {
            f.outcome = Outcome::Rejected;
            self.stats.rejected += 1;
            if item.edge == Edge::Down
                && let Some(p) = item.press
            {
                let key = item.key;
                self.suppress(key, p);
            }
            self.abort_current("rejected");
            return Action::Drop;
        }
        if item.edge == Edge::Down
            && let Some(p) = item.press
        {
            self.accepted.push((item.key, p, target));
        }
        self.stats.replayed += 1;
        Action::Pass
    }

    pub fn tap_died(&mut self, now: Duration) {
        self.stats.tap_broken += 1;
        self.abort("tap disabled");
        self.unconfirmed(now);
        self.discard_remaining();
        for (key, _, dest) in self.accepted.drain(..) {
            self.releases.push(Release::Synthesize(dest, key));
        }
        for q in self.quarantined.drain(..) {
            if let Some(up) = q.buffered_up {
                self.releases.push(Release::Route(None, up));
            }
        }
        self.quarantine_until = None;
        self.suppressed.clear();
        self.suppressed_buttons.clear();
        self.down_keys.clear();
        self.grace = None;
        self.end();
    }
}
