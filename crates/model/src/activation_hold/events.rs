use super::{Action, Context, Edge, Key, MAX_EVENTS, Mouse, QueuedKey, Release, TopState, Watch};

impl<E> TopState<E> {
    pub(super) fn latest(&self, pid: i32) -> Option<&Watch> {
        self.watches
            .iter()
            .filter(|w| w.id.0 == pid)
            .max_by_key(|w| w.id.1)
    }

    pub fn mouse(&mut self, mouse: Mouse, target: i32, ctx: Context) -> Action {
        let (button, window) = match mouse {
            Mouse::Drag(b) | Mouse::Up(b) => {
                if let Some(i) = self.suppressed_buttons.iter().position(|(n, _)| *n == b) {
                    if matches!(mouse, Mouse::Up(_)) {
                        self.suppressed_buttons.swap_remove(i);
                    }
                    return Action::Drop;
                }
                return Action::Pass;
            }
            Mouse::Scroll => {
                if self.hold.as_ref().is_some_and(|h| h.watch.id.0 == target) {
                    self.stats.suppressed_scrolls += 1;
                    return Action::Drop;
                }
                return Action::Pass;
            }
            Mouse::Down(b, w) => (b, w),
        };
        self.suppressed_buttons.retain(|(b, _)| *b != button);
        if target <= 0 || window == 0 {
            self.cancel("unknown target");
            return Action::Pass;
        }
        if let Some(h) = &mut self.hold
            && h.watch.user == target
        {
            h.saw_user_click = true;
            self.abort_current("user click");
            return Action::Pass;
        }
        let Some(w) = self
            .hold
            .as_ref()
            .map(|h| &h.watch)
            .or_else(|| self.latest(target))
        else {
            if self.watches.iter().any(|w| w.user != target) {
                self.cancel("user switched");
            }
            return Action::Pass;
        };
        if target != w.id.0
            || w.existed.binary_search(&window).is_ok()
            || self.hold.is_none() && ctx.user_acted != w.user_acted
        {
            self.cancel("user switched");
            return Action::Pass;
        }
        if self.trigger(w.id, None, ctx) {
            let id = self.press();
            self.suppressed_buttons.push((button, id));
            self.stats.suppressed_clicks += 1;
            return Action::Drop;
        }
        Action::Pass
    }

    fn pre_hold_up(&mut self, key: Key, target: i32, event: E) -> Action {
        let orig = self.origin(key);
        if let Some(pid) = orig
            && pid != target
            && self.hold.as_ref().is_some_and(|h| h.watch.id.0 == target)
        {
            self.releases.push(Release::Route(Some(pid), event));
            return Action::Drop;
        }
        Action::Pass
    }

    fn queued(&self, key: Key) -> bool {
        self.hold.as_ref().is_some_and(|h| {
            h.open.iter().any(|(k, _)| *k == key)
                || h.batch
                    .iter()
                    .chain(&h.post_close_live)
                    .any(|q| q.key == key)
        }) || self.in_flight.as_ref().is_some_and(|f| f.item.key == key)
    }

    fn continuation(
        &mut self,
        key: Key,
        edge: Edge,
        target: i32,
        event: &mut Option<E>,
    ) -> Option<Action> {
        if self.queued(key) {
            return None;
        }
        if let Some(i) = self.suppressed.iter().position(|(k, _)| *k == key) {
            if edge == Edge::Repeat {
                return Some(Action::Drop);
            }
            let (_, p) = self.suppressed.swap_remove(i);
            if edge == Edge::Up {
                if let Some(q) = self.quarantined.iter_mut().find(|q| q.press == Some(p)) {
                    q.buffered_up = event.take();
                }
                return Some(Action::Drop);
            }
        }
        if let Some(i) = self.accepted.iter().position(|(k, ..)| *k == key) {
            if edge == Edge::Repeat {
                return Some(if self.accepted[i].2 == target {
                    Action::Pass
                } else {
                    Action::Drop
                });
            }
            let (_, _, dest) = self.accepted.swap_remove(i);
            if edge == Edge::Up {
                if dest == target {
                    return Some(Action::Pass);
                }
                self.releases
                    .push(Release::Route(Some(dest), event.take()?));
                return Some(Action::Drop);
            }
            self.releases.push(Release::Synthesize(dest, key));
        }
        None
    }

    pub fn key(&mut self, key: Key, edge: Edge, target: i32, event: E, ctx: Context) -> Action {
        let mut event = Some(event);
        if let Some(a) = self.continuation(key, edge, target, &mut event) {
            return a;
        }
        let Some(event) = event else {
            return Action::Drop;
        };
        if self.hold.is_none()
            && edge == Edge::Down
            && let Some(w) = self.latest(target)
        {
            self.trigger(w.id, None, ctx);
        }
        let pass_live = self.hold.as_ref().is_none_or(|h| {
            (h.aborted || h.saw_user_click)
                && self.in_flight.is_some()
                && target == h.watch.user
                && !self.queued(key)
        });
        if pass_live {
            if edge == Edge::Down && target > 0 {
                self.origin(key);
                self.down_keys.push((key, target));
                self.last_key_target = Some((target, ctx.activations, ctx.now));
            } else if edge == Edge::Up {
                self.origin(key);
            }
            return Action::Pass;
        }
        let Some(h) = &self.hold else {
            return Action::Pass;
        };
        let id = h.open.iter().find(|(k, _)| *k == key).map(|(_, p)| *p);
        if target != h.watch.id.0
            && target != h.watch.user
            && (edge != Edge::Up || key.modifier || self.closing.is_some())
        {
            self.cancel(if target > 0 {
                "user switched"
            } else {
                "unknown target"
            });
            if edge == Edge::Up
                && let Some(p) = id
            {
                self.unconfirmed(ctx.now);
                self.discard_remaining();
                self.release_open(key, p, event);
                if self.hold.is_some() {
                    self.end();
                }
                return Action::Drop;
            }
            return Action::Pass;
        }
        if edge == Edge::Repeat && id.is_none() {
            return if target == h.watch.user {
                Action::Pass
            } else {
                Action::Drop
            };
        }
        if edge == Edge::Up && id.is_none() && self.closing.is_none() {
            return self.pre_hold_up(key, target, event);
        }
        if h.batch.len() + h.post_close_live.len() >= MAX_EVENTS {
            self.abort("overflow");
            self.unconfirmed(ctx.now);
            self.discard_remaining();
            if self.hold.is_some() {
                self.end();
            }
            if edge == Edge::Down {
                let p = self.press();
                self.suppress(key, p);
                return Action::Drop;
            }
            if edge == Edge::Repeat {
                return Action::Drop;
            }
            return self.key(key, edge, target, event, ctx);
        }
        let press = if edge == Edge::Down {
            Some(self.press())
        } else {
            id
        };
        let Some(h) = &mut self.hold else {
            return Action::Pass;
        };
        if edge != Edge::Repeat {
            h.open.retain(|(k, _)| *k != key);
        }
        if edge == Edge::Down
            && let Some(p) = press
        {
            h.open.push((key, p));
        }
        let item = QueuedKey {
            key,
            press,
            edge,
            event,
        };
        if self.closing.is_some() {
            h.post_close_live.push_back(item);
        } else {
            h.batch.push_back(item);
        }
        self.stats.held += 1;
        Action::Drop
    }
}
