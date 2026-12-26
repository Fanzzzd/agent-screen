//! A launch of a running app keeps the user's front app (ADR 0001). Asked
//! for a window, an app may activate itself as the window shows: Finder
//! does for New Finder Window and for a folder `open -g` hands it, and it
//! then stayed the active app while the user typed into it. While the
//! launch runs and `launch_front::TAIL` after, each activation of its app
//! that neither the user nor Agent Screen asked for gives the front back
//! to the app before it, with that app's focused window key. The app is
//! asked through Accessibility: `NSRunningApplication.activate` from a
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

use super::activation_hold;
use agent_screen_model::activation_hold::ArmGen;
use agent_screen_model::input_front::{
    self, AfterInput, Brought, FOCUS_SETTLES, GiveBackEnd, Inputs, Taken,
};
use agent_screen_model::launch_front::{self, ACTIVATE_AFTER, GIVE_BACK, Guards};
use futures::channel::oneshot;
use parking_lot::Mutex;
use std::collections::{HashSet, VecDeque};
use std::sync::{
    Arc, Weak,
    atomic::{AtomicU64, Ordering},
};
use std::time::Instant;

static GUARDS: Mutex<Guards<Instant>> = Mutex::new(Guards::new());

/// The agents' recent inputs to each app, a posted key or click or an
/// element action, with the ids of every window there was before them.
static INPUTS: Mutex<Inputs<Instant, Arc<HashSet<u32>>>> = Mutex::new(Inputs::new());

/// The spans in which an app held the front by an agent's doing, until its
/// give-back ended.
static TAKEN: Mutex<Taken<Instant>> = Mutex::new(Taken::new());

/// The apps a give-back runs for now, so one activation's give-back isn't
/// doubled by the next, each with the reminders waiting for its end.
static GIVING: Mutex<Giving> = Mutex::new(Giving {
    entries: Vec::new(),
    live_gens: Vec::new(),
});
static ARM_GEN: AtomicU64 = AtomicU64::new(1);
static ARM_HISTORY: Mutex<VecDeque<(i32, ArmGen, Instant)>> = Mutex::new(VecDeque::new());

fn latest_gen_at_or_before(pid: i32, at: Instant) -> Option<ArmGen> {
    ARM_HISTORY
        .lock()
        .iter()
        .rev()
        .find(|&&(p, _, when)| pid == p && when <= at && when + input_front::INPUT_AFTER >= at)
        .map(|&(_, g, _)| g)
}

struct EndGen {
    pid: i32,
    generation: ArmGen,
}
impl Drop for EndGen {
    fn drop(&mut self) {
        if self.generation != ArmGen(0) {
            activation_hold::give_back_ended(self.pid, self.generation);
        }
    }
}
struct PendingActivation {
    previous: Option<i32>,
    why: Why,
    since: Instant,
    now: Instant,
    activations: u64,
    end: Arc<EndGen>,
}

struct GivingEntry {
    active_end: Arc<EndGen>,
    active_activations: u64,
    pending: Option<PendingActivation>,
    waiting: Vec<Kept>,
    guarded_ends: Vec<Arc<EndGen>>,
}

fn should_queue_pending(
    active: (ArmGen, u64),
    pending: Option<(ArmGen, u64)>,
    next: (ArmGen, u64),
) -> bool {
    next > active && pending.is_none_or(|p| next > p)
}

struct Giving {
    entries: Vec<GivingEntry>,
    live_gens: Vec<(i32, ArmGen, Weak<EndGen>)>,
}
impl Giving {
    fn end_handle(&mut self, pid: i32, generation: ArmGen) -> Arc<EndGen> {
        self.live_gens.retain(|(_, _, w)| w.strong_count() != 0);
        if let Some(end) = self
            .live_gens
            .iter()
            .find(|(p, g, _)| (*p, *g) == (pid, generation))
            .and_then(|(_, _, w)| w.upgrade())
        {
            return end;
        }
        let end = Arc::new(EndGen { pid, generation });
        if generation != ArmGen(0) {
            activation_hold::register_worker(pid, generation);
        }
        self.live_gens.push((pid, generation, Arc::downgrade(&end)));
        end
    }
}

/// A reminder that may show once the app's give-back ended.
type Kept = oneshot::Sender<()>;

/// Send `kept` once `pid`'s running give-back ends, or decide now when none
/// runs: no give-back then means the app stays in front
/// (`input_front::remind_after`).
fn wait_for_give_back(pid: i32, kept: Kept, guarded: Option<ArmGen>) {
    let mut giving = GIVING.lock();
    let end = guarded.map(|generation| giving.end_handle(pid, generation));
    if let Some(entry) = giving.entries.iter_mut().find(|e| e.active_end.pid == pid) {
        entry.waiting.push(kept);
        entry.guarded_ends.extend(end);
        return;
    }
    drop(giving);
    if input_front::remind_after(GiveBackEnd::NotTried, super::input::is_front(pid)) {
        kept.send(()).ok();
    }
}

/// A launch of the running app `pid`, guarded until it drops and
/// `launch_front::TAIL` after.
pub(crate) struct Guard {
    id: u64,
}

/// Guard a launch of the running app `pid` from now.
pub(crate) fn guard(pid: i32) -> Guard {
    Guard {
        id: GUARDS.lock().begin(pid, Instant::now()),
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        GUARDS.lock().end(self.id, Instant::now());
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
    let launch = GUARDS.lock().since(pid, now);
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
    if super::viewer_input::portal_focus::allows_pid(pid) {
        return;
    }
    start(pid, previous, why, since, now, ArmGen(0));
}

/// `pid` came to the front at `at`, after `previous`, which is an agent's
/// app when `previous_agents` says so. Within `INPUT_AFTER` of the agent's
/// input to `pid`, give the front back on a thread of its own as
/// `input_front::give_back_after_input` says. The shell may show a reminder
/// only if that decision leaves the app in front. A launch's guard or an
/// existing give-back takes precedence: the reminder then waits for that
/// give-back's end. Never block the main thread on the window checks.
pub(crate) fn after_input(
    pid: i32,
    previous: Option<i32>,
    previous_agents: bool,
    at: Instant,
) -> Option<oneshot::Receiver<()>> {
    let generation = latest_gen_at_or_before(pid, at);
    if super::viewer_input::portal_focus::allows_pid(pid) {
        if let Some(generation) = generation {
            let _end = GIVING.lock().end_handle(pid, generation);
        }
        return None;
    }
    let Some((since, _)) = last_input(pid, at) else {
        if let Some(generation) = generation {
            let _end = GIVING.lock().end_handle(pid, generation);
        }
        return None;
    };
    let generation = generation.unwrap_or_default();
    let (kept, decision) = oneshot::channel();
    if GUARDS.lock().since(pid, at).is_some() {
        // The launch's give-back started first, from the activation's
        // monitor: wait for its end.
        wait_for_give_back(pid, kept, Some(generation));
    } else {
        start(
            pid,
            previous,
            Why::Input {
                previous_agents,
                kept: Some(kept),
            },
            since,
            at,
            generation,
        );
    }
    Some(decision)
}

/// Give the front back from `pid`, which came to the front at `now` after
/// `previous`, for `why`, from `since` on, on a thread of its own.
fn start(
    pid: i32,
    previous: Option<i32>,
    mut why: Why,
    since: Instant,
    now: Instant,
    generation: ArmGen,
) {
    let kept = match &mut why {
        Why::Input { kept, .. } => kept.take(),
        _ => None,
    };
    let mut giving = GIVING.lock();
    let end = giving.end_handle(pid, generation);
    if previous.is_none_or(|p| p == pid) {
        drop(giving);
        if let Some(kept) = kept {
            wait_for_give_back(pid, kept, None);
        }
        return;
    }
    let activations = super::input::activations();
    let current = PendingActivation {
        previous,
        why,
        since,
        now,
        activations,
        end,
    };
    if let Some(entry) = giving.entries.iter_mut().find(|e| e.active_end.pid == pid) {
        entry.waiting.extend(kept);
        let active = (entry.active_end.generation, entry.active_activations);
        let pending = entry
            .pending
            .as_ref()
            .map(|p| (p.end.generation, p.activations));
        if !should_queue_pending(active, pending, (generation, activations)) {
            drop(giving);
            return;
        }
        let displaced = entry.pending.replace(current);
        drop(giving);
        drop(displaced);
        return;
    }
    giving.entries.push(GivingEntry {
        active_end: current.end.clone(),
        active_activations: activations,
        pending: None,
        waiting: kept.into_iter().collect(),
        guarded_ends: Vec::new(),
    });
    drop(giving);
    begin(&current);
    std::thread::spawn(move || run(pid, current));
}

fn begin(current: &PendingActivation) {
    if let Why::Input {
        previous_agents: false,
        ..
    } = current.why
        && let Some(before) = current.previous
    {
        TAKEN.lock().begin(current.end.pid, before, current.since);
    }
}

fn run(pid: i32, mut current: PendingActivation) {
    loop {
        let result = resolve(pid, &current);
        let mut giving = GIVING.lock();
        let Some(i) = giving.entries.iter().position(|e| e.active_end.pid == pid) else {
            return;
        };
        let entry = &mut giving.entries[i];
        if let Some(next) = entry.pending.take() {
            entry.active_end = next.end.clone();
            entry.active_activations = next.activations;
            drop(giving);
            drop(current);
            current = next;
            begin(&current);
            continue;
        }
        let entry = giving.entries.swap_remove(i);
        drop(giving);
        drop(entry.active_end);
        drop(entry.guarded_ends);
        drop(current);
        if input_front::remind_after(result, super::input::is_front(pid)) {
            for kept in entry.waiting {
                kept.send(()).ok();
            }
        }
        return;
    }
}

fn resolve(pid: i32, current: &PendingActivation) -> GiveBackEnd {
    let PendingActivation {
        previous,
        ref why,
        since,
        now,
        ref end,
        ..
    } = *current;
    let input = matches!(
        why,
        Why::Input {
            previous_agents: false,
            ..
        }
    );
    if input && let Some(before) = previous {
        activation_hold::on_activated(pid, end.generation, before);
    }
    let to = match why {
        Why::Launch => decide(pid, previous, since),
        Why::Panel => decide_panel(pid, previous, since, now),
        Why::Input {
            previous_agents, ..
        } => decide_input(pid, previous, *previous_agents, since, now),
    };
    if let Some(to) = to {
        match why {
            Why::Launch => tracing::info!(
                "launch: pid {pid} made itself the front app during its launch; giving the front back to pid {to}"
            ),
            Why::Panel => tracing::info!(
                "launch: system panel pid {pid} came to the front after an agent's action; giving the front back to pid {to}"
            ),
            Why::Input { .. } => tracing::info!(
                "launch: pid {pid} made itself the front app {} ms after an agent's input to it; giving the front back to pid {to}, {} ms after it came",
                now.duration_since(since).as_millis(),
                now.elapsed().as_millis()
            ),
        }
        let end = if give_back_for(pid, to, since, end.generation) {
            GiveBackEnd::Returned
        } else {
            GiveBackEnd::Stopped {
                user: super::catch::user_brought_forward(pid, since),
            }
        };
        if input {
            TAKEN.lock().end(pid, Instant::now());
        }
        end
    } else {
        if input {
            TAKEN.lock().cancel(pid, since);
        }
        GiveBackEnd::Kept
    }
}

/// What made an app's activation Agent Screen's to undo.
enum Why {
    /// A launch of the running app (`guard`).
    Launch,
    /// A system panel right after an agent's action.
    Panel,
    /// The agent's input to the app just before (`note_input`), the app
    /// before it being an agent's app or not.
    Input {
        previous_agents: bool,
        /// Taken into `GIVING` when the give-back starts.
        kept: Option<Kept>,
    },
}

/// The agent's key, click or element action is about to reach `pid`: an
/// activation of `pid` in the next `INPUT_AFTER` may be that input's doing.
/// Lists the windows there are first when the last list is `INPUT_AFTER`
/// old, so a window the input opens shows as new. The list asks
/// WindowServer: call it off the main thread.
pub(crate) fn note_input(pid: i32, press: bool) {
    super::viewer_input::portal_focus::revoke_activation(Some(pid));
    let now = Instant::now();
    // Not under the lock: WindowServer can be slow, and the main thread
    // reads `INPUTS` on every activation.
    let needs = INPUTS.lock().needs_list(pid, now);
    let list = needs.then(|| Arc::new(super::cg::all_ids()));
    INPUTS.lock().note(pid, now, list);
    if press && GUARDS.lock().since(pid, now).is_none() && objc2::MainThreadMarker::new().is_none()
    {
        let generation = ArmGen(ARM_GEN.fetch_add(1, Ordering::Relaxed));
        let existed = super::cg::window_ids_of(pid);
        if let Some(watch) = activation_hold::snapshot(pid, generation, existed)
            && GUARDS.lock().since(pid, Instant::now()).is_none()
        {
            record_arm(pid, generation, now, activation_hold::arm(watch));
        }
    }
}

fn record_arm(pid: i32, generation: ArmGen, now: Instant, armed: bool) {
    if !armed {
        return;
    }
    let mut history = ARM_HISTORY.lock();
    history.retain(|&(_, _, at)| at + input_front::INPUT_KEPT >= now);
    let index = history.partition_point(|&(_, g, at)| (at, g) <= (now, generation));
    history.insert(index, (pid, generation, now));
    if history.len() > 128 {
        history.pop_front();
    }
}

/// The agent's input an activation of `pid` at `at` may be the doing of,
/// with the windows there were before it (`input_front::Inputs::before`).
fn last_input(pid: i32, at: Instant) -> Option<(Instant, Arc<HashSet<u32>>)> {
    INPUTS.lock().before(pid, at)
}

/// The app a key of the user's that went to `pid` at `at` was meant for,
/// when `pid` held the front then by an agent's doing
/// (`input_front::Taken::meant`).
pub(crate) fn meant(pid: i32, at: Instant) -> Option<i32> {
    TAKEN.lock().meant(pid, at)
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
        tracing::info!(
            "launch: pid {pid} came to the front after an agent's input, over pid {previous:?}, an agent's app too; no give-back"
        );
        return None;
    }
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let ours = super::ime::holding(pid)
        || super::real_input::holding(pid)
        || super::catch::ours_lately(pid);
    let user_chose = super::catch::user_brought_forward(pid, input_at);
    if user_chose {
        tracing::info!("launch: the user brought pid {pid} forward; it stays in front");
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
/// `FOCUS_SETTLES` after `activated_at`, and while a focused-window read
/// is still under way, up to `FOCUS_ANSWER_LATE` longer for its answer.
/// The app's focused window is read on a thread of its own: an app busy
/// opening a window answers up to the 1 s Accessibility timeout late, and
/// WindowServer's list of its windows doesn't wait for it
/// (`input_front::settled`). Blocking.
fn input_window(pid: i32, activated_at: Instant) -> bool {
    let Some((_, existed)) = last_input(pid, activated_at) else {
        return false;
    };
    let answers = focus_answers(pid, activated_at + FOCUS_SETTLES);
    let mut focused = None;
    // The reader drops its end once its last read returned.
    let mut pending = true;
    loop {
        loop {
            match answers.try_recv() {
                Ok(id) => focused = Some(id),
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    pending = false;
                    break;
                }
            }
        }
        let windows: Vec<u32> = super::cg::on_screen_windows()
            .into_iter()
            .filter(|w| w.target.pid == pid && w.layer == 0)
            .map(|w| w.target.window_id)
            .collect();
        match input_front::settled(
            focused,
            pending,
            &windows,
            |w| existed.contains(&w),
            super::input::on_agent_display,
            activated_at.elapsed(),
        ) {
            Some(true) => {
                tracing::debug!(
                    "launch: pid {pid}'s windows {windows:?}, focused {focused:?}, show the agent's input brought it, {} ms after it came to the front",
                    activated_at.elapsed().as_millis()
                );
                return true;
            }
            Some(false) => {
                tracing::info!(
                    "launch: pid {pid} came to the front after an agent's input with windows {windows:?}, focused {focused:?} (read pending: {pending}), all there before and off the Agent Displays; it stays in front"
                );
                return false;
            }
            None => std::thread::sleep(std::time::Duration::from_millis(25)),
        }
    }
}

/// App `pid`'s focused window, read at least once and then again and again
/// until `until`, each answer sent as it comes
/// (`input_front::read_focus_again`). The reader stops at `until` or once
/// nobody listens.
fn focus_answers(pid: i32, until: Instant) -> std::sync::mpsc::Receiver<u32> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut reads = 0;
        while input_front::read_focus_again(reads, Instant::now(), until) {
            reads += 1;
            let asked = Instant::now();
            let id = super::ax::focused_window_id(pid);
            let took = asked.elapsed().as_millis();
            if took >= 200 {
                tracing::debug!(
                    "launch: pid {pid} named its focused window {id:?} after {took} ms"
                );
            }
            if id.is_some_and(|id| tx.send(id).is_err()) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    });
    rx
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
    let ours = super::real_input::holding(pid);
    let user_at = super::catch::last_focus_press();
    let to = launch_front::panel_give_back_to(previous, pid, own, agent_at, user_at, ours, now);
    if to.is_none() {
        tracing::info!(
            "launch: system panel pid {pid} came to the front within 3 s of the user's click, Tab or Command shortcut; it stays"
        );
    }
    to
}

/// Who gets the front back from `pid` (`launch_front::give_back_to`).
/// Blocking.
fn decide(pid: i32, previous: Option<i32>, since: Instant) -> Option<i32> {
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    let ours = super::ime::holding(pid) || super::real_input::holding(pid);
    let user_chose = super::catch::user_brought_forward(pid, since);
    if user_chose {
        tracing::info!("launch: the user brought pid {pid} forward; it stays in front");
    }
    launch_front::give_back_to(previous, pid, own, true, ours, user_chose)
}

/// Give the front back from `pid` to `to`, with `to`'s focused window key,
/// unless the user brings `pid` forward or another app comes to the front
/// meanwhile, and say whether `to` is in front. The app is asked first
/// (`app::ask_front_if`); after `ACTIVATE_AFTER` without it,
/// `NSRunningApplication` too.
/// Once `to` is in front, its window is made key as a click would make it.
/// Blocking, up to `GIVE_BACK`.
pub(crate) fn give_back(pid: i32, to: i32, since: Instant) -> bool {
    give_back_for(pid, to, since, ArmGen(0))
}

fn give_back_for(pid: i32, to: i32, since: Instant, generation: ArmGen) -> bool {
    let asked = Instant::now();
    let stop = move || {
        super::catch::user_brought_forward(pid, since)
            || activation_hold::user_switched(pid, generation)
    };
    let window = super::ax::focused_window_id(to);
    // On its own thread: the write can wait on the app's turn or its answer
    // for longer than the give-back may take. A request still waiting for
    // the turn as this returns, which drops `giving`, isn't sent.
    let giving = Arc::new(());
    let given = Arc::downgrade(&giving);
    std::thread::spawn(move || {
        super::app::ask_front_if(to, || {
            asked.elapsed() < ACTIVATE_AFTER
                && !stop()
                && super::input::server_front() == pid
                && given.strong_count() > 0
        })
    });
    let mut activated = false;
    loop {
        let front = super::input::server_front();
        if front == to {
            // The front alone can leave `to` with no key window, and the
            // user's keys going nowhere (`key_window_after_give_back`).
            let key = window.is_some_and(|w| {
                launch_front::key_window_after_give_back(launch_front::KeyAfterGiveBack {
                    front,
                    to,
                    before: window,
                    now: super::ax::focused_window_id(to),
                    on_agent_display: super::input::on_agent_display(w),
                    app_shim: launch_front::is_browser_app_shim(
                        super::app::executable_name(to).as_deref(),
                        super::app::bundle_id(to).as_deref(),
                    ),
                })
                .is_some_and(|w| !stop() && super::input::make_key_window(to, w))
            });
            tracing::info!(
                "launch: pid {to} is in front again after {} ms, window {window:?} key: {key}",
                asked.elapsed().as_millis()
            );
            return true;
        }
        // The user, or something else, moved the front on: that stands.
        if front != pid && front > 0 {
            tracing::info!("launch: pid {front} came to the front instead of pid {to}; left as is");
            return false;
        }
        if stop() {
            tracing::info!("launch: the user brought pid {pid} forward; it stays in front");
            return false;
        }
        if asked.elapsed() >= GIVE_BACK {
            tracing::warn!(
                "launch: pid {to} didn't come back to the front from pid {pid} (window {window:?})"
            );
            return false;
        }
        if !activated && asked.elapsed() >= ACTIVATE_AFTER {
            activated = true;
            super::app::activate_if(to, || !stop() && super::input::server_front() == pid);
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
}

#[test]
fn duplicate_activations_share_the_end_even_during_early_exit() {
    let mut giving = Giving {
        entries: Vec::new(),
        live_gens: Vec::new(),
    };
    let first = giving.end_handle(-100, ArmGen(1));
    let second = giving.end_handle(-100, ArmGen(1));
    assert!(Arc::ptr_eq(&first, &second));
    drop(first);
    let next = giving.end_handle(-100, ArmGen(2));
    assert!(!Arc::ptr_eq(&second, &next));
    assert!(Arc::ptr_eq(&second, &giving.end_handle(-100, ArmGen(1))));
}

#[test]
fn input_history_distinguishes_activations_inside_input_spacing() {
    let pid = -101;
    let at = Instant::now();
    let later = at + std::time::Duration::from_millis(1);
    record_arm(pid, ArmGen(1), at, true);
    record_arm(pid, ArmGen(2), later, false);
    assert_eq!(latest_gen_at_or_before(pid, later), Some(ArmGen(1)));
    record_arm(pid, ArmGen(2), later, true);
    assert_eq!(latest_gen_at_or_before(pid, at), Some(ArmGen(1)));
    assert_eq!(latest_gen_at_or_before(pid, later), Some(ArmGen(2)));
    ARM_HISTORY.lock().retain(|&(p, _, _)| p != pid);
}

#[test]
fn pending_activation_queues_same_generation_re_activation() {
    let g1 = ArmGen(1);
    let g2 = ArmGen(2);
    assert!(!should_queue_pending((g1, 50), None, (g1, 50)));
    assert!(should_queue_pending((g1, 50), None, (g1, 52)));
    assert!(!should_queue_pending((g1, 50), Some((g1, 52)), (g1, 51)));
    assert!(should_queue_pending((g1, 50), Some((g1, 52)), (g1, 54)));
    assert!(should_queue_pending((g1, 50), Some((g1, 52)), (g2, 50)));
}

#[test]
fn guarded_input_ends_after_the_launch_gives_back_focus() {
    let pid = -102;
    let generation = ArmGen(42);
    let end = {
        let mut giving = GIVING.lock();
        let active_end = giving.end_handle(pid, ArmGen(0));
        giving.entries.push(GivingEntry {
            active_end,
            active_activations: 0,
            pending: None,
            waiting: vec![],
            guarded_ends: vec![],
        });
        giving.end_handle(pid, generation)
    };
    let weak = Arc::downgrade(&end);
    let (kept, _decision) = oneshot::channel();
    wait_for_give_back(pid, kept, Some(generation));
    drop(end);
    let entry = {
        let mut giving = GIVING.lock();
        let index = giving
            .entries
            .iter()
            .position(|e| e.active_end.pid == pid)
            .unwrap();
        giving.entries.swap_remove(index)
    };
    assert!(weak.upgrade().is_some());
    drop(entry);
    assert!(weak.upgrade().is_none());
}
