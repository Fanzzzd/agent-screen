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
//! give-back right after the action, and so does any app that comes to the
//! front right after an agent's key, click or element action reached it,
//! with a window that input opened, or its focused window on an Agent
//! Display, as
//! Finder does for Command-F (#466). The user's keys meanwhile count for
//! the app they had in front (`meant`). The rules are in
//! `agent_screen_model::launch_front` and `agent_screen_model::input_front`.

use agent_screen_model::input_front::{
    self, AfterInput, Brought, FOCUS_SETTLES, INPUT_AFTER, Taken,
};
use agent_screen_model::launch_front::{self, ACTIVATE_AFTER, GIVE_BACK, Guards};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Instant;

static GUARDS: Mutex<Guards<Instant>> = Mutex::new(Guards::new());

/// The agents' latest input to each app: a posted key or click, or an
/// element action. Kept `INPUT_KEPT`.
static INPUTS: Mutex<Vec<Input>> = Mutex::new(Vec::new());

/// The spans in which an app held the front by an agent's doing, until its
/// give-back ended.
static TAKEN: Mutex<Taken<Instant>> = Mutex::new(Taken::new());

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
/// thread of its own. An activation right after the agent's input to the
/// app is the Shell's to hand to `after_input`, which knows the agents'
/// apps. Called on the main thread: it reads only the guards and the last
/// actions' times.
pub(crate) fn activated(pid: i32, bundle: Option<&str>, previous: Option<i32>) {
    let now = Instant::now();
    let launch = lock(&GUARDS).since(pid, now);
    let (why, since) = match launch {
        Some(since) => (Why::Launch, since),
        None if launch_front::is_system_panel(bundle, &test_panel()) => {
            match super::catch::last_driven() {
                Some(at) if at + launch_front::PANEL_AFTER_ACTION >= now => (Why::Panel, at),
                _ => return,
            }
        }
        None => return,
    };
    start(pid, previous, why, since, now);
}

/// `pid` came to the front at `at`, after `previous`, which is an agent's
/// app when `previous_agents` says so. Within `INPUT_AFTER` of the agent's
/// input to `pid`, give the front back on a thread of its own as
/// `input_front::give_back_after_input` says, and say true: that input
/// decides, not the rule for apps on an Agent Display. A launch's guard
/// decides first. Called on the main thread.
pub(crate) fn after_input(
    pid: i32,
    previous: Option<i32>,
    previous_agents: bool,
    at: Instant,
) -> bool {
    let Some((since, _)) = last_input(pid, at) else {
        return false;
    };
    if lock(&GUARDS).since(pid, at).is_none() {
        start(pid, previous, Why::Input { previous_agents }, since, at);
    }
    true
}

/// Give the front back from `pid`, which came to the front at `now` after
/// `previous`, for `why`, from `since` on, on a thread of its own.
fn start(pid: i32, previous: Option<i32>, why: Why, since: Instant, now: Instant) {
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
        let to = match why {
            Why::Launch => decide(pid, previous, since),
            Why::Panel => decide_panel(pid, previous, since, now),
            Why::Input { previous_agents } => {
                decide_input(pid, previous, previous_agents, since, now)
            }
        };
        if let Some(to) = to {
            match why {
                Why::Launch => log::info!(
                    "launch: pid {pid} made itself the front app during its launch; giving the front back to pid {to}"
                ),
                Why::Panel => log::info!(
                    "launch: system panel pid {pid} came to the front after an agent's action; giving the front back to pid {to}"
                ),
                Why::Input { .. } => log::info!(
                    "launch: pid {pid} made itself the front app {} ms after an agent's input to it; giving the front back to pid {to}",
                    now.duration_since(since).as_millis()
                ),
            }
            let input = matches!(why, Why::Input { .. });
            // The user's keys from the input on went to `pid` only because
            // it came to the front: they can't reach it before that.
            if input {
                lock(&TAKEN).begin(pid, to, since);
            }
            give_back(pid, to, since);
            if input {
                lock(&TAKEN).end(pid, Instant::now());
            }
        }
        lock(&GIVING).retain(|&p| p != pid);
    });
}

/// What made an app's activation Agent Screen's to undo.
#[derive(Clone, Copy)]
enum Why {
    /// A launch of the running app (`guard`).
    Launch,
    /// A system panel right after an agent's action.
    Panel,
    /// The agent's input to the app just before (`note_input`), the app
    /// before it being an agent's app or not.
    Input { previous_agents: bool },
}

/// The agent's input to an app: when it last reached the app, and the ids
/// of every window there was when this run of input began, at most
/// `INPUT_AFTER` earlier, for telling a window it opened from one the user
/// had.
struct Input {
    pid: i32,
    at: Instant,
    windows_at: Instant,
    windows: Arc<HashSet<u32>>,
}

/// How long an input stays known: past `INPUT_AFTER`, for an activation
/// the Shell handles late.
const INPUT_KEPT: std::time::Duration = std::time::Duration::from_secs(10);

/// The agent's key, click or element action is about to reach `pid`: an
/// activation of `pid` in the next `INPUT_AFTER` may be that input's doing.
/// Lists the windows there are first when the last list is `INPUT_AFTER`
/// old, so a window the input opens shows as new.
pub(crate) fn note_input(pid: i32) {
    let now = Instant::now();
    let fresh = lock(&INPUTS)
        .iter()
        .find(|i| i.pid == pid)
        .filter(|i| i.windows_at + INPUT_AFTER >= now)
        .map(|i| (i.windows_at, i.windows.clone()));
    let (windows_at, windows) = fresh.unwrap_or_else(|| (now, Arc::new(super::cg::all_ids())));
    let mut inputs = lock(&INPUTS);
    inputs.retain(|i| i.pid != pid && i.at + INPUT_KEPT >= now);
    inputs.push(Input {
        pid,
        at: now,
        windows_at,
        windows,
    });
}

/// When the agent's input last reached `pid`, `INPUT_AFTER` or less before
/// `at`, with the windows there were before it.
fn last_input(pid: i32, at: Instant) -> Option<(Instant, Arc<HashSet<u32>>)> {
    lock(&INPUTS)
        .iter()
        .find(|i| i.pid == pid && i.at <= at && i.at + INPUT_AFTER >= at)
        .map(|i| (i.at, i.windows.clone()))
}

/// The app a key of the user's that went to `pid` at `at` was meant for,
/// when `pid` held the front then by an agent's doing
/// (`input_front::Taken::meant`).
pub(crate) fn meant(pid: i32, at: Instant) -> Option<i32> {
    lock(&TAKEN).meant(pid, at)
}

/// Who gets the front back from `pid`, which came to the front at
/// `activated_at` after the agent's input to it at `input_at`
/// (`input_front::give_back_after_input`). Waits up to
/// `input_front::FOCUS_SETTLES` for the app's windows to show the input's
/// doing. Blocking.
fn decide_input(
    pid: i32,
    previous: Option<i32>,
    previous_agents: bool,
    input_at: Instant,
    activated_at: Instant,
) -> Option<i32> {
    if previous_agents {
        log::info!(
            "launch: pid {pid} came to the front after an agent's input, over pid {previous:?}, an agent's app too; no give-back"
        );
        return None;
    }
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let ours = super::ime::holding(pid)
        || super::armed_hold::holding()
        || super::real_input::holding(pid)
        || super::catch::ours_lately(pid);
    let user_chose = super::catch::user_brought_forward(pid, input_at);
    if user_chose {
        log::info!("launch: the user brought pid {pid} forward; it stays in front");
    }
    let agents_window = !ours && !user_chose && input_window(pid, activated_at);
    input_front::give_back_after_input(
        &AfterInput {
            pid,
            previous,
            previous_agents,
            own,
            input_at: Some(input_at),
            activated_at,
            agents_window,
            brought: if ours {
                Some(Brought::Ours)
            } else if user_chose {
                Some(Brought::User)
            } else {
                None
            },
        },
        Instant::now(),
    )
}

/// Whether `pid`'s windows show the agent's input brought it to the front
/// (`input_front::agents_window`): one on screen that is new since the
/// input began, or its focused window on an Agent Display. Looks until
/// `FOCUS_SETTLES` after `activated_at`. Blocking.
fn input_window(pid: i32, activated_at: Instant) -> bool {
    let Some((_, existed)) = last_input(pid, activated_at) else {
        return false;
    };
    let mut focused = None;
    loop {
        focused = super::ax::focused_window_id(pid).or(focused);
        let windows: Vec<u32> = super::cg::on_screen_windows()
            .into_iter()
            .filter(|w| w.target.pid == pid && w.layer == 0)
            .map(|w| w.target.window_id)
            .collect();
        if input_front::agents_window(
            focused,
            &windows,
            |w| existed.contains(&w),
            super::input::on_agent_display,
        ) {
            return true;
        }
        if activated_at.elapsed() >= FOCUS_SETTLES {
            log::info!(
                "launch: pid {pid} came to the front after an agent's input with windows {windows:?}, focused {focused:?}, all there before and off the Agent Displays; it stays in front"
            );
            return false;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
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
