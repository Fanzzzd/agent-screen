//! Keeps an agent's open pop-up menu from taking the user's keys. The
//! rules are in `agent_screen_model::menu_guard`: after an agent's input
//! to an app, a menu of that app open on an Agent Display while the user
//! has another app in front holds the user's input (`key_hold`); at their
//! first key or press the menu closes, through `AXCancel`, and the input
//! goes on to their app. The hold yields to any other hold.

use agent_screen_model::menu_guard::{
    CLOSE_WAIT, End, GUARD_MAX, LOOK_EVERY, Look, Step, guards, looking, step,
};
use agent_screen_model::open_menu::MENU_LAYER;
use std::sync::Mutex;
use std::time::Instant;

use crate::model::{Rect, WindowTarget};

/// The apps a guard looks after now, with the agent's last input to each,
/// so one guard serves close-together inputs and looks from the last.
static GUARDING: Mutex<Vec<(i32, Instant)>> = Mutex::new(Vec::new());

fn lock() -> std::sync::MutexGuard<'static, Vec<(i32, Instant)>> {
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

/// The agent just sent input to app `pid` that may open a menu: if one of
/// it opens on an Agent Display, guard the user's keys from it. Returns
/// at once; the guard runs on a thread of its own.
pub(crate) fn after_input(pid: i32) {
    if pid == own_pid() {
        return;
    }
    {
        let mut guarding = lock();
        if let Some(entry) = guarding.iter_mut().find(|(p, _)| *p == pid) {
            entry.1 = Instant::now();
            return;
        }
        guarding.push((pid, Instant::now()));
    }
    let spawned = std::thread::Builder::new()
        .name("menu-guard".into())
        .spawn(move || run(pid));
    if spawned.is_err() {
        lock().retain(|(p, _)| *p != pid);
    }
}

/// Guard `pid`'s menus until no input of the agent's may open one more.
fn run(pid: i32) {
    loop {
        let menu = loop {
            if let Some(menu) = open_menu(pid) {
                break Some(menu);
            }
            // Ends the guard in the same lock `after_input` takes, so an
            // input now starts a new one.
            let mut guarding = lock();
            let last = guarding.iter().find(|(p, _)| *p == pid).map(|e| e.1);
            if !last.is_some_and(|at| looking(at.elapsed())) {
                guarding.retain(|(p, _)| *p != pid);
                break None;
            }
            drop(guarding);
            std::thread::sleep(LOOK_EVERY);
        };
        let Some(menu) = menu else {
            return;
        };
        if !guard(pid, menu) {
            lock().retain(|(p, _)| *p != pid);
            return;
        }
        // The menu went: look again while the agent's last input may
        // still open another, once the closed one has left the list.
        std::thread::sleep(LOOK_EVERY);
    }
}

/// Hold the user's input while `pid`'s open `menu` takes it. True when
/// the guard ran to its end, false when it held nothing or its hold was
/// taken over.
fn guard(pid: i32, menu: (u32, Rect)) -> bool {
    let own = own_pid();
    let front = super::input::front();
    let Some(front) = front.filter(|_| guards(pid, front, own)) else {
        return false;
    };
    let Some(window_id) = super::ax::focused_window_id(front) else {
        log::info!(
            "menu guard: pid {pid}'s menu is open, but pid {front}'s focused window is unknown; nothing held"
        );
        return false;
    };
    let user = WindowTarget {
        pid: front,
        window_id,
    };
    let Some(hold) = super::key_hold::start_yielding(user, GUARD_MAX + CLOSE_WAIT) else {
        log::info!("menu guard: pid {pid}'s menu is open, but another hold is going on");
        return false;
    };
    let opened = Instant::now();
    log::info!(
        "menu guard: pid {pid}'s menu {} is open on an Agent Display while pid {front} is in front; holding the user's input",
        menu.0
    );
    let id = hold.detach();
    let mut closed_at: Option<Instant> = None;
    let mut user_input = false;
    let close = |why: &dyn std::fmt::Debug| {
        let at = open_menu(pid).map_or(menu.1, |m| m.1).mid();
        let cancelled = super::ax::cancel_menu_at(&[pid], at);
        log::info!("menu guard: closing pid {pid}'s menu ({why:?}): {cancelled}");
    };
    let end: End = loop {
        std::thread::sleep(LOOK_EVERY);
        // None: another hold took it over, or its own limit ended it.
        let held = super::key_hold::status_of(id);
        user_input |= held.unwrap_or(false);
        let l = Look {
            holding: held.is_some(),
            menu_open: open_menu(pid).is_some(),
            started_front: front,
            front: super::input::front(),
            user_input,
            since_open: opened.elapsed(),
            since_close: closed_at.as_ref().map(Instant::elapsed),
        };
        match step(pid, l) {
            Step::Keep => {}
            Step::Close(why) => {
                close(&why);
                closed_at = Some(Instant::now());
            }
            Step::Release(end) => break end,
            Step::Stop { close: then_close } => {
                if then_close {
                    close(&"its hold was taken over");
                }
                log::info!(
                    "menu guard: pid {pid}'s hold was taken over after {} ms",
                    opened.elapsed().as_millis()
                );
                return false;
            }
        }
    };
    super::key_hold::finish(id, agent_screen_model::key_hold::End::HandedBack);
    log::info!(
        "menu guard: pid {pid}'s menu: {end:?} after {} ms; the user's input went on",
        opened.elapsed().as_millis()
    );
    true
}
