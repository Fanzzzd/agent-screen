//! Keeps an agent's open pop-up menu from taking the user's keys. The
//! rules are in `agent_screen_model::menu_guard`: after an agent's input
//! to an app, a menu of that app open on an Agent Display while the user
//! has another app in front holds the user's input (`key_hold`); at their
//! first key, modifier tap or press the agents' menus close, through
//! `AXCancel`, and the input goes on to their app. One thread guards every
//! app, with one hold, which yields to any other hold and starts again
//! after it.

use agent_screen_model::menu_guard::{
    CLOSE_WAIT, End, GUARD_MAX, Hold, LIST_EVERY, LOOK_EVERY, Look, Menu, Step, step, watching,
};
use agent_screen_model::open_menu::MENU_LAYER;
use std::sync::Mutex;
use std::time::Instant;

use crate::model::{Rect, WindowTarget};

/// The apps the guard watches, with the agent's last input to each, and
/// whether its thread runs.
struct Guarding {
    apps: Vec<(i32, Instant)>,
    running: bool,
}

static GUARDING: Mutex<Guarding> = Mutex::new(Guarding {
    apps: Vec::new(),
    running: false,
});

fn lock() -> std::sync::MutexGuard<'static, Guarding> {
    GUARDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn own_pid() -> i32 {
    i32::try_from(std::process::id()).unwrap_or(-1)
}

/// The open menus of `pids` on the Agent Displays: an app's first menu
/// window and its bounds.
fn open_menus(pids: &[i32]) -> Vec<(i32, Rect)> {
    let mut menus: Vec<(i32, Rect)> = Vec::new();
    for w in super::cg::on_screen_listed() {
        if pids.contains(&w.pid)
            && w.layer == MENU_LAYER
            && w.alpha >= 0.99
            && !menus.iter().any(|(p, _)| *p == w.pid)
            && super::input::on_agent_display_at(w.bounds)
        {
            menus.push((w.pid, w.bounds));
        }
    }
    menus
}

/// The agent just sent input to app `pid` that may open a menu: if one of
/// it opens on an Agent Display, guard the user's keys from it. Returns
/// at once; the guard runs on a thread of its own.
pub(crate) fn after_input(pid: i32) {
    if pid == own_pid() {
        return;
    }
    let mut guarding = lock();
    match guarding.apps.iter_mut().find(|(p, _)| *p == pid) {
        Some(entry) => entry.1 = Instant::now(),
        None => guarding.apps.push((pid, Instant::now())),
    }
    if guarding.running {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("menu-guard".into())
        .spawn(run);
    match spawned {
        Ok(_) => guarding.running = true,
        Err(_) => guarding.apps.clear(),
    }
}

/// An open menu the guard has seen.
struct Open {
    pid: i32,
    since: Instant,
    bounds: Rect,
}

/// The guard's state between looks.
struct Guard {
    own: i32,
    /// Its hold's id and the front app whose input it holds.
    hold: Option<(u64, i32)>,
    open: Vec<Open>,
    listed: Option<Instant>,
    closed_at: Option<Instant>,
    /// The holds' count of the user's input when the menus opened.
    input_from: u64,
    /// The front app it last couldn't hold for, logged once.
    failed: Option<i32>,
}

fn run() {
    let mut guard = Guard {
        own: own_pid(),
        hold: None,
        open: Vec::new(),
        listed: None,
        closed_at: None,
        input_from: super::key_hold::user_input_seen(),
        failed: None,
    };
    while guard.look() {
        std::thread::sleep(LOOK_EVERY);
    }
}

impl Guard {
    /// One look. False when the guard has nothing left to watch, and its
    /// thread ends.
    fn look(&mut self) -> bool {
        let due =
            self.closed_at.is_some() || self.listed.is_none_or(|at| at.elapsed() >= LIST_EVERY);
        if due && !self.list() {
            return false;
        }
        if let Some((id, front)) = self.hold
            && !super::key_hold::holds(id)
        {
            log::info!("menu guard: its hold of pid {front}'s input was taken over or ended");
            self.hold = None;
        }
        // A release looks again at once, as the guard may hold for a new
        // front app; one more look is enough.
        for _ in 0..2 {
            let menus: Vec<Menu> = self
                .open
                .iter()
                .map(|o| Menu {
                    app: o.pid,
                    since_open: o.since.elapsed(),
                })
                .collect();
            let l = Look {
                menus: &menus,
                front: super::input::front(),
                own: self.own,
                hold: self
                    .hold
                    .map_or(Hold::None, |(_, front)| Hold::Holding { front }),
                other_hold: super::key_hold::other_holding(),
                user_input: super::key_hold::user_input_seen() != self.input_from,
                since_close: self.closed_at.map(|at| at.elapsed()),
            };
            match step(l) {
                Step::Keep => break,
                Step::Hold(front) => {
                    self.start(front);
                    break;
                }
                Step::Close(why) => {
                    for o in &self.open {
                        let cancelled = super::ax::cancel_menu_at(&[o.pid], o.bounds.mid());
                        log::info!(
                            "menu guard: closing pid {}'s menu ({why:?}): {cancelled}",
                            o.pid
                        );
                    }
                    self.closed_at = Some(Instant::now());
                    break;
                }
                Step::Release(end) => self.release(end),
            }
        }
        true
    }

    /// List the open menus of the apps it watches, and stop watching an
    /// app with none whose agent's input is too long ago. False when no
    /// app is left and nothing goes on, and the thread ends: decided in
    /// the lock `after_input` takes, so its input starts a new thread.
    fn list(&mut self) -> bool {
        self.listed = Some(Instant::now());
        let pids: Vec<i32> = lock().apps.iter().map(|(p, _)| *p).collect();
        let menus = open_menus(&pids);
        if self.open.is_empty() && !menus.is_empty() {
            self.input_from = super::key_hold::user_input_seen();
        }
        self.open.retain(|o| menus.iter().any(|(p, _)| *p == o.pid));
        for (pid, bounds) in menus {
            if let Some(o) = self.open.iter_mut().find(|o| o.pid == pid) {
                o.bounds = bounds;
                continue;
            }
            log::info!("menu guard: pid {pid}'s menu is open on an Agent Display");
            self.open.push(Open {
                pid,
                since: Instant::now(),
                bounds,
            });
        }
        let mut guarding = lock();
        let open = &self.open;
        guarding
            .apps
            .retain(|(pid, last)| watching(last.elapsed(), open.iter().any(|o| o.pid == *pid)));
        if guarding.apps.is_empty() && self.hold.is_none() && self.closed_at.is_none() {
            guarding.running = false;
            return false;
        }
        true
    }

    /// Hold the input of the user's front app `front`, if it may start.
    fn start(&mut self, front: i32) {
        let window = super::ax::focused_window_id(front);
        let oldest = self
            .open
            .iter()
            .map(|o| o.since.elapsed())
            .max()
            .unwrap_or_default();
        let limit = GUARD_MAX.saturating_sub(oldest) + CLOSE_WAIT;
        let hold = window.and_then(|window_id| {
            let user = WindowTarget {
                pid: front,
                window_id,
            };
            super::key_hold::start_yielding(user, limit)
        });
        let Some(hold) = hold else {
            if self.failed != Some(front) {
                self.failed = Some(front);
                log::info!(
                    "menu guard: can't hold pid {front}'s input yet (focused window known: {}); looking again",
                    window.is_some()
                );
            }
            return;
        };
        self.failed = None;
        self.hold = Some((hold.detach(), front));
        log::info!(
            "menu guard: holding pid {front}'s input while {} agent menu(s) are open",
            self.open.len()
        );
    }

    /// End its hold, if any, and send what it held on.
    fn release(&mut self, end: End) {
        if let Some((id, front)) = self.hold.take() {
            super::key_hold::finish(id, agent_screen_model::key_hold::End::HandedBack);
            log::info!("menu guard: released pid {front}'s input: {end:?}");
        }
        self.closed_at = None;
        self.input_from = super::key_hold::user_input_seen();
        if end == End::CloseTimedOut {
            // Holding for a menu that won't close only keeps the user's
            // keys: leave its app until the agent's next input.
            let stayed: Vec<i32> = self.open.drain(..).map(|o| o.pid).collect();
            log::info!("menu guard: menus of {stayed:?} stayed open; no longer guarded");
            lock().apps.retain(|(pid, _)| !stayed.contains(pid));
        }
    }
}
