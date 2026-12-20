//! A Portal interaction permits the receiving app's activation. The return
//! target lives until Takeover ends, independently of the activation grace.
use crate::mac::{input, real_input};
use parking_lot::Mutex;
use std::time::{Duration, Instant};

const GRACE: Duration = Duration::from_millis(1500);

#[derive(Clone, Copy)]
struct Interaction {
    display: u32,
    recipient: i32,
    saved: Option<i32>,
    until: Option<Instant>,
}

#[derive(Default)]
struct Focus {
    interaction: Option<Interaction>,
    generation: u64,
}

impl Focus {
    fn record(&mut self, display: u32, recipient: i32, front: Option<i32>, now: Instant) {
        let saved = match self.interaction {
            Some(old) if old.display == display => old.saved,
            _ => front,
        };
        self.generation = self.generation.wrapping_add(1);
        self.interaction = Some(Interaction {
            display,
            recipient,
            saved,
            until: Some(now + GRACE),
        });
    }

    fn allows(&self, pid: i32, now: Instant) -> bool {
        self.interaction
            .is_some_and(|i| i.recipient == pid && i.until.is_some_and(|t| now <= t))
    }

    fn finish(&mut self, display: u32) -> Option<Interaction> {
        self.interaction.filter(|i| i.display == display)?;
        self.interaction.take()
    }

    fn switch(&mut self, pid: i32) {
        if self.interaction.is_some_and(|i| i.recipient != pid) {
            self.interaction = None;
        }
    }

    fn revoke(&mut self, pid: Option<i32>) {
        if let Some(i) = &mut self.interaction
            && pid.is_none_or(|p| p == i.recipient)
        {
            i.until = None;
        }
    }
}

static STATE: Mutex<Focus> = Mutex::new(Focus {
    interaction: None,
    generation: 0,
});

pub(super) fn note_portal_interaction(display: u32, pid: i32) {
    if pid <= 0 || pid == crate::num::own_pid() {
        return;
    }
    let front = input::front()
        .filter(|&p| p > 0 && p != crate::num::own_pid() && !crate::mac::devtools::is_agents(p));
    STATE.lock().record(display, pid, front, Instant::now());
}

pub(crate) fn allows_pid(pid: i32) -> bool {
    STATE.lock().allows(pid, Instant::now())
}

pub(crate) fn revoke_activation(pid: Option<i32>) {
    STATE.lock().revoke(pid);
}

pub(super) fn active_display() -> Option<u32> {
    let front = input::front()?;
    STATE
        .lock()
        .interaction
        .filter(|i| i.recipient == front)
        .map(|i| i.display)
}

pub(crate) fn any_active() -> bool {
    let state = STATE.lock();
    state.interaction.is_some_and(|i| {
        input::front() == Some(i.recipient) || state.allows(i.recipient, Instant::now())
    })
}

pub(crate) fn note_user_switched_away(pid: i32) {
    if pid > 0 && pid != crate::num::own_pid() && !crate::mac::devtools::is_agents(pid) {
        STATE.lock().switch(pid);
    }
}

fn current_front() -> Option<i32> {
    let pid = input::server_front();
    if pid > 0 { Some(pid) } else { input::front() }
}

pub(super) fn restore_front_async(display: u32) {
    let (interaction, generation, seq, activations) = {
        let mut state = STATE.lock();
        let Some(i) = state.finish(display) else {
            return;
        };
        (
            i,
            state.generation,
            real_input::user_input_seq(),
            input::activations(),
        )
    };
    let Some(saved) = interaction.saved else {
        return;
    };
    dispatch2::DispatchQueue::global_queue(dispatch2::GlobalQueueIdentifier::Priority(
        dispatch2::DispatchQueueGlobalPriority::Default,
    ))
    .exec_async(move || {
        let Some(front) = current_front() else { return };
        if front == saved || (front != interaction.recipient && front != crate::num::own_pid()) {
            return;
        }
        crate::mac::ime::return_front_unless(saved, || {
            real_input::user_input_seq() != seq
                || input::activations() != activations
                || STATE.lock().generation != generation
                || current_front() != Some(front)
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_click_only_exempts_its_recipient_until_another_input_or_expiry() {
        let mut state = Focus::default();
        let now = Instant::now();
        state.record(42, 200, Some(100), now);
        assert!(state.allows(200, now));
        assert!(!state.allows(201, now));
        assert!(!state.allows(200, now + GRACE + Duration::from_millis(1)));
        state.revoke(Some(201));
        assert!(state.allows(200, now));
        state.revoke(Some(200));
        assert!(!state.allows(200, now));
        state.record(42, 201, Some(200), now);
        assert!(!state.allows(200, now));
        state.revoke(None);
        assert!(!state.allows(201, now));
        assert!(state.finish(7).is_none());
        assert_eq!(state.finish(42).unwrap().saved, Some(100));
        assert!(!state.allows(201, now));
    }

    #[test]
    fn switching_or_reentering_the_same_display_invalidates_a_handback() {
        let mut state = Focus::default();
        let now = Instant::now();
        state.record(42, 200, Some(100), now);
        let generation = state.generation;
        state.switch(200);
        assert_eq!(state.finish(42).unwrap().saved, Some(100));
        state.record(42, 200, Some(300), now);
        assert_ne!(state.generation, generation);
        state.switch(400);
        assert!(state.finish(42).is_none());
    }
}
