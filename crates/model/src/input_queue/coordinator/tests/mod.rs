//! Input Queue coordinator tests: the lifecycle and projection of Input
//! Requests, with a `Gate` each test sets for its own thread.

use super::*;
use crate::autonomy::Mode;
use crate::model;
use std::sync::atomic::Ordering;

mod app;
mod approvals;
mod execution;
mod protected_apps;

mod gate {
    use super::{Gate, Mode};
    use std::cell::{Cell, RefCell};

    thread_local! {
        static MODE: Cell<Mode> = const { Cell::new(Mode::Ask) };
        static PROTECTED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    /// Ask with no Protected App until a test says otherwise; every test
    /// runs on its own thread, so the defaults hold for the rest.
    pub const THREAD: Gate = Gate {
        mode: || MODE.with(Cell::get),
        protected: |pid| PROTECTED.with(|p| p.borrow().contains(&pid)),
    };

    pub fn set_mode(mode: Mode) {
        MODE.with(|m| m.set(mode));
    }

    pub fn protect(pids: &[i32]) {
        PROTECTED.with(|p| *p.borrow_mut() = pids.to_vec());
    }
}

use gate::{protect, set_mode};

fn queue() -> InputQueue {
    InputQueue::new(gate::THREAD)
}

fn owner(connection: u64) -> model::Owner {
    model::Owner {
        session_key: format!("session{connection}"),
        client: "Test".into(),
        title: "Queue".into(),
        connection,
    }
}

fn displays(ids: &[u32]) -> model::Displays<()> {
    let mut d = model::Displays::default();
    for &id in ids {
        d.add(
            id,
            format!("d{id}"),
            (800.0, 600.0),
            Some(owner(id.into())),
            (),
        );
    }
    d
}

/// The grant ends on its own after its idle time; the model's clock is
/// moved instead of sleeping 30 seconds.
fn idle_out(input: &mut InputQueue) {
    input.queue.tick(input.now() + crate::input_queue::IDLE_MS);
    input.tick();
    assert!(input.queue.grant().is_none());
}

/// The executor's cleanup after a grant ends, as the shell does it.
fn settle(input: &mut InputQueue) {
    if let Some(end) = input.ending() {
        input.ended(end);
    }
}

fn expire(input: &mut InputQueue) {
    idle_out(input);
    settle(input);
}

fn state(input: &InputQueue, owner: &crate::input_queue::Owner, id: u64) -> String {
    input.status(owner, Some(id), false)["requests"][0]["state"]
        .as_str()
        .unwrap()
        .to_string()
}

fn plan(x: f64) -> Plan {
    Plan::Drag(Drag {
        target: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        frame: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        drop: model::WindowTarget {
            pid: 1,
            window_id: 7,
        },
        drop_frame: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        from_pid: 1,
        to_pid: 1,
        area: model::Rect::new(0.0, 0.0, 800.0, 600.0),
        from: (x, 10.0),
        to: (x + 50.0, 10.0),
        flags: 0,
        aim: None,
    })
}
