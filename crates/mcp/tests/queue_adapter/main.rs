//! Compile the app's actual OS-free queue coordinator into this isolated
//! harness. It exercises lifecycle and projection without linking GPUI,
//! creating a display, or sending input.

use agent_screen_model::model;

/// The app's Autonomy Mode, which reads OS state there: Ask here, and no
/// Protected App, so the coordinator decides as 0.1.44 did. A test sets
/// its own thread's mode and Protected App pids with `set_mode` and
/// `protect`; every test runs on its own thread, so the defaults hold for
/// the rest.
#[allow(dead_code)]
mod autonomy {
    use std::cell::{Cell, RefCell};

    thread_local! {
        static MODE: Cell<agent_screen_model::autonomy::Mode> =
            const { Cell::new(agent_screen_model::autonomy::Mode::Ask) };
        static PROTECTED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
    }

    pub fn mode() -> agent_screen_model::autonomy::Mode {
        MODE.with(Cell::get)
    }

    pub fn protected_pid(pid: i32) -> bool {
        PROTECTED.with(|p| p.borrow().contains(&pid))
    }

    pub fn set_mode(mode: agent_screen_model::autonomy::Mode) {
        MODE.with(|m| m.set(mode));
    }

    pub fn protect(pids: &[i32]) {
        PROTECTED.with(|p| *p.borrow_mut() = pids.to_vec());
    }
}

#[path = "../../../../apps/macos/src/input_queue.rs"]
mod app_input_queue;

use app_input_queue::{
    Click, Direct, DirectAction, Drag, Front, InputQueue, MenuItem, Plan, WAITING_LINE_MS,
};
use std::sync::atomic::Ordering;

fn owner(connection: u64) -> model::Owner {
    model::Owner {
        session_key: format!("session{connection}"),
        client: "Test".into(),
        title: "Queue".into(),
        connection,
    }
}

mod approvals;
mod execution;
mod protected_apps;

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
    input
        .queue
        .tick(input.now() + agent_screen_model::input_queue::IDLE_MS);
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

fn state(input: &InputQueue, owner: &agent_screen_model::input_queue::Owner, id: u64) -> String {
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
