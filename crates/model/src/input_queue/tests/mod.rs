use super::*;
use crate::popup_hold::Input;

mod approval;
mod enqueue;
mod front;
mod grant;
mod popup_hold;

fn owner(session: &str, display: DisplayId) -> Owner {
    Owner {
        session: session.into(),
        connection: session.bytes().map(u64::from).sum(),
        display,
        generation: display.into(),
    }
}

fn queue() -> Queue {
    let mut q = Queue::default();
    for (session, display) in [("a", 1), ("b", 2), ("c", 3)] {
        assert_eq!(
            q.register(session.into(), owner(session, display).connection, display),
            Some(owner(session, display))
        );
    }
    q
}

/// A call that joined since the last Takeover stops waiting.
fn leave(q: &mut Queue, id: RequestId, now: u64) {
    let seat = q.seat(id).unwrap();
    q.detach(id, seat, now);
}

fn restored(q: &mut Queue) {
    let end = q.pending_end().unwrap();
    assert!(q.acknowledge_end(end.id));
}

impl Queue {
    fn enqueue(
        &mut self,
        owner: Owner,
        operation: String,
        reason: String,
        now: u64,
    ) -> Result<RequestId, EnqueueError> {
        self.enqueue_for(owner, operation, reason, false, now)
    }

    fn allow(&mut self, approval: u64, now: u64) -> bool {
        self.allow_matching(approval, now, |_| true)
    }

    fn decline(&mut self, approval: u64, now: u64) {
        self.decline_matching(approval, now, |_| true);
    }
}

fn add(q: &mut Queue, session: &str, display: DisplayId, op: &str, now: u64) -> RequestId {
    q.enqueue(
        owner(session, display),
        op.into(),
        "Drag the divider".into(),
        now,
    )
    .unwrap()
}

fn protected(q: &mut Queue, session: &str, display: DisplayId, now: u64) -> RequestId {
    q.enqueue_for(
        owner(session, display),
        "click-bank".into(),
        "Click in the bank".into(),
        true,
        now,
    )
    .unwrap()
}

fn prompt_click(q: &mut Queue, session: &str, display: DisplayId, now: u64) -> RequestId {
    q.enqueue_each(
        owner(session, display),
        "click-prompt".into(),
        "Click Allow in the macOS prompt".into(),
        now,
    )
    .unwrap()
}

/// A grant the mode opened, with one real click of session a running.
fn clicking(mode: Mode) -> (Queue, RequestId) {
    let mut q = queue();
    let click = add(&mut q, "a", 1, "click", 0);
    assert!(q.open_by_mode(mode, 0));
    assert_eq!(q.start(0), Some(click));
    (q, click)
}

/// A grant held for the pop-up session a's real click opened on
/// display 1, until `100 + POPUP_HOLD_CAP_MS`.
fn held() -> (Queue, RequestId) {
    let (mut q, click) = clicking(Mode::Auto);
    assert!(q.hold_popup(click, 77, 100 + crate::popup_hold::POPUP_HOLD_CAP_MS));
    assert!(q.finish(click, 100));
    q.done(&owner("a", 1), 100);
    assert!(q.popup_hold().is_some());
    (q, click)
}
