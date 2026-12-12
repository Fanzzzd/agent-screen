//! Keeps an agent's open pop-up menu from taking the user's keys. The
//! rules are in `agent_screen_model::menu_guard`: after an agent's input
//! to an app, a menu of that app open on an Agent Display while the user
//! has another app in front holds the user's input (`key_hold`); at their
//! first key, modifier tap or press the agents' menus close, through
//! `AXCancel`, and the input goes on to their app. One thread guards every
//! app, with one hold, which yields to any other hold and starts again
//! after it.

use agent_screen_model::menu_guard::{
    End, Hold, LIST_EVERY, LOOK_EVERY, Look, Menu, Opening, Step, step, watching,
};
use agent_screen_model::open_menu::MENU_LAYER;
use std::sync::Mutex;
use std::time::Instant;

use crate::model::Rect;

/// The apps the guard watches, with the agent's last input to each, and
/// whether its thread runs.
struct Guarding {
    apps: Vec<(i32, Instant)>,
    opening: Option<Prepared>,
    running: bool,
}

struct Prepared {
    opening: Opening,
    // A launch or another guard can already be holding. Its input
    // still counts toward closing the first menu that appears.
    hold: Option<super::key_hold::Hold>,
    since: Instant,
}

static GUARDING: Mutex<Guarding> = Mutex::new(Guarding {
    apps: Vec::new(),
    opening: None,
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
/// window, its id and bounds. Leaves out the windows in `not_menus`, and
/// forgets those that are gone.
fn open_menus(pids: &[i32], not_menus: &mut Vec<u32>) -> Vec<(i32, u32, Rect)> {
    let listed = super::cg::on_screen_listed();
    not_menus.retain(|id| listed.iter().any(|w| w.window == *id));
    let mut menus: Vec<(i32, u32, Rect)> = Vec::new();
    for w in listed {
        if pids.contains(&w.pid)
            && w.layer == MENU_LAYER
            && w.alpha >= 0.99
            && !not_menus.contains(&w.window)
            && !menus.iter().any(|(p, _, _)| *p == w.pid)
            && super::input::on_agent_display_at(w.bounds)
        {
            menus.push((w.pid, w.window, w.bounds));
        }
    }
    menus
}

/// The agent just sent input to app `pid` that may open a menu: if one of
/// it opens on an Agent Display, guard the user's keys from it. Returns
/// at once; the guard runs on a thread of its own.
pub(crate) fn after_input(pid: i32) {
    watch(pid, None);
}

/// Right before dispatching a known menu opener, cover the gap between
/// AppKit starting menu tracking and WindowServer listing the window.
/// A hold already in progress stays in charge. Never wait on the OS
/// with the watch lock held.
pub(crate) fn before_menu(pid: i32) {
    if pid == own_pid() {
        return;
    }
    let prepared = Opening::new(
        pid,
        super::input::front(),
        own_pid(),
        super::key_hold::user_input_seen(),
    )
    .map(|opening| Prepared {
        hold: super::key_hold::start_yielding(opening.front),
        opening,
        since: Instant::now(),
    });
    watch(pid, prepared);
}

fn watch(pid: i32, prepared: Option<Prepared>) {
    if pid == own_pid() {
        return;
    }
    let mut guarding = lock();
    if let Some(next) = prepared {
        // Two presses can precede the first snapshot. Give the later
        // one a full interval without losing the earlier input count.
        if let Some(first) = &mut guarding.opening
            && next.hold.is_none()
        {
            first.since = next.since;
        } else {
            guarding.opening = Some(next);
        }
    }
    match guarding.apps.iter_mut().find(|(p, _)| *p == pid) {
        Some(entry) => entry.1 = Instant::now(),
        None => guarding.apps.push((pid, Instant::now())),
    }
    if guarding.running {
        return;
    }
    guarding.running = std::thread::Builder::new()
        .name("menu-guard".into())
        .spawn(run)
        .is_ok();
    if !guarding.running {
        guarding.apps.clear();
        guarding.opening = None;
    }
}

/// An open menu the guard has seen.
struct Open {
    pid: i32,
    window: u32,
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
    /// Windows at the menu level where `AXCancel` found no menu, left
    /// alone until they go.
    not_menus: Vec<u32>,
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
        not_menus: Vec::new(),
    };
    while guard.look() {
        std::thread::sleep(LOOK_EVERY);
    }
}

impl Guard {
    /// One look. False when the guard has nothing left to watch, and its
    /// thread ends.
    fn look(&mut self) -> bool {
        let due = self.closed_at.is_some()
            || lock().opening.is_some()
            || self.listed.is_none_or(|at| at.elapsed() >= LIST_EVERY);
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
                    self.close(why);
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
        let listed = Instant::now();
        self.listed = Some(listed);
        let pids: Vec<i32> = lock().apps.iter().map(|(p, _)| *p).collect();
        let menus = open_menus(&pids, &mut self.not_menus);
        let was_empty = self.open.is_empty();
        if was_empty && !menus.is_empty() {
            self.input_from = super::key_hold::user_input_seen();
        }
        self.open
            .retain(|o| menus.iter().any(|(p, _, _)| *p == o.pid));
        for (pid, window, bounds) in menus {
            if let Some(o) = self.open.iter_mut().find(|o| o.pid == pid) {
                o.window = window;
                o.bounds = bounds;
                continue;
            }
            log::info!("menu guard: pid {pid}'s menu is open on an Agent Display");
            self.open.push(Open {
                pid,
                window,
                since: Instant::now(),
                bounds,
            });
        }
        let mut guarding = lock();
        let open = &self.open;
        // A snapshot begun before the press can't rule out its menu.
        // Adopt the hold, including any input that arrived before this
        // snapshot. With no menu, step() immediately releases it.
        if let Some(p) = guarding.opening.take_if(|p| {
            !p.opening.waiting(
                listed.saturating_duration_since(p.since),
                super::input::front(),
                !open.is_empty(),
            )
        }) {
            if let Some(hold) = p.hold {
                self.hold = Some((hold.detach(), p.opening.front));
            }
            if was_empty {
                self.input_from = p.opening.input_from;
            }
        }
        guarding
            .apps
            .retain(|(pid, last)| watching(last.elapsed(), open.iter().any(|o| o.pid == *pid)));
        if guarding.apps.is_empty()
            && guarding.opening.is_none()
            && self.hold.is_none()
            && self.closed_at.is_none()
        {
            guarding.running = false;
            return false;
        }
        true
    }

    /// Hold the input of the user's front app `front`, if it may start.
    /// The hold needs no window of theirs, as it never moves the focus.
    fn start(&mut self, front: i32) {
        let Some(hold) = super::key_hold::start_yielding(front) else {
            if self.failed != Some(front) {
                self.failed = Some(front);
                log::info!("menu guard: can't hold pid {front}'s input yet; looking again");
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

    /// Close the open menus, and wait for them to go. A window where
    /// `AXCancel` finds no menu is left alone until it goes; when none of
    /// them was a menu, the held input goes on at once.
    fn close(&mut self, why: agent_screen_model::menu_guard::Why) {
        let mut not_menus = Vec::new();
        for o in &self.open {
            let cancelled = super::ax::cancel_menu_at(&[o.pid], o.bounds.mid());
            log::info!(
                "menu guard: closing pid {}'s menu ({why:?}): {cancelled}",
                o.pid
            );
            if !cancelled {
                not_menus.push(o.window);
            }
        }
        self.open.retain(|o| !not_menus.contains(&o.window));
        self.not_menus.extend(not_menus);
        if self.open.is_empty() {
            self.release(End::NotMenu);
        } else {
            self.closed_at = Some(Instant::now());
        }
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
