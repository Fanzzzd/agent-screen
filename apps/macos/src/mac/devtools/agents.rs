use super::{AgentsHold, channel, has_pipe};
use crate::model::WindowTarget;
use parking_lot::Mutex;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// The agents' own browser instances (ADR 0022), shared by every session:
/// each pid with when it started and its `--user-data-dir=` argument.
fn agents() -> parking_lot::MutexGuard<'static, HashMap<i32, (Instant, String)>> {
    static AGENTS: std::sync::LazyLock<Mutex<HashMap<i32, (Instant, String)>>> =
        std::sync::LazyLock::new(Default::default);
    AGENTS.lock()
}

/// Launches and quits of the agents' instances (ADR 0022).
static USE: Mutex<agent_screen_model::agent_browser::AgentsUse> =
    Mutex::new(agent_screen_model::agent_browser::AgentsUse::new());
static USE_CHANGED: parking_lot::Condvar = parking_lot::Condvar::new();

fn using() -> parking_lot::MutexGuard<'static, agent_screen_model::agent_browser::AgentsUse> {
    USE.lock()
}

impl Drop for AgentsHold {
    fn drop(&mut self) {
        using().release();
        USE_CHANGED.notify_all();
    }
}

/// Hold the agents' instances for a launch that may open a window in one.
/// Waits for a quit that started to end, up to 10 s, so the launch then
/// finds the instance gone and starts a new one.
pub(crate) fn hold_agents() -> AgentsHold {
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut state = using();
    while !state.hold() {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            tracing::warn!(
                "devtools: a quit of the agents' browser still runs after 10 s; launching anyway"
            );
            state.force_hold();
            break;
        }
        USE_CHANGED.wait_for(&mut state, left);
    }
    AgentsHold(())
}

/// Run `quit` unless a launch holds the agents' instances, or anyway with
/// `force`. Whether it ran.
fn quitting<T>(force: bool, quit: impl FnOnce() -> T) -> Option<T> {
    if !using().begin_quit(force) {
        return None;
    }
    let done = quit();
    using().end_quit();
    USE_CHANGED.notify_all();
    Some(done)
}

/// Note that `pid` is an agents' browser instance Agent Screen started with
/// `profile_argument`, its `--user-data-dir=` switch. A watch quits it once
/// its pipe counts no page.
pub(crate) fn mark_agents(pid: i32, profile_argument: &str) {
    static WATCH: std::sync::Once = std::sync::Once::new();
    agents().insert(pid, (Instant::now(), profile_argument.to_string()));
    std::thread::spawn(move || {
        if let Some(c) = channel(pid, Duration::from_secs(15)) {
            c.discover();
        } else {
            tracing::warn!(
                "devtools: the agents' instance {pid} gave no pipe within 15 s; links that reach it stay there"
            );
        }
    });
    WATCH.call_once(|| {
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(Duration::from_secs(2));
                end_agents(false);
            }
        });
    });
}

/// Whether `pid` is an agents' browser instance Agent Screen started.
pub(crate) fn is_agents(pid: i32) -> bool {
    agents().contains_key(&pid)
}

pub(super) fn profile_of(pid: i32) -> Option<String> {
    agents().get(&pid).map(|(_, argument)| argument.clone())
}

/// Whether `pid` is an agents' browser instance whose pipe is open. The pipe
/// closes as the process ends, so this needs no look at the process table.
pub(crate) fn is_piped_agents(pid: i32) -> bool {
    is_agents(pid) && has_pipe(pid)
}

/// Forget an ended instance whose `pid` a new process has.
pub(super) fn forget(pid: i32) {
    agents().remove(&pid);
}

/// The agents' browser instance on `profile` whose pipe is open, with the
/// switch that names its profile.
pub(crate) fn piped_agents(profile: &std::path::Path) -> Option<(i32, Vec<String>)> {
    let known = agents().clone();
    known
        .into_iter()
        .map(|(pid, (_, argument))| (pid, vec![argument]))
        .find(|(pid, argv)| {
            agent_screen_model::agent_browser::is_agents(argv, profile) && has_pipe(*pid)
        })
}

/// Whether any agents' browser instance Agent Screen started may run.
pub(crate) fn any_agents() -> bool {
    !agents().is_empty()
}

/// Whether `pid` still is that instance: a pid can be reused after a crash.
fn still_agents(pid: i32) -> bool {
    let Some(argument) = agents().get(&pid).map(|(_, a)| a.clone()) else {
        return false;
    };
    let ours = crate::mac::app::arguments(pid).is_some_and(|argv| argv.contains(&argument));
    if !ours {
        agents().remove(&pid);
    }
    ours
}

/// Close the agents' window `target` through its instance's pipe: Dia's
/// close button takes no accessibility press. Whether it asked.
pub(crate) fn close_agents_window(target: WindowTarget) -> bool {
    if !is_agents(target.pid) {
        return false;
    }
    let Some(frame) = crate::mac::windows::find(target.window_id).map(|w| w.bounds) else {
        return false;
    };
    channel(target.pid, Duration::from_secs(1)).is_some_and(|c| c.close_window_at(frame) > 0)
}

/// Quit the agents' browser instance `pid`: hidden first, through its pipe,
/// then, if it still runs after 1 s, with SIGTERM, and after 2 s more with
/// SIGKILL. It is on the agents' profile, checked
/// by its command line before any signal.
/// Skipped while a launch holds the agents' instances, which may be
/// opening a window in this one.
pub(crate) fn quit_agents(pid: i32) -> bool {
    quitting(false, || quit_now(pid)).unwrap_or(false)
}

fn kill_failed(pid: i32, signal: libc::c_int) -> bool {
    // SAFETY: `kill` takes a pid and a signal number by value and touches no memory of ours.
    unsafe { libc::kill(pid, signal) != 0 }
}

/// End the agents' browser instance `pid` at once: it answers nothing, and
/// left running it would hold the agents' profile.
pub(super) fn kill(pid: i32) {
    if still_agents(pid) {
        kill_failed(pid, libc::SIGKILL);
        agents().remove(&pid);
    }
}

fn quit_now(pid: i32) -> bool {
    if !still_agents(pid) {
        return false;
    }
    let ended = |ms: u64| {
        (0..ms / 100).any(|_| {
            std::thread::sleep(Duration::from_millis(100));
            kill_failed(pid, 0)
        })
    };
    // Hidden first: Dia moves a window it closes to the middle of the main
    // screen, where the user would see it. Hiding activates nothing.
    crate::mac::app::hide(pid);
    for _ in 0..10 {
        if crate::mac::app::is_hidden(pid) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let closed = channel(pid, Duration::from_secs(1)).is_some_and(|c| c.close_browser());
    let gone = ended(1000)
        || kill_failed(pid, libc::SIGTERM)
        || ended(2000)
        || kill_failed(pid, libc::SIGKILL)
        || ended(1000);
    tracing::info!(
        "devtools: quit the agents' browser instance {pid}: asked through its pipe {closed}, ended {gone}"
    );
    agents().remove(&pid);
    gone
}

/// What to do now that the agents' instance `pid` came to the front by
/// something other than Agent Screen, from the user's latest input.
pub(crate) fn on_agents_activated(pid: i32) -> agent_screen_model::agent_browser::AgentsActivated {
    let users_running = crate::mac::app::bundle_of(pid).is_some_and(|bundle| {
        crate::mac::app::running_pids(&bundle)
            .iter()
            .any(|&p| !is_agents(p))
    });
    agent_screen_model::agent_browser::agents_activated(
        &crate::mac::catch::recent_presses(pid),
        users_running,
    )
}

/// Start the user's own browser of the agents' instance `pid`, a new
/// instance on its normal profile, through LaunchServices. A plain launch
/// would hand it to the agents' instance again. Whether it asked.
pub(crate) fn start_users_browser(pid: i32) -> bool {
    let Some(bundle) = crate::mac::app::bundle_of(pid) else {
        return false;
    };
    // A link that brought the instance forward opens the user's browser
    // with its page: a second start would add an empty window. Wait until
    // the instance's pages so far are decided.
    if let Some(c) = channel(pid, Duration::from_millis(500)) {
        c.settle();
    }
    if forwarded_recently() {
        tracing::info!("devtools: a link already opened the user's browser");
        return false;
    }
    let opened = crate::mac::app::open_new_instance(&bundle, None, &users_browser_arguments());
    tracing::info!(
        "devtools: the user launched their browser and the agents' instance {pid} got it; opening theirs, {}: {opened:?}",
        bundle.display()
    );
    opened.is_ok()
}

/// When Agent Screen last forwarded a link to the user's browser.
pub(super) static FORWARDED: Mutex<Option<Instant>> = Mutex::new(None);

fn forwarded_recently() -> bool {
    FORWARDED
        .lock()
        .is_some_and(|at| at.elapsed() < Duration::from_secs(3))
}

/// Test builds may start the user's browser with these arguments, such as
/// a stand-in profile, so a test never opens the user's own.
fn users_browser_arguments() -> Vec<String> {
    if !cfg!(debug_assertions) {
        return Vec::new();
    }
    std::env::var("AGENTSCREEN_USERS_BROWSER_ARGS")
        .ok()
        .and_then(|a| serde_json::from_str(&a).ok())
        .unwrap_or_default()
}

/// Move the page `target`, which a link from outside opened in the agents'
/// instance `pid`, to the user's own browser: open `url` through
/// LaunchServices in a new instance on the user's profile, then close the
/// page there.
/// When the user's browser runs, that new instance hands the page to it
/// and quits, as Chromium does with a second start on one profile (#235).
pub(super) fn forward_link(pid: i32, target: &str, url: &str) {
    let Some(bundle) = crate::mac::app::bundle_of(pid) else {
        return;
    };
    // The page closes only once the user's browser took it: a link it
    // can't open stays in the agents' instance.
    let opened = crate::mac::app::open_new_instance(&bundle, Some(url), &users_browser_arguments());
    let closed = opened.is_ok()
        && channel(pid, Duration::from_secs(1)).is_some_and(|c| c.close_target(target));
    tracing::info!(
        "devtools: a link reached the agents' instance {pid}; opened it in the user's browser: {opened:?}, closed its page: {closed}"
    );
}

/// Quit each agents' browser instance that has nothing left, as its pipe
/// counts pages, or every one when `all`, as Agent Screen quits: left
/// running, it would take the user's Dock click, `open -a` and links once
/// the user's own browser isn't running, since macOS hands those to any
/// running instance.
pub(crate) fn end_agents(all: bool) {
    let pids: Vec<(i32, Instant)> = agents().iter().map(|(p, (at, _))| (*p, *at)).collect();
    for (pid, started) in pids {
        if kill_failed(pid, 0) {
            agents().remove(&pid);
            continue;
        }
        let idle = || {
            agent_screen_model::agent_browser::idle(
                started.elapsed().as_secs(),
                channel(pid, Duration::from_secs(1)).and_then(|c| c.page_count()),
            )
        };
        // A launch that takes the instance after the count keeps it: the
        // quit doesn't start while the launch holds it.
        if all || idle() {
            quitting(all, || quit_now(pid));
        }
    }
}
