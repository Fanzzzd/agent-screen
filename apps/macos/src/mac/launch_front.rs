//! A launch of a running app keeps the user's front app (ADR 0001). Asked
//! for a window, an app may activate itself as the window shows: Finder
//! does for New Finder Window and for a folder `open -g` hands it, and it
//! then stayed the active app while the user typed into it. While the
//! launch runs and `launch_front::TAIL` after, each activation of its app
//! that neither the user nor Agent Screen asked for gives the front back
//! to the app before it, with that app's focused window key, as the front
//! hold's give-back does: `NSRunningApplication.activate` from a
//! background app is only a request on macOS 14 and later, and macOS may
//! ignore it. A system panel such as autofill's, which an agent's click
//! or focus into a background app's text field brings up, gets the same
//! give-back right after the action. The rules are in
//! `agent_screen_model::launch_front`.

use agent_screen_model::launch_front::{self, ACTIVATE_AFTER, GIVE_BACK, Guards};
use std::sync::Mutex;
use std::time::Instant;

static GUARDS: Mutex<Guards<Instant>> = Mutex::new(Guards::new());

/// The apps a give-back runs for now, so one activation's give-back isn't
/// doubled by the next.
static GIVING: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A launch of the running app `pid`, guarded until it drops and
/// `launch_front::TAIL` after.
pub(crate) struct Guard {
    id: u64,
}

/// Guard a launch of the running app `pid` from now.
pub(crate) fn guard(pid: i32) -> Guard {
    Guard {
        id: lock(&GUARDS).begin(pid, Instant::now()),
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        lock(&GUARDS).end(self.id, Instant::now());
    }
}

/// `pid`, with bundle id `bundle`, came to the front after `previous`, as
/// macOS reported it. While a launch of `pid` is guarded, or when `pid` is
/// a system panel such as autofill's that came up right after an agent's
/// action (`launch_front::panel_give_back_to`), give the front back on a
/// thread of its own. Called on the main thread: it reads only the guards
/// and the last action's time.
pub(crate) fn activated(pid: i32, bundle: Option<&str>, previous: Option<i32>) {
    let now = Instant::now();
    let launch = lock(&GUARDS).since(pid, now);
    let since = match launch {
        Some(since) => since,
        None if launch_front::is_system_panel(bundle, &test_panel()) => {
            match super::catch::last_driven() {
                Some(at) if at + launch_front::PANEL_AFTER_ACTION >= now => at,
                _ => return,
            }
        }
        None => return,
    };
    let panel = launch.is_none();
    if previous.is_none_or(|p| p == pid) {
        return;
    }
    {
        let mut giving = lock(&GIVING);
        if giving.contains(&pid) {
            return;
        }
        giving.push(pid);
    }
    std::thread::spawn(move || {
        let to = if panel {
            decide_panel(pid, previous, since, now)
        } else {
            decide(pid, previous, since)
        };
        if let Some(to) = to {
            if panel {
                log::info!(
                    "launch: system panel pid {pid} came to the front after an agent's action; giving the front back to pid {to}"
                );
            } else {
                log::info!(
                    "launch: pid {pid} made itself the front app during its launch; giving the front back to pid {to}"
                );
            }
            give_back(pid, to, since);
        }
        lock(&GIVING).retain(|&p| p != pid);
    });
}

/// The e2e instance's stand-in for a system panel, a fixture app's bundle
/// id from `AGENTSCREEN_TEST_PANEL`: no script can make autofill present.
fn test_panel() -> Vec<&'static str> {
    static ID: std::sync::OnceLock<Option<String>> = std::sync::OnceLock::new();
    ID.get_or_init(|| {
        (cfg!(debug_assertions) && std::env::var("AGENTSCREEN_INSTANCE").as_deref() == Ok("e2e"))
            .then(|| std::env::var("AGENTSCREEN_TEST_PANEL").ok())
            .flatten()
    })
    .as_deref()
    .into_iter()
    .collect()
}

/// Who gets the front back from the system panel `pid`, which came to the
/// front at `now` after an agent acted at `agent_at`
/// (`launch_front::panel_give_back_to`).
fn decide_panel(pid: i32, previous: Option<i32>, agent_at: Instant, now: Instant) -> Option<i32> {
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let ours = super::armed_hold::holding() || super::real_input::holding(pid);
    let user_at = super::catch::last_focus_press();
    let to = launch_front::panel_give_back_to(previous, pid, own, agent_at, user_at, ours, now);
    if to.is_none() {
        log::info!(
            "launch: system panel pid {pid} came to the front within 3 s of the user's click, Tab or Command shortcut; it stays"
        );
    }
    to
}

/// Who gets the front back from `pid` (`launch_front::give_back_to`).
/// Blocking.
fn decide(pid: i32, previous: Option<i32>, since: Instant) -> Option<i32> {
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let ours =
        super::ime::holding(pid) || super::armed_hold::holding() || super::real_input::holding(pid);
    let user_chose = super::catch::user_brought_forward(pid, since);
    if user_chose {
        log::info!("launch: the user brought pid {pid} forward; it stays in front");
    }
    launch_front::give_back_to(previous, pid, own, true, ours, user_chose)
}

/// Give the front back from `pid` to `to`, with `to`'s focused window key,
/// unless the user brings `pid` forward or another app comes to the front
/// meanwhile, and say whether `to` is in front. WindowServer's front
/// process first (`input::give_front`), as the front hold's give-back
/// does; after `ACTIVATE_AFTER` without it, `NSRunningApplication` too.
/// Blocking, up to `GIVE_BACK`.
pub(crate) fn give_back(pid: i32, to: i32, since: Instant) -> bool {
    let asked = Instant::now();
    let stop = || super::catch::user_brought_forward(pid, since);
    let window = super::ax::focused_window_id(to);
    let sent = window.is_some_and(|w| {
        super::input::give_front_if(to, w, || !stop() && super::input::server_front() == pid)
    });
    let mut activated = false;
    loop {
        let front = super::input::server_front();
        if front == to {
            log::info!(
                "launch: pid {to} is in front again after {} ms",
                asked.elapsed().as_millis()
            );
            return true;
        }
        // The user, or something else, moved the front on: that stands.
        if front != pid && front > 0 {
            log::info!("launch: pid {front} came to the front instead of pid {to}; left as is");
            return false;
        }
        if stop() {
            log::info!("launch: the user brought pid {pid} forward; it stays in front");
            return false;
        }
        if asked.elapsed() >= GIVE_BACK {
            log::warn!(
                "launch: pid {to} didn't come back to the front from pid {pid} (window {window:?}, asked: {sent})"
            );
            return false;
        }
        if !activated && (!sent || asked.elapsed() >= ACTIVATE_AFTER) {
            activated = true;
            super::app::activate_if(to, || !stop() && super::input::server_front() == pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}
