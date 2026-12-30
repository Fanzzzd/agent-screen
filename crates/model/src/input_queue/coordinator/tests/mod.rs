//! Input Queue coordinator tests: the lifecycle and projection of Input
//! Requests, with a `Gate` each test sets for its own thread.

use super::*;
use crate::autonomy::Mode;
use crate::menu_press::MenuStep;
use crate::model;
use std::sync::atomic::Ordering;

mod app;
mod approvals;
mod elements;
mod execution;
mod front_runs;
mod glow_lost;
mod mode_waits;
mod protected_apps;
mod sent;

mod gate {
    use super::{Gate, Mode};
    use std::cell::{Cell, RefCell};

    thread_local! {
        static MODE: Cell<Mode> = const { Cell::new(Mode::Ask) };
        static PROTECTED: RefCell<Vec<i32>> = const { RefCell::new(Vec::new()) };
        static MONO_MS: Cell<u64> = const { Cell::new(0) };
        static WALL_MS: Cell<u64> = const { Cell::new(1_700_000_000_000) };
    }

    /// Ask with no Protected App and deterministic thread-local clocks until a
    /// test says otherwise; every test runs on its own thread.
    pub(super) const THREAD: Gate = Gate {
        mode: || MODE.with(Cell::get),
        protected: |pid| PROTECTED.with(|p| p.borrow().contains(&pid)),
        mono_ms: || MONO_MS.with(Cell::get),
        wall_ms: || WALL_MS.with(Cell::get),
    };

    pub(super) fn set_mode(mode: Mode) {
        MODE.with(|m| m.set(mode));
    }

    pub(super) fn protect(pids: &[i32]) {
        PROTECTED.with(|p| *p.borrow_mut() = pids.to_vec());
    }

    pub(super) fn wall_ms() -> u64 {
        WALL_MS.with(Cell::get)
    }

    pub(super) fn advance_ms(delta: u64) {
        MONO_MS.with(|m| m.set(m.get().saturating_add(delta)));
        WALL_MS.with(|w| w.set(w.get().saturating_add(delta)));
    }
}

use gate::{protect, set_mode};

fn queue() -> InputQueue {
    InputQueue::new(gate::THREAD)
}

/// A call that joined since the last Takeover stops waiting.
fn leave(input: &mut InputQueue, id: RequestId) {
    let seat = input.queue.seat(id).unwrap();
    input.detach(id, seat);
}

fn owner(connection: u64) -> model::Owner {
    model::Owner {
        session_key: format!("session{connection}"),
        client: "Test".into(),
        title: "Queue".into(),
        connection,
    }
}

fn reg(input: &mut InputQueue, display: DisplayId, conn: u64) -> Owner {
    input.register(display, &owner(conn));
    input.owner(display, conn).unwrap()
}

fn one() -> (InputQueue, Owner) {
    let mut input = queue();
    let a = reg(&mut input, 1, 1);
    (input, a)
}

fn two() -> (InputQueue, Owner, Owner) {
    let mut input = queue();
    let a = reg(&mut input, 1, 1);
    let b = reg(&mut input, 2, 2);
    (input, a, b)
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

fn submit(
    input: &mut InputQueue,
    who: &Owner,
    op: &str,
    reason: &str,
    plan: Option<Plan>,
) -> RequestId {
    input
        .submit(who.clone(), op.into(), reason.into(), plan)
        .unwrap()
}

fn ask(input: &mut InputQueue, who: &Owner, op: &str, reason: &str) -> RequestId {
    submit(input, who, op, reason, None)
}

fn submit_front(
    input: &mut InputQueue,
    who: &Owner,
    op: &str,
    reason: &str,
    front: Front,
) -> RequestId {
    input
        .submit_front(who.clone(), op.into(), reason.into(), front)
        .unwrap()
}

fn approve(input: &mut InputQueue) {
    assert!(input.approve(input.queue.approval()));
}

fn start_id(input: &mut InputQueue) -> Option<RequestId> {
    input.start_loan().map(|(id, _)| id)
}

fn run_loan(input: &mut InputQueue, expected: RequestId) {
    assert_eq!(start_id(input), Some(expected));
    input.finish_loan(expected, None, true);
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

impl InputQueue {
    fn status(&self, owner: &Owner, request_id: Option<RequestId>, paused: bool) -> Value {
        let displays = model::Displays::<()>::default();
        self.status_with_queue(&displays, owner, request_id, paused)
    }
}

fn req_status(input: &InputQueue, who: &Owner, id: RequestId) -> Value {
    input.status(who, Some(id), false)["requests"][0].clone()
}

fn state(input: &InputQueue, owner: &Owner, id: u64) -> String {
    req_status(input, owner, id)["state"]
        .as_str()
        .unwrap()
        .to_string()
}

fn drag_plan(window_id: u32, x: f64) -> Plan {
    let target = WindowTarget { pid: 1, window_id };
    let area = Rect::new(0.0, 0.0, 800.0, 600.0);
    Plan::Drag(Drag {
        target,
        frame: area,
        drop: target,
        drop_frame: area,
        from_pid: 1,
        to_pid: 1,
        area,
        from: (x, 10.0),
        to: (x + 50.0, 10.0),
        flags: 0,
        aim: None,
    })
}

fn plan(x: f64) -> Plan {
    drag_plan(7, x)
}

fn front(method: FrontMethod, params: Value, pid: i32, app: &str) -> Front {
    Front {
        method,
        params,
        pid,
        app: app.into(),
        look: None,
        element: None,
    }
}

fn menu_item(pid: i32, app: &str) -> Plan {
    let steps = ["Go", "Previous view"]
        .map(|title| MenuStep::new(vec![title.into()], 0).expect("a titled item"));
    Plan::MenuItem(MenuItem {
        target: WindowTarget { pid, window_id: 7 },
        area: Rect::new(0.0, 0.0, 800.0, 600.0),
        app: app.into(),
        path: MenuPath::new(false, steps.into()).expect("a title and an item"),
    })
}

fn click_plan(target: i32, menu: Option<i32>, ax_pid: i32, action: &str, app: &str) -> Plan {
    Plan::Click(Click {
        target: WindowTarget {
            pid: target,
            window_id: 7,
        },
        frame: Rect::new(100.0, 100.0, 400.0, 300.0),
        menu: menu.map(|pid| {
            (
                WindowTarget { pid, window_id: 8 },
                Rect::new(120.0, 120.0, 80.0, 80.0),
            )
        }),
        ax_pid,
        area: Rect::new(0.0, 0.0, 800.0, 600.0),
        at: (300.0, 250.0),
        click: crate::real_click::Click::of_action(action).unwrap(),
        flags: 0,
        app: app.into(),
        title: None,
        region: Rect::new(0.0, 0.0, 4.0, 4.0),
        look: vec![0; 48],
        element: None,
        named: None,
        asked_ms: 0,
        aim: None,
    })
}

fn direct_plan(target_pid: Option<i32>, action: DirectAction, needs_allow: bool) -> Plan {
    Plan::Direct(Direct {
        area: Rect::new(0.0, 0.0, 1440.0, 900.0),
        display_name: "Built-in Retina Display".into(),
        target_pids: target_pid.map(EndpointPids::host_only),
        to_pids: None,
        action,
        needs_allow,
    })
}

fn direct_click(pid: i32, at: (f64, f64), needs_allow: bool) -> Plan {
    direct_plan(
        Some(pid),
        DirectAction::Click {
            at,
            click: crate::real_click::Click::new(crate::real_click::Button::Left, 1).unwrap(),
            flags: 0,
        },
        needs_allow,
    )
}
