use super::{DisplayId, Displays, Disposition, Origin, WindowTarget};

/// What becomes of a display whose agent said its last action there was
/// the task's last.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Finish {
    /// The agent went on with it, or it ended.
    Off,
    /// A call still runs, or the user is at work on it: ask again later.
    Later,
    Now,
}

/// The latest call of its session that named a display.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LastCall {
    lifetime: u64,
    call: u64,
}

impl<H> Displays<H> {
    /// Session `key` starts a call, which names `shown` if any.
    pub fn note_call_start(&mut self, key: &str, shown: Option<DisplayId>, now_ms: u64) {
        if let Some(id) = shown
            && self.get(id).is_some_and(|d| d.session() == Some(key))
        {
            self.note_call_on(id);
        }
        self.sessions.note_call_start(key, now_ms);
    }

    /// Its session goes on with display `id`.
    pub fn note_call_on(&mut self, id: DisplayId) {
        if let Some(d) = self.get_mut(id) {
            d.calls += 1;
        }
    }

    pub fn last_call(&self, id: DisplayId) -> Option<LastCall> {
        self.get(id).filter(|d| d.is_live()).map(|d| LastCall {
            lifetime: d.lifetime,
            call: d.calls,
        })
    }

    /// With call `last` the agent expects no further action on display `id`:
    /// `disposition` goes for each window it has there, on screen (`shown`)
    /// or not, except the user's. False once the agent went on.
    pub fn finish(
        &mut self,
        id: DisplayId,
        last: LastCall,
        disposition: Disposition,
        shown: &[WindowTarget],
    ) -> bool {
        if self.last_call(id) != Some(last) {
            return false;
        }
        let Some(d) = self.get_mut(id) else {
            return false;
        };
        for target in shown {
            let window = target.window_id;
            if !d.returned.contains(&window)
                && !d.given.contains(&window)
                && !d.user_made.contains(&window)
                && !d.records.contains_key(&window)
            {
                d.set_disposition(*target, disposition);
            }
        }
        for record in d.records.values_mut() {
            if record.origin != Origin::HandedOver {
                record.disposition = Some(disposition);
            }
        }
        true
    }

    /// Whether display `id`, finished with call `last`, ends now.
    pub fn finish_due(&self, id: DisplayId, last: LastCall) -> Finish {
        let Some(d) = self.get(id).filter(|_| self.last_call(id) == Some(last)) else {
            return Finish::Off;
        };
        let busy = alloc::sync::Arc::strong_count(&d.running) > 1;
        if busy || d.takeover || d.requests.any_open() {
            Finish::Later
        } else {
            Finish::Now
        }
    }
}
