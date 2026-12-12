//! Keeps an agent's open pop-up menu from taking the user's keys. The
//! rules are in `agent_screen_model::menu_guard`: after an agent's input
//! to an app, a menu of that app open on an Agent Display while the user
//! has another app in front holds the user's input (`key_hold`); at their
//! first key or press the menu closes, through `AXCancel`, and the input
//! goes on to their app.

use agent_screen_model::menu_guard::{
    CLOSE_WAIT, End, GUARD_MAX, LOOK_EVERY, Look, OPENS_WITHIN, Step, closing_end, guards, step,
};
use agent_screen_model::open_menu::MENU_LAYER;
use std::sync::Mutex;
use std::time::Instant;

use crate::model::{Rect, WindowTarget};

/// The apps a guard looks after now, so one input starts one guard.
static GUARDING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn lock() -> std::sync::MutexGuard<'static, Vec<i32>> {
    GUARDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// An open menu of `pid` on an Agent Display: its window and bounds.
fn open_menu(pid: i32) -> Option<(u32, Rect)> {
    super::cg::on_screen_listed()
        .into_iter()
        .find(|w| {
            w.pid == pid
                && w.layer == MENU_LAYER
                && w.alpha >= 0.99
                && super::input::on_agent_display_at(w.bounds)
        })
        .map(|w| (w.window, w.bounds))
}

/// The agent just sent input to app `pid`: if a menu of it opens on an
/// Agent Display, guard the user's keys from it. Returns at once; the
/// guard runs on a thread of its own.
pub(crate) fn after_input(pid: i32) {
    if pid == own_pid() {
        return;
    }
    {
        let mut guarding = lock();
        if guarding.contains(&pid) {
            return;
        }
        guarding.push(pid);
    }
    let spawned = std::thread::Builder::new()
        .name("menu-guard".into())
        .spawn(move || {
            guard(pid);
            lock().retain(|&p| p != pid);
        });
    if spawned.is_err() {
        lock().retain(|&p| p != pid);
    }
}

fn guard(pid: i32) {
    let asked = Instant::now();
    let menu = loop {
        if let Some(menu) = open_menu(pid) {
            break menu;
        }
        if asked.elapsed() >= OPENS_WITHIN {
            return;
        }
        std::thread::sleep(LOOK_EVERY);
    };
    let own = own_pid();
    let front = super::input::front();
    let Some(front) = front.filter(|_| guards(pid, front, own)) else {
        return;
    };
    let Some(window_id) = super::ax::focused_window_id(front) else {
        log::info!(
            "menu guard: pid {pid}'s menu is open, but pid {front}'s focused window is unknown; nothing held"
        );
        return;
    };
    let user = WindowTarget {
        pid: front,
        window_id,
    };
    let Some(hold) = super::key_hold::start_owned(user, GUARD_MAX + CLOSE_WAIT) else {
        log::info!("menu guard: pid {pid}'s menu is open, but another hold is going on");
        return;
    };
    let opened = Instant::now();
    log::info!(
        "menu guard: pid {pid}'s menu {} is open on an Agent Display while pid {front} is in front; holding the user's input",
        menu.0
    );
    let id = hold.detach();
    let mut closed_at: Option<Instant> = None;
    let mut user_input = false;
    let end = loop {
        std::thread::sleep(LOOK_EVERY);
        // None: the hold's own limit ended it.
        let Some(held) = super::key_hold::status_of(id) else {
            break End::Limit;
        };
        user_input |= held;
        let l = Look {
            menu_open: open_menu(pid).is_some(),
            front: super::input::front(),
            user_input,
            since_open: opened.elapsed(),
            since_close: closed_at.as_ref().map(Instant::elapsed),
        };
        match step(pid, l) {
            Step::Keep => {}
            Step::Close => {
                let at = open_menu(pid).map_or(menu.1, |m| m.1).mid();
                let cancelled = super::ax::cancel_menu_at(&[pid], at);
                log::info!(
                    "menu guard: closing pid {pid}'s menu for the user's input: {cancelled}"
                );
                closed_at = Some(Instant::now());
            }
            Step::Release(end) => break closing_end(end, user_input),
        }
    };
    super::key_hold::finish(id, agent_screen_model::key_hold::End::HandedBack);
    log::info!(
        "menu guard: pid {pid}'s menu: {end:?} after {} ms; the user's input went on",
        opened.elapsed().as_millis()
    );
}
