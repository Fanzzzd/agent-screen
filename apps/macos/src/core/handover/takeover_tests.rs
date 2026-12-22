use super::publish_takeover;
use crate::mac::input::Forwarder;
use agent_screen_model::autonomy::Mode;
use agent_screen_model::input_queue::{Front, FrontMethod, Gate, InputQueue, Owner};
use agent_screen_model::takeover_end::Takeover;
use std::cell::RefCell;
use std::sync::atomic::Ordering;

#[test]
fn a_run_a_takeover_stops_sees_the_takeover_also_once_handed_back() {
    thread_local! {
        static RUN: RefCell<Option<Forwarder>> = const { RefCell::new(None) };
        static SEEN: RefCell<Vec<bool>> = const { RefCell::new(Vec::new()) };
    }
    // The queue reads its clock before it stops a run, and so shows what
    // the run's input thread can see by then.
    let gate = Gate {
        mode: || Mode::Ask,
        protected: |_| false,
        mono_ms: || {
            RUN.with_borrow(|run| {
                if let Some(run) = run {
                    SEEN.with_borrow_mut(|s| s.push(run.once_sent().agent_stopped()));
                }
            });
            0
        },
        wall_ms: || 0,
    };
    let mut queue = InputQueue::new(gate);
    let session = crate::model::Owner {
        session_key: "s1".into(),
        client: "Claude".into(),
        title: "Work".into(),
        connection: 1,
    };
    queue.register(7, &session);
    let owner: Owner = queue.owner(7, 1).unwrap();
    let front = Front {
        method: FrontMethod::Key,
        params: serde_json::json!({ "displayId": 7, "keys": "x" }),
        pid: 42,
        app: "Dia".into(),
        look: None,
        element: None,
    };
    let id = queue
        .submit_front(owner, "key x".into(), "Keys in Dia".into(), front)
        .unwrap();
    let mut seat = queue.submitter_seat(id);
    let ended = queue.claim_front(id, false, &mut seat).unwrap();
    let display = Forwarder::for_display(7);
    let run = display
        .clone()
        .for_run(Some(&display.run_stop(ended.clone())));
    RUN.set(Some(run.clone()));

    let start = Takeover { on: true, epoch: 1 };
    publish_takeover(Some(&display), &mut queue, 7, start);
    assert!(ended.load(Ordering::Acquire));
    let seen = SEEN.take();
    assert!(!seen.is_empty() && seen.iter().all(|taken_over| *taken_over));

    let end = Takeover {
        on: false,
        epoch: 2,
    };
    publish_takeover(Some(&display), &mut queue, 7, end);
    assert!(!display.agent_stopped());
    assert!(run.agent_stopped() && run.once_sent().agent_stopped());
    RUN.set(None);
}
