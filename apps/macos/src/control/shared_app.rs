//! The agent's input for its window of the user's front app (#110). The
//! user works in one window of an app, such as a browser, while the agent
//! works in another of its windows. Posted keys would reach the user's
//! window, and a posted click would make the agent's window key and take
//! the user's typing. So nothing is posted there: text, Return, Escape,
//! Backspace, cmd+a and plain left clicks go through accessibility, to the
//! element the agent's last click picked, Tab and shift+Tab set focus on
//! the page's next or previous element, and everything else fails and
//! names the window that holds focus. The rules are in
//! `agent_screen_model::shared_app`.

use super::off;
use super::server::ControlError;
use crate::core::Core;
use crate::keychord::KeyChord;
use crate::mac::shared_app::{self as beside, Hit, Selection, WriteError};
use crate::mac::{ax, windows};
use crate::model::{DisplayId, DisplayKind, WindowTarget};
use agent_screen_model::shared_app::{
    ClickRoute, Effect, Focused, Front, KeyRoute, TextRoute, Watch, click_route, effect, key_route,
    press_goes_in, text_route,
};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The agent's window, in an app that is the user's front app with
/// another window focused.
#[derive(Clone, Copy, Debug)]
pub struct Beside {
    pub target: WindowTarget,
    /// The window that has focus, the user's.
    pub focused: u32,
}

/// The state of `target`'s app, and its focused window when it is the
/// front app.
pub async fn front(target: WindowTarget, cx: &AsyncApp) -> (Front, Option<u32>) {
    let pid = target.pid;
    if crate::mac::input::front() != Some(pid) {
        return (Front::No, None);
    }
    let window = target.window_id;
    let focused = match beside::focus_forced_unknown() {
        true => None,
        false => {
            off(cx, move || {
                ax::focused_window_id(pid).map(|focused| Focused {
                    window: focused,
                    on_target_display: focused != window && beside::on_display_of(window, focused),
                    user_window: beside::user_window(pid),
                })
            })
            .await
        }
    };
    (Front::of(true, focused, window), focused.map(|f| f.window))
}

/// Test hook (`debugFocusUnknown`): the front app's focused window reads
/// as unknown, as when the app doesn't answer in time.
pub fn force_focus_unknown(on: bool) {
    beside::force_focus_unknown(on);
}

/// The app's name and both windows' titles, for messages.
struct Names {
    app: String,
    user: String,
    agent: String,
}

fn names(b: Beside) -> Names {
    let user = windows::find(b.focused);
    let agent = windows::find(b.target.window_id);
    let app = agent
        .as_ref()
        .or(user.as_ref())
        .map_or_else(|| "The app".into(), |w| w.app.clone());
    Names {
        app,
        user: title(user, b.focused),
        agent: title(agent, b.target.window_id),
    }
}

/// A window's title in quotes, or its number when it has none.
fn title(w: Option<windows::Window>, id: u32) -> String {
    w.map(|w| w.title)
        .filter(|t| !t.is_empty())
        .map_or_else(|| format!("window {id}"), |t| format!("\"{t}\""))
}

fn title_of(id: u32) -> String {
    title(windows::find(id), id)
}

/// An action refused only because the user's window of `target`'s app
/// has focus, before anything was sent: the caller queues it to run once
/// that app is no longer in front (`super::front_queue`). `why` says what
/// blocked it; the error carries the app for the queue.
fn blocked(target: WindowTarget, why: String) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    ControlError {
        blocked: Some((target.pid, app)),
        ..ControlError::front_blocked(why)
    }
}

const ROUTES: &str = "Beside the user's window, type puts text into the field your last click picked, through accessibility; Return confirms or presses what your last click picked, Escape cancels it, BackSpace and cmd+a edit the picked field, and Tab and shift+Tab move focus to the next or previous element of your page and pick it. Other keys have no route there that can't reach the user's window: use act_on_element, or wait until the user switches to another app. Agent Screen won't switch it for them.";

/// Keys that can't go in beside the user's window.
pub fn refusal(b: Beside, what: &str) -> ControlError {
    let n = names(b);
    blocked(
        b.target,
        format!(
            "{app} is the user's front app with their window {user} focused, not your window {agent}. Keys posted to {app} reach {user}, so {what} was not sent, and nothing reached either window. {ROUTES}",
            app = n.app,
            user = n.user,
            agent = n.agent,
        ),
    )
}

/// Keys when accessibility didn't say which window has focus.
pub fn unknown_focus(target: WindowTarget, app: &str) -> ControlError {
    blocked(
        target,
        format!(
            "{app} is the foreground app, but Accessibility could not verify its focused window, so posted keys could reach the user's window. User idleness does not make this routing safe. The pending keys were refused. Use act_on_element set_value or a supported press action, or wait until the user switches to another app before retrying. Agent Screen will not switch it for them."
        ),
    )
}

/// What the agent's last click on each display picked.
struct Picked {
    window: WindowTarget,
    point: (f64, f64),
    /// The element, when the click went through accessibility; else it is
    /// found at `point` when needed.
    element: Option<ax::Element>,
    /// What the agent's last edit there left.
    selection: Option<Selection>,
}

thread_local! {
    static PICKED: RefCell<HashMap<DisplayId, Picked>> = RefCell::new(HashMap::new());
}

/// A click posted at `point` in `window`: what keys beside the user's
/// window would go to later.
pub fn note_click(id: DisplayId, window: WindowTarget, point: (f64, f64)) {
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window,
                point,
                element: None,
                selection: None,
            },
        )
    });
}

/// Posted keys may have moved focus away from what the last click picked,
/// as Tab does.
pub fn forget(id: DisplayId) {
    PICKED.with(|p| p.borrow_mut().remove(&id));
}

/// What the last click picked in a window, to take off the main thread.
struct Pick {
    /// The element, or None to find it at `point`.
    element: Option<ax::Sendable>,
    point: (f64, f64),
    selection: Option<Selection>,
}

/// What the last click picked in `target`'s window, and the agent's last
/// edit there.
fn picked(id: DisplayId, target: WindowTarget) -> Option<Pick> {
    PICKED.with(|p| {
        let p = p.borrow();
        let picked = p.get(&id).filter(|p| p.window == target)?;
        Some(Pick {
            element: picked.element.clone().map(ax::Sendable),
            point: picked.point,
            selection: picked.selection.clone(),
        })
    })
}

fn keep_selection(id: DisplayId, element: &ax::Sendable, selection: Selection) {
    PICKED.with(|p| {
        if let Some(picked) = p.borrow_mut().get_mut(&id) {
            picked.element = Some(element.get().clone());
            picked.selection = Some(selection);
        }
    });
}

fn nothing_picked(n: &Names) -> String {
    format!(
        "you haven't clicked anything in your window {} since your last keys, so nothing is picked for them",
        n.agent
    )
}

/// The picked element, found off the main thread.
async fn resolve(
    id: DisplayId,
    b: Beside,
    cx: &AsyncApp,
) -> Result<(ax::Sendable, Option<Selection>), String> {
    let Some(Pick {
        element,
        point,
        selection,
    }) = picked(id, b.target)
    else {
        return Err(nothing_picked(&names(b)));
    };
    let target = b.target;
    let element = off(cx, move || {
        element.or_else(|| match beside::hit(target, point) {
            Hit::Text(e) | Hit::Press(e) | Hit::Menu(e) => Some(ax::Sendable(e)),
            Hit::Nothing(..) | Hit::Unknown => None,
        })
    })
    .await;
    match element {
        Some(e) => Ok((e, selection)),
        None => Err(format!(
            "what your last click hit in your window {} is no field or control accessibility can reach",
            names(b).agent
        )),
    }
}

/// What happened to the front app's keyboard focus after an accessibility action.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusStatus {
    /// The user's current window kept focus.
    Kept,
    /// Focus moved to another of the user's windows on their screen (carrying
    /// its window ID so later checks target that window instead of the old one).
    UserSwitched(u32),
    /// Focus moved to the agent's window, its sheet/host, another Agent
    /// Display window, or an agent-triggered / modal dialog or sheet.
    Stolen(u32),
    /// Accessibility could not verify which window owns focus now.
    Unknown,
}

/// Where a focused window sits when deciding whether focus was stolen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WindowPlacement {
    /// Bounds intersect an Agent Display.
    AgentDisplay,
    /// Confirmed on a User Display (not an Agent Display), and whether AX
    /// confirmed it is a standard user document window (`Some(true)`),
    /// confirmed non-standard (`Some(false)`, e.g. dialog/sheet), or failed
    /// to read AX metadata (`None`).
    UserDisplay { standard: Option<bool> },
    /// Unlisted or bounds unavailable (e.g. sheet/modal/remote panel).
    Unlisted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FocusedSample {
    window: Option<u32>,
    /// User pressed a key or clicked between capture and the start of this read.
    acted_before: bool,
    /// User pressed a key or clicked WHILE this focus read was running.
    acted_during_read: bool,
    /// User pressed a key or clicked between the start of the previous focus
    /// read (e.g. during `window_placement` or `make_main_if` wait) and the
    /// start of this read.
    acted_since_prev: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FocusOutcome {
    Stolen {
        took: u32,
        restored: bool,
        user_window: u32,
    },
    Unknown {
        user_window: u32,
    },
}

/// Whether the user pressed a key or mouse button since `since` (ignoring pure
/// pointer moves, which never open a new window).
fn user_key_or_click_since(since: Instant) -> bool {
    use objc2_core_graphics::{CGEventSource, CGEventSourceStateID, CGEventType};
    [
        CGEventType::KeyDown,
        CGEventType::LeftMouseDown,
        CGEventType::RightMouseDown,
        CGEventType::OtherMouseDown,
    ]
    .into_iter()
    .any(|kind| {
        let age = CGEventSource::seconds_since_last_event_type(
            CGEventSourceStateID::HIDSystemState,
            kind,
        );
        // Compute `since.elapsed()` AFTER querying Core Graphics so the elapsed
        // bound is >= the instant `age` was measured and never misses a key or
        // click that landed at or after `since`.
        age <= since.elapsed().as_secs_f64()
    })
}

/// Advance the per-guard focus-read baseline only when neither the gap since
/// the previous baseline nor the focus read itself observed user key/click
/// activity. Otherwise keep the earlier baseline so a pending user window
/// switch that had not settled yet during a `Kept` check is never discarded
/// before a subsequent write or check.
fn advance_last_read_started(
    last_read_started: &mut Instant,
    read_started: Instant,
    acted_since_prev: bool,
    acted_during_read: bool,
) {
    if !acted_since_prev && !acted_during_read {
        *last_read_started = read_started;
    }
}

/// Snapshot captured before an accessibility action on a shared front app so
/// post-action focus checks can distinguish a real switch to a user window
/// from focus theft to an agent window, sheet, or newly opened dialog.
#[derive(Clone, Debug)]
struct FocusGuard {
    beside: Beside,
    /// The user's current window, updated if the user switches from A to B so
    /// a post-watch check restores B instead of A.
    current_user_window: std::sync::Arc<std::sync::atomic::AtomicU32>,
    agent_host: Option<u32>,
    user_windows_before: Vec<u32>,
    /// Capture timestamp before `windows_of` and live focus read. Immutable for
    /// the guard's lifetime so a brand-new standard window on the user's display
    /// or any later focus theft after user input since capture is never
    /// misclassified into raising a stale window over an in-flight user switch.
    activity_since: Instant,
    /// Start timestamp of the most recent calm focus read on this guard
    /// (initialized from capture and never advanced past observed user input)
    /// so user input during an AX write, readback poll, or watch interval stays
    /// visible to subsequent checks.
    last_read_started: std::sync::Arc<std::sync::Mutex<Instant>>,
    /// True if user key/click input arrived during capture's live-focus read
    /// (even after one re-read), so `current_user_window` may be stale and
    /// restoration must refuse (`Unknown`) rather than raising an abandoned window.
    capture_ambiguous: bool,
    /// Newly opened agent/stolen windows persisted across immediate and
    /// post-watch checks on this guard.
    known_stolen_new: std::sync::Arc<std::sync::Mutex<Vec<u32>>>,
    /// New windows first observed overlapping user input, persisted across
    /// immediate and post-watch checks (and guard refreshes) so a later calm
    /// check never loses overlap history and adopts an ambiguous window.
    known_ambiguous_new: std::sync::Arc<std::sync::Mutex<Vec<u32>>>,
}

/// Resolve the pre-write user window and ambiguity flag from a live focus read
/// (and optional retry when user input landed during the first walk).
///
/// Never clears ambiguity when a retry fails to resolve a live user window,
/// and never treats an unreadable live focus read as a fresh confirmation of
/// `fallback`.
fn resolve_capture_live(
    first: (Option<u32>, bool),
    retry: Option<(Option<u32>, bool)>,
    fallback: u32,
) -> (u32, bool) {
    if first.1 {
        match retry {
            Some((Some(w), false)) => (w, false),
            Some((Some(w), true)) => (w, true),
            Some((None, _)) | None => (fallback, true),
        }
    } else {
        match first.0 {
            Some(w) => (w, false),
            None => (fallback, true),
        }
    }
}

impl FocusGuard {
    /// Ensure a guard has been captured for this action before its first AX
    /// write. Subsequent writes in the same action (such as the trailing
    /// `AXSelectedTextRange` caret write after `AXValue` in Insert/Backspace)
    /// KEEP the existing guard intact so the action's `activity_since`
    /// baseline, `user_windows_before` snapshot, `last_read_started`,
    /// `current_user_window`, and theft/ambiguity history are never discarded
    /// or polluted by a delayed window that appeared between writes.
    fn refresh(slot: &mut Option<Self>, b: Beside) {
        if slot.is_none() {
            *slot = Some(Self::capture(b));
        }
    }

    fn capture(b: Beside) -> Self {
        let agent_host = ax::host_window_id(b.target);
        // Record `captured_at` BEFORE reading `windows_of` and live focus so
        // any Cmd+N opened during capture is either adopted as `live_user` or
        // falls after `captured_at` (never misclassified as an idle theft).
        let captured_at = Instant::now();
        // Snapshot ALL existing windows of `pid` (including Dock-minimized,
        // other-Space, small, and non-layer-0 utility windows via
        // `cg::windows_of`), excluding only the agent's window, its host, and
        // windows currently on an Agent Display.
        let mut user_windows_before: Vec<u32> = crate::mac::cg::windows_of(b.target.pid)
            .into_iter()
            .filter(|w| {
                w.target.window_id != b.target.window_id
                    && agent_host != Some(w.target.window_id)
                    && !crate::mac::input::on_agent_display_at(w.bounds)
            })
            .map(|w| w.target.window_id)
            .collect();
        // Refresh the user's live focused window right before the AX action
        // (after App Turn acquisition and all pre-action reads). Re-read once
        // if user input landed during the AX parent walk so a switch A -> B
        // during capture is adopted rather than keeping stale A.
        let is_user_window = |w: u32| {
            w != b.target.window_id
                && agent_host != Some(w)
                && (user_windows_before.contains(&w)
                    || (!crate::mac::input::on_agent_display(w)
                        && crate::mac::cg::window_bounds(w)
                            .is_some_and(|bounds| !crate::mac::input::on_agent_display_at(bounds))))
        };
        let read_live = || {
            let read_started = Instant::now();
            let focused =
                ax::strict_focused_window_or_sheet_id(b.target.pid).filter(|&w| is_user_window(w));
            let acted = user_key_or_click_since(read_started);
            (focused, acted, read_started)
        };
        let (first_win, first_acted, _first_started) = read_live();
        let retry_full = first_acted.then(read_live);
        let retry = retry_full.map(|(w, a, _)| (w, a));
        let (live_user, capture_ambiguous) =
            resolve_capture_live((first_win, first_acted), retry, b.focused);
        if live_user != b.target.window_id
            && agent_host != Some(live_user)
            && !user_windows_before.contains(&live_user)
        {
            user_windows_before.push(live_user);
        }
        Self {
            beside: Beside {
                focused: live_user,
                ..b
            },
            current_user_window: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(live_user)),
            agent_host,
            user_windows_before,
            activity_since: captured_at,
            last_read_started: std::sync::Arc::new(std::sync::Mutex::new(captured_at)),
            capture_ambiguous,
            known_stolen_new: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            known_ambiguous_new: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
        }
    }

    fn check_sync(
        &self,
        what: &str,
        stopped: &dyn Fn() -> bool,
        stopped_err: &dyn Fn() -> ControlError,
    ) -> Result<(), ControlError> {
        if stopped() {
            return Err(stopped_err());
        }
        let pid = self.beside.target.pid;
        if crate::mac::input::front() != Some(pid) {
            return Ok(());
        }
        let current_user = self
            .current_user_window
            .load(std::sync::atomic::Ordering::Relaxed);
        let activity_since = self.activity_since;
        let mut known_stolen = self
            .known_stolen_new
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let mut known_ambiguous = self
            .known_ambiguous_new
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let last_read_started = self.last_read_started.clone();
        let outcome = check_and_restore_with_history(
            current_user,
            self.beside.target.window_id,
            self.agent_host,
            &self.user_windows_before,
            self.capture_ambiguous,
            &mut known_stolen,
            &mut known_ambiguous,
            || {
                // Capture `read_started` BEFORE querying `acted_since_prev` so
                // the `[prev, ...]` and `[read_started, ...]` intervals overlap
                // with zero gap, and only advance `last_read_started` when no
                // user input was observed in `[prev, end_of_read]`.
                let read_started = Instant::now();
                let prev = *last_read_started.lock().unwrap_or_else(|e| e.into_inner());
                let acted_before = user_key_or_click_since(activity_since);
                let acted_since_prev = user_key_or_click_since(prev);
                let window = ax::strict_focused_window_or_sheet_id(pid);
                let acted_during_read = user_key_or_click_since(read_started);
                {
                    let mut slot = last_read_started.lock().unwrap_or_else(|e| e.into_inner());
                    advance_last_read_started(
                        &mut slot,
                        read_started,
                        acted_since_prev,
                        acted_during_read,
                    );
                }
                FocusedSample {
                    window,
                    acted_before,
                    acted_during_read,
                    acted_since_prev,
                }
            },
            |w| {
                if crate::mac::input::on_agent_display(w) {
                    return WindowPlacement::AgentDisplay;
                }
                match crate::mac::cg::window_bounds(w) {
                    Some(bounds) if crate::mac::input::on_agent_display_at(bounds) => {
                        WindowPlacement::AgentDisplay
                    }
                    Some(_) => WindowPlacement::UserDisplay {
                        standard: ax::window_is_standard(WindowTarget { pid, window_id: w }),
                    },
                    None => WindowPlacement::Unlisted,
                }
            },
            |target_user, allowed| {
                if stopped() {
                    return;
                }
                let _ = ax::make_main_if(
                    WindowTarget {
                        pid,
                        window_id: target_user,
                    },
                    || !stopped() && allowed() && !stopped(),
                );
            },
            |target_user| {
                let start = Instant::now();
                loop {
                    if stopped() {
                        return false;
                    }
                    if ax::strict_focused_window_or_sheet_id(pid) == Some(target_user) {
                        return true;
                    }
                    if start.elapsed() >= Duration::from_millis(100) {
                        return false;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            },
        );
        if stopped() {
            return Err(stopped_err());
        }
        {
            let mut stolen = self
                .known_stolen_new
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for w in known_stolen {
                if !stolen.contains(&w) {
                    stolen.push(w);
                }
            }
            let mut ambiguous = self
                .known_ambiguous_new
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            for w in known_ambiguous {
                if !ambiguous.contains(&w) {
                    ambiguous.push(w);
                }
            }
        }
        match outcome {
            Ok(Some(new_user_window)) => {
                self.current_user_window
                    .store(new_user_window, std::sync::atomic::Ordering::Relaxed);
                return Ok(());
            }
            Ok(None) => return Ok(()),
            Err(FocusOutcome::Stolen { user_window, .. })
            | Err(FocusOutcome::Unknown { user_window }) => {
                self.current_user_window
                    .store(user_window, std::sync::atomic::Ordering::Relaxed);
            }
        }
        let Err(outcome) = outcome else {
            return Ok(());
        };
        let reported_user = match outcome {
            FocusOutcome::Stolen { user_window, .. } | FocusOutcome::Unknown { user_window } => {
                user_window
            }
        };
        let current_beside = Beside {
            focused: reported_user,
            ..self.beside
        };
        let n = names(current_beside);
        match outcome {
            FocusOutcome::Stolen { took, restored, .. } => {
                let took_name = match took == self.beside.target.window_id {
                    true => format!("your window {}", n.agent),
                    false => format!("its window {}", title_of(took)),
                };
                log::warn!(
                    "shared app: {what} moved {}'s focus to window {took}, restored: {restored}",
                    n.app
                );
                Err(ControlError::failed(focus_stolen_message(
                    what, &n.app, &n.user, &took_name, restored,
                )))
            }
            FocusOutcome::Unknown { .. } => {
                log::warn!(
                    "shared app: {what} finished in {} but Accessibility could not verify focused window",
                    n.app
                );
                Err(ControlError::failed(focus_unknown_message(
                    what, &n.app, &n.user,
                )))
            }
        }
    }
}

/// User key/click activity observed around a focus read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UserActivity {
    /// No user key or click before or during `read_focused()`.
    IdleThroughout,
    /// User already pressed a key or clicked before `read_focused()` started.
    ActedBefore,
    /// User pressed a key or clicked while `read_focused()` was running: for a
    /// brand-new standard window on the user's display this is ambiguous
    /// between typing into an agent-opened window and pressing Cmd+N, so treat
    /// it as `Unknown` rather than raising stale focus or hiding theft.
    ActedDuringRead,
}

/// Classify `now_focused` against the pre-action snapshot and window placement.
fn classify_focus(
    user_focused: u32,
    agent_target: u32,
    agent_host: Option<u32>,
    now_focused: Option<u32>,
    now_in_user_windows_before: bool,
    placement: WindowPlacement,
    user_activity: UserActivity,
) -> FocusStatus {
    let Some(now) = now_focused else {
        return FocusStatus::Unknown;
    };
    if now == user_focused {
        return FocusStatus::Kept;
    }
    if now == agent_target || agent_host == Some(now) {
        return FocusStatus::Stolen(now);
    }
    match placement {
        WindowPlacement::AgentDisplay => FocusStatus::Stolen(now),
        WindowPlacement::UserDisplay { standard } => {
            if now_in_user_windows_before {
                match user_activity {
                    UserActivity::ActedDuringRead => FocusStatus::Unknown,
                    UserActivity::IdleThroughout | UserActivity::ActedBefore => {
                        FocusStatus::UserSwitched(now)
                    }
                }
            } else {
                // Any brand-new standard (or unknown-subrole) window on the
                // user's display after user input since capture is strictly
                // ambiguous between a user's `Cmd+N` and an agent-opened
                // window coinciding with earlier user input (e.g. typing or
                // clicking another window): `CGEventSourceSecondsSinceLastEventType`
                // cannot tell which key/click happened or whether it opened the
                // window. Returning `Unknown` neither silently adopts an
                // agent-opened window as `UserSwitched` nor raises an older
                // window over the user's `Cmd+N` window.
                match (standard, user_activity) {
                    (Some(false), _) => FocusStatus::Stolen(now),
                    (Some(true) | None, UserActivity::IdleThroughout) => FocusStatus::Stolen(now),
                    (
                        Some(true) | None,
                        UserActivity::ActedBefore | UserActivity::ActedDuringRead,
                    ) => FocusStatus::Unknown,
                }
            }
        }
        WindowPlacement::Unlisted => {
            if now_in_user_windows_before {
                match user_activity {
                    UserActivity::ActedDuringRead => FocusStatus::Unknown,
                    UserActivity::IdleThroughout | UserActivity::ActedBefore => {
                        FocusStatus::UserSwitched(now)
                    }
                }
            } else {
                match user_activity {
                    UserActivity::IdleThroughout => FocusStatus::Stolen(now),
                    UserActivity::ActedBefore | UserActivity::ActedDuringRead => {
                        FocusStatus::Unknown
                    }
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedFocus {
    status: FocusStatus,
    /// Latest user window if the user switched from the previous window before
    /// a subsequent theft happened during placement lookup.
    switched_user_window: Option<u32>,
    /// True when a read-time user input overlapped reading a user window and
    /// no subsequent calm read confirmed which user window settled before a
    /// theft, so neither the old nor the overlapping window may be raised.
    ambiguous_switch: bool,
}

/// Inspect focus, re-check inside `make_main_if` (AFTER host window resolution
/// and App Turn wait), re-read focus after EVERY slow placement lookup or
/// read-time user input (including on the known-agent branch so a user switch
/// during the AX parent walk never raises a stale window), persist all
/// discovered thefts across passes, and retarget restoration if the user
/// switched windows before a second theft so an abandoned window is never
/// raised.
///
/// Returns `Ok(Some(new_user_window))` when the user switched to another of
/// their own windows so the caller updates its restoration target for any
/// subsequent post-watch check.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn check_and_restore_with(
    user_focused: u32,
    agent_target: u32,
    agent_host: Option<u32>,
    user_windows_before: &[u32],
    capture_ambiguous: bool,
    sample_focus: impl FnMut() -> FocusedSample,
    window_placement: impl FnMut(u32) -> WindowPlacement,
    make_main_if: impl FnMut(u32, &mut dyn FnMut() -> bool),
    confirm_restored: impl FnMut(u32) -> bool,
) -> Result<Option<u32>, FocusOutcome> {
    let mut known_stolen_new = Vec::new();
    let mut known_ambiguous_new = Vec::new();
    check_and_restore_with_history(
        user_focused,
        agent_target,
        agent_host,
        user_windows_before,
        capture_ambiguous,
        &mut known_stolen_new,
        &mut known_ambiguous_new,
        sample_focus,
        window_placement,
        make_main_if,
        confirm_restored,
    )
}

#[allow(clippy::too_many_arguments)]
fn check_and_restore_with_history(
    user_focused: u32,
    agent_target: u32,
    agent_host: Option<u32>,
    user_windows_before: &[u32],
    capture_ambiguous: bool,
    known_stolen_new: &mut Vec<u32>,
    known_ambiguous_new: &mut Vec<u32>,
    mut sample_focus: impl FnMut() -> FocusedSample,
    mut window_placement: impl FnMut(u32) -> WindowPlacement,
    mut make_main_if: impl FnMut(u32, &mut dyn FnMut() -> bool),
    mut confirm_restored: impl FnMut(u32) -> bool,
) -> Result<Option<u32>, FocusOutcome> {
    let resolve_focus = |active_user_init: u32,
                         known_stolen: &mut Vec<u32>,
                         known_ambiguous_new: &mut Vec<u32>,
                         sample_focus: &mut dyn FnMut() -> FocusedSample,
                         placement_fn: &mut dyn FnMut(u32) -> WindowPlacement|
     -> ResolvedFocus {
        let mut active_user = active_user_init;
        let mut switched: Option<u32> = None;
        let mut ambiguous_switch = false;
        let mut sample = sample_focus();
        for _ in 0..2 {
            match sample.window {
                None => {
                    return ResolvedFocus {
                        status: FocusStatus::Unknown,
                        switched_user_window: switched,
                        ambiguous_switch,
                    };
                }
                Some(w) if w == active_user => {
                    if sample.acted_during_read {
                        // A read starting on `active_user` can overlap a user
                        // switch to B and an async theft before the next read:
                        // mark ambiguous and re-sample so a subsequent agent
                        // sample never raises stale `active_user` over B.
                        ambiguous_switch = true;
                        sample = sample_focus();
                        continue;
                    }
                    return ResolvedFocus {
                        status: FocusStatus::Kept,
                        switched_user_window: switched,
                        ambiguous_switch: false,
                    };
                }
                Some(w)
                    if w == agent_target || agent_host == Some(w) || known_stolen.contains(&w) =>
                {
                    if sample.acted_during_read {
                        // A user key/click landed while `read_focused()` was
                        // walking AX parents: focus may have switched to a user
                        // window before the read returned, so mark ambiguous
                        // and re-sample before authorizing a restoration write.
                        ambiguous_switch = true;
                        sample = sample_focus();
                        continue;
                    }
                    return ResolvedFocus {
                        status: FocusStatus::Stolen(w),
                        switched_user_window: switched,
                        ambiguous_switch: ambiguous_switch
                            || sample.acted_before
                            || sample.acted_since_prev,
                    };
                }
                Some(w) if known_ambiguous_new.contains(&w) => {
                    // A new window previously observed overlapping user input
                    // never loses its ambiguity history across later checks:
                    // we cannot tell whether the agent or the user opened it.
                    return ResolvedFocus {
                        status: FocusStatus::Unknown,
                        switched_user_window: switched,
                        ambiguous_switch: true,
                    };
                }
                Some(w) => {
                    let in_before = user_windows_before.contains(&w);
                    let placement = placement_fn(w);
                    let activity = if sample.acted_during_read {
                        UserActivity::ActedDuringRead
                    } else if sample.acted_before {
                        UserActivity::ActedBefore
                    } else {
                        UserActivity::IdleThroughout
                    };
                    let looked_up = classify_focus(
                        active_user,
                        agent_target,
                        agent_host,
                        Some(w),
                        in_before,
                        placement,
                        activity,
                    );
                    if !in_before
                        && matches!(looked_up, FocusStatus::Stolen(_))
                        && !known_stolen.contains(&w)
                    {
                        // Persist every newly discovered agent-opened theft so
                        // a second theft or bounce (X -> Y -> X) cannot erase X.
                        known_stolen.push(w);
                    }
                    if !in_before
                        && matches!(looked_up, FocusStatus::Unknown)
                        && !known_ambiguous_new.contains(&w)
                    {
                        known_ambiguous_new.push(w);
                    }
                    if matches!(looked_up, FocusStatus::Unknown)
                        || ((sample.acted_before || sample.acted_since_prev)
                            && !matches!(looked_up, FocusStatus::UserSwitched(_)))
                    {
                        ambiguous_switch = true;
                    }
                    let after = sample_focus();
                    if after.acted_during_read {
                        // User input overlapped the confirmation read (whether
                        // it reported `w` or a different window): never commit
                        // `UserSwitched(w)` or clear ambiguity on an
                        // overlapping confirmation read; re-sample instead.
                        ambiguous_switch = true;
                        sample = after;
                        continue;
                    }
                    let settled_on_w = after.window == Some(w)
                        && !(in_before
                            && matches!(looked_up, FocusStatus::Unknown)
                            && sample.acted_during_read);
                    if settled_on_w {
                        let ambiguous = ambiguous_switch
                            || ((after.acted_before || after.acted_since_prev)
                                && !matches!(looked_up, FocusStatus::UserSwitched(_)));
                        return ResolvedFocus {
                            status: looked_up,
                            switched_user_window: switched,
                            ambiguous_switch: ambiguous
                                && !matches!(looked_up, FocusStatus::UserSwitched(_)),
                        };
                    }
                    if after.acted_since_prev {
                        // User input landed while checking `w`'s placement (or
                        // since the prior read started) and focus has already
                        // left `w`: never commit `w` as `active_user` or clear
                        // ambiguity, or a subsequent theft could raise an
                        // abandoned window.
                        ambiguous_switch = true;
                    } else if let FocusStatus::UserSwitched(new_user) = looked_up {
                        // Focus changed while checking `w`'s placement with no
                        // user input between reads: remember the confirmed
                        // user switch so any subsequent theft restores `w`.
                        active_user = new_user;
                        switched = Some(new_user);
                        ambiguous_switch = false;
                    }
                    sample = after;
                }
            }
        }
        let final_status = match sample.window {
            None => FocusStatus::Unknown,
            Some(w) if w == active_user && !sample.acted_during_read => FocusStatus::Kept,
            Some(w)
                if (w == agent_target || agent_host == Some(w) || known_stolen.contains(&w))
                    && !sample.acted_during_read =>
            {
                FocusStatus::Stolen(w)
            }
            Some(_) => FocusStatus::Unknown,
        };
        ResolvedFocus {
            status: final_status,
            switched_user_window: switched,
            ambiguous_switch: ambiguous_switch
                || ((sample.acted_before || sample.acted_since_prev)
                    && matches!(final_status, FocusStatus::Stolen(_))),
        }
    };

    let mut restore_target = user_focused;
    let initial = resolve_focus(
        restore_target,
        known_stolen_new,
        known_ambiguous_new,
        &mut sample_focus,
        &mut window_placement,
    );
    if let Some(new_user) = initial.switched_user_window {
        restore_target = new_user;
    }
    let mut pending_took = match initial.status {
        FocusStatus::Kept => {
            return Ok((restore_target != user_focused).then_some(restore_target));
        }
        FocusStatus::UserSwitched(new_win) => return Ok(Some(new_win)),
        FocusStatus::Unknown => {
            return Err(FocusOutcome::Unknown {
                user_window: restore_target,
            });
        }
        FocusStatus::Stolen(now) => {
            // If user input raced capture (with no later confirmed user switch)
            // or overlapped a post-write read of a user window, we cannot be
            // sure which user window was active: refuse to raise it (`Unknown`).
            if (capture_ambiguous && initial.switched_user_window.is_none())
                || initial.ambiguous_switch
            {
                return Err(FocusOutcome::Unknown {
                    user_window: restore_target,
                });
            }
            now
        }
    };
    if !user_windows_before.contains(&pending_took) && !known_stolen_new.contains(&pending_took) {
        known_stolen_new.push(pending_took);
    }

    // Up to 2 attempts: if the user switched from A -> B before a second theft
    // occurred inside `make_main_if(A)`, abort A's write and immediately
    // retarget `make_main_if(B)` so A is never raised.
    for attempt in 0..2 {
        let mut resolved: Option<ResolvedFocus> = None;
        let mut retargeted = false;
        let mut allowed = || {
            let res = resolve_focus(
                restore_target,
                known_stolen_new,
                known_ambiguous_new,
                &mut sample_focus,
                &mut window_placement,
            );
            resolved = Some(res);
            if res.ambiguous_switch {
                return false;
            }
            if let Some(new_user) = res.switched_user_window
                && new_user != restore_target
            {
                // User switched windows before the theft: abort raising the old
                // window and retarget to `new_user`.
                retargeted = true;
                return false;
            }
            matches!(res.status, FocusStatus::Stolen(_))
        };
        make_main_if(restore_target, &mut allowed);
        let Some(res) = resolved else {
            let restored = confirm_restored(restore_target);
            return Err(FocusOutcome::Stolen {
                took: pending_took,
                restored,
                user_window: restore_target,
            });
        };
        if let Some(new_user) = res.switched_user_window {
            restore_target = new_user;
        }
        if res.ambiguous_switch && matches!(res.status, FocusStatus::Stolen(_)) {
            return Err(FocusOutcome::Unknown {
                user_window: restore_target,
            });
        }
        match res.status {
            FocusStatus::Kept => {
                return Ok((restore_target != user_focused).then_some(restore_target));
            }
            FocusStatus::UserSwitched(new_win) => return Ok(Some(new_win)),
            FocusStatus::Unknown => {
                return Err(FocusOutcome::Unknown {
                    user_window: restore_target,
                });
            }
            FocusStatus::Stolen(now) => {
                pending_took = now;
                if !user_windows_before.contains(&now) && !known_stolen_new.contains(&now) {
                    known_stolen_new.push(now);
                }
                if retargeted && attempt == 0 {
                    continue;
                }
                let restored = confirm_restored(restore_target);
                return Err(FocusOutcome::Stolen {
                    took: now,
                    restored,
                    user_window: restore_target,
                });
            }
        }
    }
    let restored = confirm_restored(restore_target);
    Err(FocusOutcome::Stolen {
        took: pending_took,
        restored,
        user_window: restore_target,
    })
}

/// What the agent is told when the app moved focus off the user's window.
fn focus_stolen_message(what: &str, app: &str, user: &str, took: &str, restored: bool) -> String {
    let after = match restored {
        true => format!("so Agent Screen gave it back to {user}"),
        false => format!("and Agent Screen could not give focus back to {user}"),
    };
    format!(
        "{what} went in, but {app} then moved its focus from the user's window {user} to {took}, {after}. Take a screenshot before you go on."
    )
}

/// What the agent is told when Accessibility could not verify which window
/// kept focus after an accessibility action.
fn focus_unknown_message(what: &str, app: &str, user: &str) -> String {
    format!(
        "{what} went in, but Accessibility could not verify whether {app} kept focus on the user's window {user}. Take a screenshot before you go on."
    )
}

/// Run `guard.check_sync` in a single worker closure so reading, rechecking,
/// restoring, and verifying focus never race across thread hops. Never
/// restores focus once Takeover has stopped `forwarder`.
async fn check_focus(
    guard: &FocusGuard,
    what: &str,
    forwarder: &crate::mac::input::Forwarder,
    stopped_err: impl Fn() -> ControlError + Send + Sync + 'static,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let guard = guard.clone();
    let what = what.to_string();
    let stop_check = forwarder.clone();
    off(cx, move || {
        guard.check_sync(&what, &|| stop_check.agent_stopped(), &stopped_err)
    })
    .await
}

/// Checks focus right after an accessibility action, before `watch` runs,
/// so the user's typing doesn't land in the agent's window for the length
/// of the watch; checks again after it when it ran, since focus can move
/// while it waits. `None` when there was nothing to watch.
async fn check_around<T, E, Fut>(
    mut check: impl FnMut() -> Fut,
    watch: Option<impl Future<Output = T>>,
) -> Result<Option<T>, E>
where
    Fut: Future<Output = Result<(), E>>,
{
    check().await?;
    let Some(watch) = watch else {
        return Ok(None);
    };
    let seen = watch.await;
    check().await?;
    Ok(Some(seen))
}

/// A click in the agent's window beside the user's. Nothing is posted: a
/// field under the point is picked for `type`, a control pressed.
#[allow(clippy::too_many_arguments)]
pub async fn click(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    b: Beside,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let n = names(b);
    let why = format!(
        "{app} is the user's front app with their window {user} focused, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing",
        app = n.app,
        user = n.user,
        agent = n.agent,
    );
    if click_route(Front::OtherFocused, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            b.target,
            format!(
                "{why}, so nothing was sent. Beside the user's window only a single left click without modifiers works, through accessibility: it presses the control under the point or picks the text field there for type"
            ),
        ));
    }
    press_at(
        core,
        id,
        initial,
        point,
        b.target,
        why,
        Some(b),
        forwarder,
        cx,
    )
    .await
}

/// Why nothing is posted to a window of the user's front app whose
/// focused window accessibility couldn't name.
fn unverified(target: WindowTarget, what: &str) -> String {
    let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
    format!(
        "{app} is the user's front app, and Accessibility could not verify which of its windows has focus, so a posted {what} on your window could make it {app}'s key window and take the user's typing"
    )
}

/// Whether `pid` has a window on the user's screens, where they may be
/// working (`Front::shared`).
pub async fn user_window(pid: i32, cx: &AsyncApp) -> bool {
    off(cx, move || beside::user_window(pid)).await
}

/// Why the user may be working in another window of `target`'s app, for
/// a message, and the window its key commands act on.
struct Shared {
    lead: String,
    app: String,
    key_window: String,
}

/// The user's front app is `target`'s, with their window focused, or
/// with focus unknown while it has a window on the user's screens.
async fn shared(target: WindowTarget, cx: &AsyncApp) -> Option<Shared> {
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            Some(Shared {
                lead: format!(
                    "{} is the user's front app with their window {} focused",
                    n.app, n.user
                ),
                key_window: format!("the user's window {}", n.user),
                app: n.app,
            })
        }
        (Front::FocusUnknown, _) if user_window(target.pid, cx).await => {
            let app = windows::find(target.window_id).map_or_else(|| "The app".into(), |w| w.app);
            Some(Shared {
                lead: format!(
                    "{app} is the user's front app, it has a window on the user's screen, and Accessibility could not verify which of its windows has focus"
                ),
                key_window: "its key window, which may be the user's".into(),
                app,
            })
        }
        _ => None,
    }
}

/// act_on_element's press or click on an item of the app's own menu bar
/// while the user may be working in another of its windows (#110): the
/// command acts on the app's key window, the user's, so it is refused.
/// An Electron app's item pressed with real_input goes through the Input
/// Queue before this.
pub async fn menu_bar_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    if !matches!(action, "press" | "click") {
        return None;
    }
    let pid = target.pid;
    let e = ax::Sendable(element.get().clone());
    let title = off(cx, move || {
        let e = e.get();
        (ax::string_attribute(e, "AXRole").as_deref() == Some("AXMenuItem")
            && ax::menu_bar_path(e).is_some_and(|(owner, _)| owner == pid))
        .then(|| beside::label(e))
    })
    .await?;
    let Shared {
        lead,
        app,
        key_window,
    } = shared(target, cx).await?;
    let electron = match crate::mac::app::is_electron(pid) {
        true => {
            " For this Electron app, press it with real_input true: once the user allows it, Agent Screen brings your window forward and clicks the item."
        }
        false => "",
    };
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: \"{title}\" is an item of {app}'s menu bar, and a menu command acts on {app}'s key window, {key_window}, not on your window. Nothing ran.{electron} Otherwise use the controls in your window, or wait until the user switches to another app."
    )))
}

/// act_on_element's `action` on `element` in `target`'s window, when the
/// user may be working in another window of its app (#110): show_menu is
/// refused, as the menu opens in the user's front app and takes their
/// keyboard, and so is a press or click on a control that opens a menu.
/// None where the action may go ahead.
pub async fn element_refusal(
    target: WindowTarget,
    action: &str,
    element: &ax::Sendable,
    cx: &AsyncApp,
) -> Option<ControlError> {
    if !matches!(action, "press" | "click" | "show_menu") {
        return None;
    }
    let Shared { lead, app, .. } = shared(target, cx).await?;
    if action == "show_menu" {
        return Some(ControlError::failed(format!(
            "{lead}, so show_menu was not sent: the menu it opens shows in {app}, the user's front app, and an open menu takes the user's keyboard. Nothing was opened. Use press or set_value on the element, or wait until the user switches to another app."
        )));
    }
    let e = ax::Sendable(element.get().clone());
    let refusal = off(cx, move || {
        let e = e.get();
        beside::opens_menu(e).then(|| beside::menu_refusal(e))
    })
    .await?;
    Some(ControlError::failed(format!(
        "{lead}, so {action} was not sent: {refusal}."
    )))
}

/// A click in the agent's window of the user's front app when
/// accessibility didn't say which window has focus. Nothing is posted,
/// as beside the user's window: a press or a picked field through
/// accessibility, or a refusal.
#[allow(clippy::too_many_arguments)]
pub async fn click_unverified(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    target: WindowTarget,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let why = unverified(target, "click");
    if click_route(Front::FocusUnknown, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was sent. Until it answers, only a single left click without modifiers works, through accessibility"
            ),
        ));
    }
    press_at(core, id, initial, point, target, why, None, forwarder, cx).await
}

/// A posted press, drag or click on `at` that would reach a window of the
/// user's front app other than its focused one, or one whose focused
/// window is unknown, takes the user's focus (#110): refused.
pub async fn posted_press_allowed(
    at: (f64, f64),
    what: &str,
    cx: &AsyncApp,
) -> Result<(), ControlError> {
    let Some((target, _)) = off(cx, move || crate::mac::input::window_at(at)).await else {
        return Ok(());
    };
    match front(target, cx).await {
        (Front::No | Front::TargetFocused, _) => Ok(()),
        // All the app's windows on Agent Displays: none of the user's can
        // have focus, as in a Java app that never says which one does.
        (Front::FocusUnknown, _) if !user_window(target.pid, cx).await => Ok(()),
        // Refused before anything was sent: act_on_element's clicks wait
        // in the Input Queue (`super::front_queue`); a drag or button
        // press doesn't, and answers `failed`.
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            Err(blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and a posted {what} on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent. Use act_on_element, or wait until the user switches to another app.",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            ))
        }
        _ => Err(blocked(
            target,
            format!(
                "{}. Nothing was sent. Retry after a moment, when the app answers, or use act_on_element.",
                unverified(target, what)
            ),
        )),
    }
}

/// A click bound to an element's window sent nothing: as it was about to
/// go out, after the wait for another display's input, the user's window
/// of `target`'s app had focus (`mac::shared_app::posts_to`). The caller
/// queues it.
pub fn took_focus(target: WindowTarget) -> ControlError {
    let app = windows::find(target.window_id).map_or_else(|| "the app".into(), |w| w.app);
    blocked(
        target,
        format!(
            "the user's window of {app} took focus as the click on your window was about to go out, and a posted click would have taken that focus from them, so nothing was sent"
        ),
    )
}

/// A click of `count` presses that went out in part: a press after the
/// first was held back, as the user's window of the app took focus or the
/// element's window left the point. Final, so it is never sent again and
/// never pressed more times than asked.
pub fn partial_click(count: i64) -> ControlError {
    ControlError::failed(format!(
        "only part of the {count}-press click went in: after the first press, the user's window of the app took focus or the element's window left the point, so the rest was held back. It will not be sent again. Take a screenshot to see what the first press did before you act again"
    ))
}

/// act_on_element's press on an element that lists no AXPress, in a window
/// of the user's front app whose other window may have focus (#219). An
/// accessibility press there would do nothing, as in Dia, and a posted
/// click could take the user's focus. Nothing was sent: the caller queues
/// it as a click at the element's center.
pub async fn unlisted_press(target: WindowTarget, cx: &AsyncApp) -> ControlError {
    let none = "the element lists no accessibility press, as a page element in Dia doesn't, so an accessibility press would do nothing";
    match front(target, cx).await {
        (Front::OtherFocused, Some(focused)) => {
            let n = names(Beside { target, focused });
            blocked(
                target,
                format!(
                    "{app} is the user's front app with their window {user} focused, and {none}, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing, so nothing was sent",
                    app = n.app,
                    user = n.user,
                    agent = n.agent,
                ),
            )
        }
        _ => blocked(
            target,
            format!(
                "{}, and {none}, so nothing was sent",
                unverified(target, "click")
            ),
        ),
    }
}

/// A click at `point` in `target`'s window through accessibility: a press,
/// or a field picked for type. `why` says why nothing is posted, `check`
/// is the user's window to keep focused.
#[allow(clippy::too_many_arguments)]
async fn press_at(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<(DisplayKind, u64)>,
    point: (f64, f64),
    target: WindowTarget,
    why: String,
    check: Option<Beside>,
    forwarder: &crate::mac::input::Forwarder,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let live_flag = core.update(cx, |c, _| {
        let Some(lt) = initial.map(|(_, lt)| lt) else {
            return Err(super::agent::ended_during_lifetime_in(c, id, initial));
        };
        c.live_flag(id, lt)
            .ok_or_else(|| super::agent::ended_during_lifetime_in(c, id, initial))
    })?;
    let stopped_before = move || {
        ControlError::takeover(format!(
            "the user took over display {id} during the click, and nothing was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    let stopped_after = move || {
        ControlError::takeover(format!(
            "the user took over display {id} during the click, and nothing more was sent; the press may already have landed. Call wait_for_control to wait until they hand it back."
        ))
    };
    let ensure_live = |cx: &AsyncApp| -> Result<(), ControlError> {
        core.read_with(cx, |c, _| {
            if !initial.is_some_and(|(_, lt)| c.displays.is_same_live_display(id, lt)) {
                return Err(super::agent::ended_during_lifetime_in(c, id, initial));
            }
            if c.displays.get(id).is_some_and(|d| d.takeover) {
                return Err(stopped_before());
            }
            Ok(())
        })
    };
    ensure_live(cx)?;
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let hit = off(cx, move || {
        let hit = beside::hit(target, point);
        match hit {
            Hit::Text(e) => Ok((Use::Text, beside::label(&e), ax::Sendable(e))),
            Hit::Press(e) => Ok((Use::Press, beside::label(&e), ax::Sendable(e))),
            Hit::Menu(e) => Ok((
                Use::Menu(beside::menu_refusal(&e)),
                beside::label(&e),
                ax::Sendable(e),
            )),
            Hit::Nothing(role, actions) => Err(Some((role, actions))),
            Hit::Unknown => Err(None),
        }
    })
    .await;
    ensure_live(cx)?;
    let (kind, label, element) = match hit {
        Ok(found) => found,
        Err(role) => {
            let there = role.map_or_else(
                || "accessibility names nothing there".to_string(),
                |(r, actions)| {
                    let actions = if actions.is_empty() {
                        "no actions".to_string()
                    } else {
                        actions.join(", ")
                    };
                    format!("the element there is {r} with {actions}, and nothing it sits in takes AXPress")
                },
            );
            return Err(blocked(
                target,
                format!(
                    "{why}, so nothing was sent; and nothing under the point takes a press or text through accessibility ({there})"
                ),
            ));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window: target,
                point,
                element: Some(element.get().clone()),
                selection: None,
            },
        )
    });
    match kind {
        Use::Text => {
            let next = match check {
                Some(_) => {
                    "type puts text into it through accessibility, with no key events, at the end of its text or over what cmd+a selected."
                }
                None => {
                    "type and keys stay refused until Accessibility says which window has focus: retry after a moment, or use act_on_element set_value on the field."
                }
            };
            return Ok(json!({
                "windowId": target.window_id,
                "route": "accessibility",
                "note": format!("{why}, so no click was posted. The text field \"{label}\" under the point is picked: {next}"),
            }));
        }
        Use::Menu(refusal) => {
            return Err(blocked(
                target,
                format!("{why}, so no click was posted. {refusal}"),
            ));
        }
        Use::Press => {}
    }
    let listed = {
        let e = ax::Sendable(element.get().clone());
        off(cx, move || {
            ax::actions(e.get()).iter().any(|a| a == "AXPress")
        })
        .await
    };
    ensure_live(cx)?;
    if !press_goes_in(listed) {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was sent; and \"{label}\" under the point lists no accessibility press, as the elements of a page in Dia don't, so a press there would do nothing"
            ),
        ));
    }
    let started = Instant::now();
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let watcher = match press_check() {
        true => Some(Watcher::new(id, target, &element, cx).await),
        false => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let before = match &watcher {
        Some(w) => Some(w.read(true, true, cx).await),
        None => None,
    };
    ensure_live(cx)?;
    if forwarder.agent_stopped() {
        return Err(stopped_before());
    }
    let read = started.elapsed();
    // Capture live user focus AFTER acquiring the App Turn right before
    // `AXPress` (and after Watcher::new + baseline read) so neither watch
    // setup nor an App Turn wait can separate capture from the press, while
    // aborting before mutating Accessibility if Takeover has started.
    let stop_check = forwarder.clone();
    let live_check = live_flag.clone();
    let (pressed, guard) = off(cx, move || {
        if !live_check.load(Ordering::Acquire) || stop_check.agent_stopped() {
            return (None, None);
        }
        let mut guard = None;
        let pressed = ax::action_result_if(element.get(), "AXPress", || {
            if !live_check.load(Ordering::Acquire) || stop_check.agent_stopped() {
                return false;
            }
            guard = check.map(FocusGuard::capture);
            live_check.load(Ordering::Acquire) && !stop_check.agent_stopped()
        });
        (pressed, guard)
    })
    .await;
    let pressed = match pressed {
        Some(action) => action,
        None => {
            ensure_live(cx)?;
            if forwarder.agent_stopped() {
                return Err(stopped_before());
            }
            if !live_flag.load(Ordering::Acquire) {
                return Err(core.read_with(cx, |c, _| {
                    super::agent::ended_during_lifetime_in(c, id, initial)
                }));
            }
            ax::Action::NotTaken
        }
    };
    if pressed == ax::Action::NotTaken {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was posted, and \"{label}\" under the point refused an accessibility press"
            ),
        ));
    }
    let what_pressed = format!("The press on \"{label}\"");
    let watch = match (&watcher, before) {
        (Some(w), Some(before)) => Some(w.after(before, forwarder, cx)),
        _ => None,
    };
    let seen = match check_around(
        || async {
            if forwarder.agent_stopped() {
                return Err(stopped_after());
            }
            match &guard {
                Some(g) => check_focus(g, &what_pressed, forwarder, stopped_after, cx).await,
                None => Ok(()),
            }
        },
        watch,
    )
    .await?
    {
        Some(Ok(seen)) => seen,
        Some(Err(())) => return Err(stopped_after()),
        None => Effect::Unknown,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_after());
    }
    log::info!(
        "shared app: press on {label:?}: {seen:?}, before {} ms, all {} ms",
        read.as_millis(),
        started.elapsed().as_millis()
    );
    let what = format!(
        "{why}, so the click went to \"{label}\" as an accessibility press, not a posted click"
    );
    let (note, changed) = outcome(&what, pressed, seen)?;
    Ok(json!({
        "windowId": target.window_id,
        "route": "accessibility",
        "note": note,
        "changed": changed,
    }))
}

/// What a click beside the user's window found under the point.
enum Use {
    Text,
    Press,
    /// A control whose press opens a menu, and why it isn't pressed.
    Menu(String),
}

/// Whether a press beside the user's window is checked for its effect:
/// off only through `debugPressCheck`, to time the check.
static PRESS_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_press_check(on: bool) {
    PRESS_CHECK.store(on, std::sync::atomic::Ordering::Relaxed);
}

fn press_check() -> bool {
    PRESS_CHECK.load(std::sync::atomic::Ordering::Relaxed)
}

/// How long a press gets to show an effect.
const EFFECT_WAIT: Duration = Duration::from_millis(600);

/// Where a press's effect is read: the display's change counter, when it
/// runs, the app's windows on Agent Displays, and the page.
struct Watcher {
    _count_hold: super::agent::ChangeCountHold,
    display: Option<Arc<crate::mac::capture::Latest>>,
    pid: i32,
    window: u32,
    page: Option<beside::Page>,
}

impl Watcher {
    async fn new(
        id: DisplayId,
        target: WindowTarget,
        pressed: &ax::Sendable,
        cx: &AsyncApp,
    ) -> Self {
        let count_hold = super::agent::hold_change_counting(id);
        let display =
            crate::ui::stream::global().and_then(|s| s.read_with(cx, |s, _| s.latest(id)));
        let pressed = ax::Sendable(pressed.get().clone());
        let page = off(cx, move || beside::page(target, pressed.get())).await;
        Watcher {
            _count_hold: count_hold,
            display,
            pid: target.pid,
            window: target.window_id,
            page,
        }
    }

    /// What the display, the app's windows and, with `page`, the page
    /// show now. `wait` gives the display's counter a moment to compare
    /// its first frame, as when its stream just started for this action.
    async fn read(&self, wait: bool, page: bool, cx: &AsyncApp) -> Watch {
        let started = Instant::now();
        let counted = || self.display.as_ref().and_then(|d| d.counted());
        let mut changes = counted();
        // Only a counter that runs gets its first frame soon.
        let counting = self.display.as_ref().is_some_and(|d| d.counting());
        while wait
            && changes.is_none()
            && counting
            && started.elapsed() < Duration::from_millis(300)
        {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            changes = counted();
        }
        let pid = self.pid;
        let read = self.page.clone();
        let window = self.window;
        let (windows, quick, focus, page) = off(cx, move || {
            let quick = read.as_ref().map(beside::quick_digest);
            let focus = read
                .as_ref()
                .and_then(|p| beside::focus_digest(p, pid, window));
            let started = Instant::now();
            let page = read.filter(|_| page).map(|p| beside::page_digest(&p));
            if page.is_some() {
                log::info!(
                    "shared app: page read in {} ms",
                    started.elapsed().as_millis()
                );
            }
            (Some(beside::agent_windows(pid)), quick, focus, page)
        })
        .await;
        Watch {
            display_changes: changes,
            windows,
            quick,
            focus,
            page,
        }
    }

    /// Watch for the press's effect, up to `EFFECT_WAIT`: the cheap
    /// signals every 50 ms, the whole page once at the end. Returns `Err(())`
    /// if Takeover starts while polling.
    async fn after(
        &self,
        before: Watch,
        forwarder: &crate::mac::input::Forwarder,
        cx: &AsyncApp,
    ) -> Result<Effect, ()> {
        let started = Instant::now();
        loop {
            if forwarder.agent_stopped() {
                return Err(());
            }
            let last = started.elapsed() >= EFFECT_WAIT;
            let now = self.read(false, last, cx).await;
            if forwarder.agent_stopped() {
                return Err(());
            }
            let seen = effect(before, now);
            if seen == Effect::Seen {
                log::info!("shared app: a press changed {before:?} to {now:?}");
            }
            if seen == Effect::Seen || last {
                return Ok(seen);
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
    }
}

/// The answer to a press beside the user's window, by what the app
/// answered and what changed after: a note, and whether anything changed,
/// None when that couldn't be read. `what` says where the press went. A
/// press that ran succeeds whether or not anything changed, since a
/// button can act without showing it, as a request or a download does;
/// one the app answered with an error fails unless something changed.
fn outcome(
    what: &str,
    pressed: ax::Action,
    seen: Effect,
) -> Result<(String, Option<bool>), ControlError> {
    let wait = EFFECT_WAIT.as_millis();
    let error = match pressed {
        ax::Action::Unsure(error) => Some(error),
        _ => None,
    };
    match (seen, error) {
        (Effect::Seen, None) => Ok((
            format!(
                "{what}. The window changed after it. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::Seen, Some(error)) => Ok((
            format!(
                "{what}. The app answered with an error ({error:?}), but the window changed after it, so the press ran. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::NoneSeen, None) => Ok((
            format!(
                "{what}. The press ran, but nothing on the page, your display or the app's windows changed within {wait} ms. The page may have ignored it, as a link whose page cancels its click does, or acted without showing it, as a request or a download. Take a screenshot before pressing again."
            ),
            Some(false),
        )),
        (Effect::Unknown, None) => Ok((
            format!(
                "{what}. Accessibility didn't show the window's contents before and after, so Agent Screen can't say whether the press did anything: take a screenshot to check. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            None,
        )),
        (Effect::NoneSeen | Effect::Unknown, Some(error)) => Err(ControlError::failed(format!(
            "{what}, but the app answered with an error ({error:?}) and nothing in the window was seen to change within {wait} ms, so the press may not have run. Take a screenshot to check before you press again."
        ))),
    }
}

/// Text into the picked field beside the user's window. `posted` is how
/// many characters went out as keys before the app came to the front.
pub async fn type_text(
    id: DisplayId,
    b: Beside,
    text: &str,
    posted: usize,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<Value, ControlError> {
    let stopped_err = || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let n = names(b);
    let before = match posted {
        0 => String::new(),
        n => format!("{n} characters went in as keys, then "),
    };
    // Nothing sent yet: the text waits in the queue for the app to leave
    // the front. Some of it sent: it stops with what went in.
    let refuse = |message: String| match posted {
        0 => blocked(b.target, message),
        _ => ControlError::failed(message),
    };
    if text_route(Front::OtherFocused, text) == TextRoute::RefuseKeysInText {
        return Err(refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, and Return and Tab in text are keys, which would reach {user}; nothing more was sent. Type the text without them, then press key Return or Tab on its own. {ROUTES}",
            app = n.app,
            user = n.user,
        )));
    }
    let fail = |why: String| {
        refuse(format!(
            "{before}{app} is the user's front app with their window {user} focused, so keys would reach {user}, and the text couldn't go in through accessibility instead: {why}. Nothing reached the user's window. Click the text field in your window first, which picks it, then type again.",
            app = n.app,
            user = n.user,
        ))
    };
    let (field, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let typed = text.to_string();
    let stop_check = forwarder.clone();
    let (result, field, label) = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        let stopped_err_worker = || {
            ControlError::takeover(format!(
                "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
            ))
        };
        if is_stopped() {
            return (Ok(Err(WriteError::Stopped)), field, String::new());
        }
        if !beside::takes_text(field.get(), target) {
            let label = beside::label(field.get());
            return (
                Ok(Err(WriteError::Refused(format!(
                    "\"{label}\" is no text field that says what it holds, as a password field doesn't"
                )))),
                field,
                label,
            );
        }
        let label = beside::label(field.get());
        let guard = std::cell::RefCell::new(None::<FocusGuard>);
        let outcome = beside::insert(
            field.get(),
            &typed,
            last.as_ref(),
            &is_stopped,
            || {
                FocusGuard::refresh(&mut guard.borrow_mut(), b);
            },
            || {
                guard
                    .borrow()
                    .as_ref()
                    .expect("before_write captures FocusGuard before check_focus")
                    .check_sync("The text", &is_stopped, &stopped_err_worker)
            },
        );
        (outcome, field, label)
    })
    .await;
    let selection = match result? {
        Ok(selection) => selection,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(fail(why)),
        Err(WriteError::Unverified(why)) => {
            return Err(ControlError::failed(format!(
                "{before}{app} is the user's front app with their window {user} focused, so keys would reach {user}, and the text write through accessibility could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            )));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    keep_selection(id, &field, selection);
    Ok(json!({
        "route": "accessibility",
        "note": format!(
            "{before}{app} is the user's front app with their window {user} focused, so no key events were sent: the text went into the field \"{label}\" of your window through accessibility, and reads back with it. A page that acts on each key, such as a search box's suggestions, saw no keys.",
            app = n.app,
            user = n.user,
        ),
    }))
}

/// One key chord beside the user's window: Return, Escape, Backspace,
/// cmd+a, Tab and shift+Tab through accessibility, anything else refused.
/// A note for the reply, when the key went in, and for Return's press
/// whether anything changed after it.
pub async fn key(
    id: DisplayId,
    b: Beside,
    chord: KeyChord,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<(String, Option<bool>), ControlError> {
    let stopped_err = move || {
        ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        ))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let route = key_route(Front::OtherFocused, chord);
    if route == KeyRoute::Refuse {
        return Err(refusal(b, &format!("the key {name}")));
    }
    let n = names(b);
    let fail = |why: String| {
        blocked(
            b.target,
            format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and it couldn't go in through accessibility: {why}. Nothing reached either window. {ROUTES}",
                app = n.app,
                user = n.user,
            ),
        )
    };
    if let KeyRoute::FocusNext | KeyRoute::FocusPrevious = route {
        return tab(id, b, route == KeyRoute::FocusNext, name, forwarder, cx)
            .await
            .map(|note| (note, None))
            .map_err(|e| e.unwrap_or_else(fail));
    }
    let (element, last) = resolve(id, b, cx).await.map_err(&fail)?;
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let what_key = format!("The key {name}");
    // Return that will press: its effect is watched.
    let presses = route == KeyRoute::Confirm && press_check() && {
        let e = ax::Sendable(element.get().clone());
        off(cx, move || beside::confirm_acts(e.get())).await
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let watcher = match presses {
        true => Some(Watcher::new(id, target, &element, cx).await),
        false => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let before = match &watcher {
        Some(w) => Some(w.read(true, true, cx).await),
        None => None,
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let what_for_worker = what_key.clone();
    let stop_check = forwarder.clone();
    let (done, element, guard, already_checked) = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        let stopped_err_worker = || {
            ControlError::takeover(format!(
                "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
            ))
        };
        if is_stopped() {
            return (Ok(Err(WriteError::Stopped)), element, None, false);
        }
        let e = element.get();
        let label = beside::label(e);
        let guard = std::cell::RefCell::new(None::<FocusGuard>);
        let capture = || {
            FocusGuard::refresh(&mut guard.borrow_mut(), b);
        };
        let check_now = || {
            guard
                .borrow()
                .as_ref()
                .expect("before_write captures FocusGuard before check_focus")
                .check_sync(&what_for_worker, &is_stopped, &stopped_err_worker)
        };
        let mut already_checked = false;
        let done = match route {
            KeyRoute::Confirm => Ok(beside::confirm(e, &is_stopped, capture)
                .map(|(action, answer)| (format!("its {action} action"), None, Some(answer)))),
            KeyRoute::Cancel => {
                already_checked = true;
                beside::cancel(e, &label, &is_stopped, capture, check_now)
                    .map(|res| res.map(|()| ("its AXCancel action".to_string(), None, None)))
            }
            KeyRoute::SelectAll | KeyRoute::DeleteBackward if !beside::takes_text(e, target) => Ok(
                Err(WriteError::Refused(format!("\"{label}\" is no text field"))),
            ),
            KeyRoute::SelectAll => Ok(beside::select_all(e, &is_stopped, capture)
                .map(|s| ("selecting its text".into(), Some(s), None))),
            KeyRoute::DeleteBackward => {
                already_checked = true;
                beside::delete_backward(e, last.as_ref(), &is_stopped, capture, check_now)
                    .map(|res| res.map(|s| ("deleting through its value".into(), Some(s), None)))
            }
            KeyRoute::Post | KeyRoute::Refuse | KeyRoute::FocusNext | KeyRoute::FocusPrevious => {
                Ok(Err(WriteError::Refused("no route".into())))
            }
        };
        (
            done.map(|res| res.map(|d| (d, label))),
            element,
            guard.into_inner(),
            already_checked,
        )
    })
    .await;
    let ((how, selection, answer), label) = match done? {
        Ok(ok) => ok,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(fail(why)),
        Err(WriteError::Unverified(why)) => {
            return Err(ControlError::failed(format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and the accessibility action could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            )));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    if let Some(selection) = selection {
        keep_selection(id, &element, selection);
    }
    let watch = match (before, answer, &watcher) {
        (Some(before), Some(_), Some(w)) => Some(w.after(before, forwarder, cx)),
        _ => None,
    };
    let seen = if already_checked && watch.is_none() {
        None
    } else {
        match check_around(
            || async {
                if forwarder.agent_stopped() {
                    return Err(stopped_err());
                }
                match &guard {
                    Some(g) => check_focus(g, &what_key, forwarder, stopped_err, cx).await,
                    None => Ok(()),
                }
            },
            watch,
        )
        .await?
        {
            Some(Ok(seen)) => Some(seen),
            Some(Err(())) => return Err(stopped_err()),
            None => None,
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let what = format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: it went to \"{label}\" in your window through accessibility, by {how}",
        app = n.app,
        user = n.user,
    );
    match (answer, seen) {
        (Some(answer), Some(seen)) => outcome(&what, answer, seen),
        _ => Ok((format!("{what}."), None)),
    }
}

/// Complete `tab` after `AXFocused` lands: read the element's frame point and
/// run `check_focus` again so asynchronous focus theft during the final
/// `ax::frame` read is always caught.
fn finish_tab_with<T, E>(
    stopped: &dyn Fn() -> bool,
    read_point: impl FnOnce() -> T,
    mut check_focus: impl FnMut() -> Result<(), E>,
) -> Result<Result<T, WriteError>, E> {
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    let point = read_point();
    if stopped() {
        return Ok(Err(WriteError::Stopped));
    }
    check_focus()?;
    Ok(Ok(point))
}

/// Tab or shift+Tab beside the user's window: focus moves to the next or
/// previous element of the agent's page through accessibility, and that
/// element is picked for the keys and text after. Err(Ok) when focus went
/// in but the app moved its focused window or verification failed after
/// writing, Err(Err) a refusal before any mutation for the caller to word.
async fn tab(
    id: DisplayId,
    b: Beside,
    forward: bool,
    name: &str,
    forwarder: &crate::mac::input::Forwarder,
    cx: &AsyncApp,
) -> Result<String, Result<ControlError, String>> {
    let stopped_err = || {
        Ok(ControlError::takeover(format!(
            "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
        )))
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    // From what the last click or Tab picked; with nothing picked, from
    // the page's focused element or its start.
    let from = resolve(id, b, cx).await.ok().map(|(e, _)| e);
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    let target = b.target;
    let what_key = format!("The key {name}");
    let stop_check = forwarder.clone();
    let moved = off(cx, move || {
        let is_stopped = || stop_check.agent_stopped();
        let stopped_err_worker = || {
            ControlError::takeover(format!(
                "the user took over display {id}; nothing more was sent. Call wait_for_control to wait until they hand it back."
            ))
        };
        if is_stopped() {
            return Ok(Err(WriteError::Stopped));
        }
        let guard = std::cell::RefCell::new(None::<FocusGuard>);
        let check_now = || {
            guard
                .borrow()
                .as_ref()
                .expect("before_write captures FocusGuard before check_focus")
                .check_sync(&what_key, &is_stopped, &stopped_err_worker)
        };
        let (element, label) = match beside::tab(
            target,
            from.as_ref().map(|e| e.get()),
            forward,
            &is_stopped,
            || {
                FocusGuard::refresh(&mut guard.borrow_mut(), b);
            },
            check_now,
        )? {
            Ok(ok) => ok,
            Err(err) => return Ok(Err(err)),
        };
        let point = match finish_tab_with(
            &is_stopped,
            || {
                ax::frame(&element)
                    .map(|f| (f.x + f.width / 2.0, f.y + f.height / 2.0))
                    .unwrap_or_default()
            },
            check_now,
        )? {
            Ok(point) => point,
            Err(err) => return Ok(Err(err)),
        };
        Ok(Ok((ax::Sendable(element), label, point)))
    })
    .await;
    let (element, label, point) = match moved.map_err(Ok)? {
        Ok(ok) => ok,
        Err(WriteError::Stopped) => return Err(stopped_err()),
        Err(WriteError::Refused(why)) => return Err(Err(why)),
        Err(WriteError::Unverified(why)) => {
            let n = names(b);
            return Err(Ok(ControlError::failed(format!(
                "{app} is the user's front app with their window {user} focused, so the key {name} was not posted, and accessibility focus could not be verified: {why}. Take a screenshot before you retry.",
                app = n.app,
                user = n.user,
            ))));
        }
    };
    if forwarder.agent_stopped() {
        return Err(stopped_err());
    }
    PICKED.with(|p| {
        p.borrow_mut().insert(
            id,
            Picked {
                window: target,
                point,
                element: Some(element.get().clone()),
                selection: None,
            },
        )
    });
    let n = names(b);
    Ok(format!(
        "{app} is the user's front app with their window {user} focused, so {name} was not posted: focus moved to \"{label}\", the {which} element of the page in your window that takes focus, through accessibility, and it is picked for the keys and text after. This order is an approximation of the page's tab order: elements in accessibility tree order whose focus can be set, so a page's tabindex order, and elements it keeps out of the order, can differ. The page saw no Tab key event.",
        app = n.app,
        user = n.user,
        which = if forward { "next" } else { "previous" },
    ))
}

#[cfg(test)]
mod tests {
    use super::{
        FocusOutcome, FocusStatus, FocusedSample, UserActivity, WindowPlacement,
        check_and_restore_with, check_and_restore_with_history, check_around, classify_focus,
        focus_stolen_message, focus_unknown_message,
    };
    use std::cell::{Cell, RefCell};
    use std::future::Future;
    use std::pin::pin;
    use std::task::{Context, Poll, Waker};

    /// Runs a future that never waits on anything but itself.
    fn block_on<F: Future>(f: F) -> F::Output {
        let mut f = pin!(f);
        let mut cx = Context::from_waker(Waker::noop());
        loop {
            if let Poll::Ready(v) = f.as_mut().poll(&mut cx) {
                return v;
            }
        }
    }

    const USER: u32 = 10;
    const USER_OTHER: u32 = 11;
    const AGENT: u32 = 20;
    const AGENT_HOST: u32 = 21;
    const NEW_DIALOG: u32 = 30;
    const NEW_DIALOG_2: u32 = 31;

    fn sample(window: Option<u32>, acted_before: bool, acted_during_read: bool) -> FocusedSample {
        FocusedSample {
            window,
            acted_before,
            acted_during_read,
            acted_since_prev: false,
        }
    }

    #[test]
    fn classify_focus_distinguishes_kept_user_switch_stolen_and_unknown() {
        let user_std = WindowPlacement::UserDisplay {
            standard: Some(true),
        };
        let user_dialog = WindowPlacement::UserDisplay {
            standard: Some(false),
        };
        let user_unknown_subrole = WindowPlacement::UserDisplay { standard: None };
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(USER),
                true,
                user_std,
                UserActivity::IdleThroughout
            ),
            FocusStatus::Kept
        );
        // Unknown focus (AX timeout / unresolved sheet) is Unknown, never Kept.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                None,
                false,
                WindowPlacement::Unlisted,
                UserActivity::IdleThroughout
            ),
            FocusStatus::Unknown
        );
        // Switch to an existing window of the user's on their screen -> UserSwitched(id).
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(USER_OTHER),
                true,
                user_std,
                UserActivity::IdleThroughout
            ),
            FocusStatus::UserSwitched(USER_OTHER)
        );
        // User acted before read and a brand-new standard window appeared on their display ->
        // Unknown (ambiguous between user's Cmd+N and a delayed agent-opened standard window
        // coinciding with earlier typing/clicking; never adopts silently and never raises stale USER).
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_std,
                UserActivity::ActedBefore
            ),
            FocusStatus::Unknown
        );
        // User acted DURING read for a brand-new standard window -> Unknown (ambiguous between Cmd+N and typing into theft).
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_std,
                UserActivity::ActedDuringRead
            ),
            FocusStatus::Unknown
        );
        // AX metadata timeout (`standard: None`) on a brand-new window when user acted -> Unknown (never raises stale focus).
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_unknown_subrole,
                UserActivity::ActedBefore
            ),
            FocusStatus::Unknown
        );
        // AX metadata timeout (`standard: None`) while user was completely idle -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_unknown_subrole,
                UserActivity::IdleThroughout
            ),
            FocusStatus::Stolen(NEW_DIALOG)
        );
        // Brand-new standard window on User Display while user did NOT act -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_std,
                UserActivity::IdleThroughout
            ),
            FocusStatus::Stolen(NEW_DIALOG)
        );
        // Brand-new modal dialog/sheet on User Display even if user acted -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                user_dialog,
                UserActivity::ActedBefore
            ),
            FocusStatus::Stolen(NEW_DIALOG)
        );
        // Brand-new unlisted dialog/sheet when user stayed idle -> Stolen;
        // when user acted before/during read (bounds may not be exposed yet) -> Unknown.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                WindowPlacement::Unlisted,
                UserActivity::IdleThroughout
            ),
            FocusStatus::Stolen(NEW_DIALOG)
        );
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                false,
                WindowPlacement::Unlisted,
                UserActivity::ActedBefore
            ),
            FocusStatus::Unknown
        );
        // Moved to the agent's window -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(AGENT),
                false,
                WindowPlacement::AgentDisplay,
                UserActivity::ActedBefore
            ),
            FocusStatus::Stolen(AGENT)
        );
        // Moved to the host window of a sheet target -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                Some(AGENT_HOST),
                Some(AGENT_HOST),
                true,
                user_std,
                UserActivity::ActedBefore
            ),
            FocusStatus::Stolen(AGENT_HOST)
        );
        // Moved to another Agent Display window -> Stolen.
        assert_eq!(
            classify_focus(
                USER,
                AGENT,
                None,
                Some(NEW_DIALOG),
                true,
                WindowPlacement::AgentDisplay,
                UserActivity::ActedBefore
            ),
            FocusStatus::Stolen(NEW_DIALOG)
        );
    }

    #[test]
    fn restoration_verifies_keyboard_focus_by_readback_and_rechecks_inside_make_main_if() {
        let user_std = WindowPlacement::UserDisplay {
            standard: Some(true),
        };
        let user_unknown_subrole = WindowPlacement::UserDisplay { standard: None };
        // Case 1: `make_main_if` runs `allowed()` right before write, sees AGENT,
        // writes AXMain to USER, and readback confirms USER -> restored = true.
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || sample(Some(AGENT), false, false),
            |_| WindowPlacement::AgentDisplay,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert_eq!(*wrote.borrow(), vec![USER]);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: AGENT,
                restored: true,
                user_window: USER,
            })
        );

        // Case 1b: Ambiguous capture (`capture_ambiguous == true`) when user
        // input raced capture's live-focus read -> must refuse to raise stale
        // USER (`Unknown`) instead of restoring an abandoned window.
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            true,
            || sample(Some(AGENT), false, false),
            |_| WindowPlacement::AgentDisplay,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert!(wrote.borrow().is_empty());
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));

        // Case 2: `make_main_if` writes AXMain, but a modal/sheet keeps focus so
        // readback fails -> restored = false.
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || sample(Some(NEW_DIALOG), false, false),
            |_| WindowPlacement::Unlisted,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |_| false,
        );
        assert_eq!(*wrote.borrow(), vec![USER]);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: NEW_DIALOG,
                restored: false,
                user_window: USER,
            })
        );

        // Case 3: User switches to USER_OTHER during host resolution / App Turn
        // wait before `allowed()` runs -> `AXMain` write MUST NOT run and switch
        // is preserved, returning `Ok(Some(USER_OTHER))`.
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                if n == 0 {
                    sample(Some(AGENT), false, false)
                } else {
                    sample(Some(USER_OTHER), true, false)
                }
            },
            |w| {
                if w == AGENT {
                    WindowPlacement::AgentDisplay
                } else {
                    user_std
                }
            },
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |_| true,
        );
        assert_eq!(out, Ok(Some(USER_OTHER)));
        assert!(wrote.borrow().is_empty());

        // Case 3b: Inside `allowed()`, `read_focused()` returns stale AGENT
        // while the user clicks/Cmd+` switches to USER_OTHER during the AX
        // parent walk (`acted_during_read == true`) -> MUST re-sample instead
        // of authorizing raising USER!
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0 => sample(Some(AGENT), false, false),     // initial check
                    1 => sample(Some(AGENT), true, true),       // user switched during AX walk
                    _ => sample(Some(USER_OTHER), true, false), // re-sample sees USER_OTHER
                }
            },
            |_| user_std,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |_| true,
        );
        assert_eq!(out, Ok(Some(USER_OTHER)));
        assert!(wrote.borrow().is_empty());

        // Case 3c: Persistent `acted_during_read == true` on known-agent reads
        // -> refuses restoration (`Unknown`) rather than risking a stale write.
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                if n == 0 {
                    sample(Some(AGENT), false, false)
                } else {
                    sample(Some(AGENT), true, true)
                }
            },
            |_| WindowPlacement::AgentDisplay,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
        assert!(wrote.borrow().is_empty());

        // Case 4: User switches away during a positive display lookup inside
        // `allowed()` -> post-lookup re-read aborts write without overwriting.
        let moved_user_win = 15u32;
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER, moved_user_win],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0..=2 => sample(Some(moved_user_win), false, false),
                    _ => sample(Some(USER_OTHER), true, false),
                }
            },
            |w| {
                if w == moved_user_win {
                    WindowPlacement::AgentDisplay
                } else {
                    user_std
                }
            },
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |_| true,
        );
        assert_eq!(out, Ok(Some(USER_OTHER)));
        assert!(wrote.borrow().is_empty());

        // Case 5: Second focus theft to AGENT during a NEGATIVE display lookup
        // for USER_OTHER inside `allowed()` -> aborts raising stale USER,
        // retargets `make_main_if` to USER_OTHER, and restores USER_OTHER!
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let confirmed_for = Cell::new(0u32);
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0 => sample(Some(AGENT), false, false),
                    1 => sample(Some(USER_OTHER), false, false),
                    _ => sample(Some(AGENT), false, false),
                }
            },
            |w| {
                if w == AGENT {
                    WindowPlacement::AgentDisplay
                } else {
                    user_std
                }
            },
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| {
                confirmed_for.set(target);
                true
            },
        );
        assert_eq!(
            *wrote.borrow(),
            vec![USER_OTHER],
            "must NOT raise stale USER after switching to USER_OTHER; must retarget to USER_OTHER"
        );
        assert_eq!(confirmed_for.get(), USER_OTHER);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: AGENT,
                restored: true,
                user_window: USER_OTHER,
            })
        );

        // Case 6: Theft occurring during the INITIAL check's placement lookup
        // for USER_OTHER -> post-lookup re-read catches AGENT and restores USER_OTHER!
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                if n == 0 {
                    sample(Some(USER_OTHER), false, false)
                } else {
                    sample(Some(AGENT), false, false)
                }
            },
            |w| {
                if w == AGENT {
                    WindowPlacement::AgentDisplay
                } else {
                    user_std
                }
            },
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER_OTHER,
        );
        assert_eq!(*wrote.borrow(), vec![USER_OTHER]);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: AGENT,
                restored: true,
                user_window: USER_OTHER,
            })
        );

        // Case 7a: Input arriving DURING `read_focused()` of a brand-new standard
        // window is ambiguous (Cmd+N vs typing into theft) -> returns Unknown and
        // MUST NOT raise stale USER over a possibly user-opened window.
        // Holds even when `acted_before` is ALSO true (user typed before AND during read).
        for acted_before in [false, true] {
            let wrote = RefCell::new(Vec::new());
            let out = check_and_restore_with(
                USER,
                AGENT,
                None,
                &[USER],
                false,
                || sample(Some(NEW_DIALOG), acted_before, true),
                |_| user_std,
                |target, allowed| {
                    if allowed() {
                        wrote.borrow_mut().push(target);
                    }
                },
                |target| target == USER,
            );
            assert!(wrote.borrow().is_empty());
            assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
        }

        // Case 7a-meta: Cmd+N opens a brand-new window with observed user input,
        // and AX metadata (`AXWindows`/`AXSubrole`) times out (`standard: None`)
        // -> returns Unknown and MUST NOT classify as stolen or raise stale USER.
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER],
            false,
            || sample(Some(NEW_DIALOG), true, false),
            |_| user_unknown_subrole,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert!(wrote.borrow().is_empty());
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));

        // Case 7b: Input arriving AFTER `read_focused()` (during placement lookup)
        // of a brand-new standard window cannot distinguish typing into it from
        // a user window switch -> refuses raising stale USER (`Unknown`).
        let user_keyed_during_lookup = Cell::new(false);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER],
            false,
            || sample(Some(NEW_DIALOG), user_keyed_during_lookup.get(), false),
            |_| {
                user_keyed_during_lookup.set(true);
                user_std
            },
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert!(wrote.borrow().is_empty());
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));

        // Case 7c: Focus briefly bounces NEW_DIALOG -> USER_OTHER -> NEW_DIALOG
        // across the 2 passes of `resolve_focus` -> `known_stolen` persisted in
        // pass 0 catches NEW_DIALOG on the final check and restores USER_OTHER!
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0 => sample(Some(NEW_DIALOG), false, false),
                    1 => sample(Some(USER_OTHER), false, false),
                    _ => sample(Some(NEW_DIALOG), false, false),
                }
            },
            |_| user_std,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER_OTHER,
        );
        assert_eq!(*wrote.borrow(), vec![USER_OTHER]);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: NEW_DIALOG,
                restored: true,
                user_window: USER_OTHER,
            })
        );

        // Case 7d: Focus bounces across TWO newly discovered stolen windows
        // NEW_DIALOG -> NEW_DIALOG_2 -> NEW_DIALOG -> `known_stolen` retains
        // BOTH so the second theft does not erase the first before the final check.
        let reads = Cell::new(0);
        let wrote = RefCell::new(Vec::new());
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER],
            false,
            || {
                let n = reads.get();
                reads.set(n + 1);
                match n {
                    0 => sample(Some(NEW_DIALOG), false, false),
                    1 => sample(Some(NEW_DIALOG_2), false, false),
                    _ => sample(Some(NEW_DIALOG), false, false),
                }
            },
            |_| user_std,
            |target, allowed| {
                if allowed() {
                    wrote.borrow_mut().push(target);
                }
            },
            |target| target == USER,
        );
        assert_eq!(*wrote.borrow(), vec![USER]);
        assert_eq!(
            out,
            Err(FocusOutcome::Stolen {
                took: NEW_DIALOG,
                restored: true,
                user_window: USER,
            })
        );

        // Case 8: Two-check watch sequence: Check 1 sees user switch USER -> USER_OTHER
        // and returns `Ok(Some(USER_OTHER))`; Check 2 uses updated target USER_OTHER.
        // Because user input happened since capture (`acted_before: true`), an
        // earlier second switch or shortcut may still be in flight, so Check 2
        // refuses raising USER_OTHER (`Unknown`) rather than risking a stale raise.
        let mut target_user = USER;
        let out1 = check_and_restore_with(
            target_user,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || sample(Some(USER_OTHER), true, false),
            |_| user_std,
            |_, _| panic!("should not restore on user switch"),
            |_| false,
        );
        assert_eq!(out1, Ok(Some(USER_OTHER)));
        if let Ok(Some(next)) = out1 {
            target_user = next;
        }
        assert_eq!(target_user, USER_OTHER);
        let restored_target = Cell::new(0u32);
        let out2 = check_and_restore_with(
            target_user,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || sample(Some(AGENT), true, false),
            |_| WindowPlacement::AgentDisplay,
            |target, allowed| {
                if allowed() {
                    restored_target.set(target);
                }
            },
            |target| target == USER_OTHER,
        );
        assert_eq!(restored_target.get(), 0);
        assert_eq!(
            out2,
            Err(FocusOutcome::Unknown {
                user_window: USER_OTHER,
            })
        );

        // Case 9: Unknown focus -> Err(Unknown) and `make_main_if` is NOT called.
        let called = Cell::new(false);
        let out = check_and_restore_with(
            USER,
            AGENT,
            None,
            &[USER, USER_OTHER],
            false,
            || sample(None, false, false),
            |_| WindowPlacement::Unlisted,
            |_, _| called.set(true),
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: USER }));
        assert!(!called.get());
    }

    #[test]
    fn the_message_says_gave_it_back_only_when_it_did() {
        let ok = focus_stolen_message("The key Return", "Dia", "\"A\"", "your window \"B\"", true);
        assert!(ok.contains("so Agent Screen gave it back to \"A\""));
        assert!(!ok.contains("could not"));
        let failed =
            focus_stolen_message("The key Return", "Dia", "\"A\"", "your window \"B\"", false);
        assert!(failed.contains("could not give focus back to \"A\""));
        assert!(!failed.contains("gave it back"));
        assert!(failed.ends_with("Take a screenshot before you go on."));
        let unknown = focus_unknown_message("The key Return", "Dia", "\"A\"");
        assert!(unknown.contains("could not verify"));
        assert!(!unknown.contains("gave it back"));
    }

    #[test]
    fn theft_right_after_the_action_aborts_before_the_watch_runs() {
        let checks = Cell::new(0);
        let watched = Cell::new(false);
        let out: Result<Option<u8>, &str> = block_on(check_around(
            || {
                checks.set(checks.get() + 1);
                async { Err("stolen") }
            },
            Some(async {
                watched.set(true);
                7
            }),
        ));
        assert_eq!(out, Err("stolen"));
        assert_eq!(checks.get(), 1);
        assert!(!watched.get());
    }

    #[test]
    fn focus_is_checked_before_and_after_a_watch() {
        let log = RefCell::new(Vec::new());
        let out: Result<Option<u8>, &str> = block_on(check_around(
            || {
                log.borrow_mut().push("check");
                async { Ok(()) }
            },
            Some(async {
                log.borrow_mut().push("watch");
                7
            }),
        ));
        assert_eq!(out, Ok(Some(7)));
        assert_eq!(*log.borrow(), ["check", "watch", "check"]);
    }

    #[test]
    fn theft_during_the_watch_is_caught_after_it() {
        let checks = Cell::new(0);
        let out: Result<Option<u8>, &str> = block_on(check_around(
            || {
                checks.set(checks.get() + 1);
                let second = checks.get() == 2;
                async move { if second { Err("stolen") } else { Ok(()) } }
            },
            Some(async { 7 }),
        ));
        assert_eq!(out, Err("stolen"));
    }

    #[test]
    fn without_a_watch_focus_is_checked_once() {
        let checks = Cell::new(0);
        let out: Result<Option<u8>, &str> = block_on(check_around(
            || {
                checks.set(checks.get() + 1);
                async { Ok(()) }
            },
            None::<std::future::Ready<u8>>,
        ));
        assert_eq!(out, Ok(None));
        assert_eq!(checks.get(), 1);
    }

    #[test]
    fn an_unverified_focus_is_refused_without_blaming_the_user() {
        let unknown = super::unknown_focus(
            crate::model::WindowTarget {
                pid: 0,
                window_id: 0,
            },
            "Dia",
        )
        .message;
        assert!(unknown.contains("Accessibility could not verify"));
        assert!(unknown.contains("User idleness does not make this routing safe"));
        assert!(!unknown.contains("user is working"));
    }

    #[test]
    fn unresolved_capture_retry_keeps_ambiguity_and_preserves_prior_user_window() {
        // Retry fails (`None`) without new input: ambiguity MUST stay true so
        // stale fallback A is never raised.
        assert_eq!(
            super::resolve_capture_live((Some(10), true), Some((None, false)), 10),
            (10, true)
        );
        // Unreadable initial live focus read keeps fallback and stays ambiguous.
        assert_eq!(
            super::resolve_capture_live((None, false), None, 20),
            (20, true)
        );
        // Clean retry resolving B clears ambiguity and adopts B.
        assert_eq!(
            super::resolve_capture_live((Some(10), true), Some((Some(20), false)), 10),
            (20, false)
        );
    }

    #[test]
    fn post_write_read_overlapping_user_input_never_raises_stale_switch_target() {
        // User was on A (10); existing window B (20) is read WHILE user input
        // lands (e.g. switching B -> C), then follow-up sees agent window (99).
        // Neither A nor B may be raised, regardless of `capture_ambiguous`.
        for capture_ambiguous in [false, true] {
            let samples = [
                FocusedSample {
                    window: Some(20),
                    acted_before: true,
                    acted_during_read: true,
                    acted_since_prev: false,
                },
                FocusedSample {
                    window: Some(99),
                    acted_before: true,
                    acted_during_read: false,
                    acted_since_prev: false,
                },
            ];
            let idx = Cell::new(0usize);
            let mut raised = Vec::new();
            let out = check_and_restore_with(
                10,
                99,
                None,
                &[10, 20],
                capture_ambiguous,
                || {
                    let i = idx.get().min(samples.len() - 1);
                    idx.set(i + 1);
                    samples[i]
                },
                |_| WindowPlacement::UserDisplay {
                    standard: Some(true),
                },
                |w, allowed| {
                    if allowed() {
                        raised.push(w);
                    }
                },
                |_| true,
            );
            assert_eq!(
                out,
                Err(FocusOutcome::Unknown { user_window: 10 }),
                "capture_ambiguous={capture_ambiguous}"
            );
            assert!(raised.is_empty(), "must never raise stale A or B");
        }

        // If the follow-up read calmly confirms B (no input during read),
        // focus still resolves to UserSwitched(20).
        let calm_samples = [
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            true,
            || {
                let i = idx.get().min(calm_samples.len() - 1);
                idx.set(i + 1);
                calm_samples[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |_, _| panic!("must not restore on confirmed user switch"),
            |_| true,
        );
        assert_eq!(out, Ok(Some(20)));

        // Calm read of existing B followed by an overlapping confirmation read
        // (`acted_during_read = true`) must NOT confirm `UserSwitched(B)`.
        let overlap_confirm = [
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(overlap_confirm.len() - 1);
                idx.set(i + 1);
                overlap_confirm[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // New standard window (`!in_before`) whose first read overlapped user
        // input must return `Unknown` rather than letting a calm retry count
        // that same keystroke as `ActedBefore` and adopt an agent-opened window.
        let new_window_samples = [
            FocusedSample {
                window: Some(77),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10],
            false,
            || {
                let i = idx.get().min(new_window_samples.len() - 1);
                idx.set(i + 1);
                new_window_samples[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |_, _| panic!("must not restore on Unknown"),
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));

        // 1. Overlapping read of `active_user` (10) followed by agent theft (99)
        // must re-sample instead of returning `Kept`, and refuse restoration
        // (`Unknown`) rather than raising stale 10 over a possible switch to B.
        let kept_overlap = [
            FocusedSample {
                window: Some(10),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10],
            false,
            || {
                let i = idx.get().min(kept_overlap.len() - 1);
                idx.set(i + 1);
                kept_overlap[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 2. Calm read of B followed by overlapping confirmation reporting the
        // agent window (99) must NOT record B and later raise B over C.
        let diff_overlap = [
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(diff_overlap.len() - 1);
                idx.set(i + 1);
                diff_overlap[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 3. New standard window X (77) read during input, then existing B (20)
        // calmly, then agent (99) calmly, then inside `make_main_if` X (77) is
        // read calmly with `acted_before = true`: must still return `Unknown`
        // rather than adopting X as `UserSwitched(77)`.
        let new_win_recheck = [
            FocusedSample {
                window: Some(77),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(new_win_recheck.len() - 1);
                idx.set(i + 1);
                new_win_recheck[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 20 }));
        assert!(raised.is_empty());

        // 4. Overlapping read of active user window A (10) followed by calm
        // agent window (99) must NOT authorize raising stale A (user could have
        // switched to B during the overlapping read before the theft).
        let active_overlap_then_agent = [
            FocusedSample {
                window: Some(10),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(active_overlap_then_agent.len() - 1);
                idx.set(i + 1);
                active_overlap_then_agent[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 5. New window X (77) whose CG bounds are not yet listed (`Unlisted`)
        // during input overlap must NOT be recorded in `known_stolen`: when
        // seen again on restore recheck it must return `Unknown` rather than
        // raising stale A (10) over X.
        let unlisted_overlap = [
            FocusedSample {
                window: Some(77),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let mut stolen_hist = Vec::new();
        let mut ambiguous_hist = Vec::new();
        let out = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_hist,
            &mut ambiguous_hist,
            || {
                let i = idx.get().min(unlisted_overlap.len() - 1);
                idx.set(i + 1);
                unlisted_overlap[i]
            },
            |w| {
                if w == 77 {
                    WindowPlacement::Unlisted
                } else {
                    WindowPlacement::AgentDisplay
                }
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());
        assert!(!stolen_hist.contains(&77));
        assert!(ambiguous_hist.contains(&77));

        // 6. Ambiguous new window X (77) observed overlapping input during the
        // immediate check (which settles calmly back on A -> Kept) persists its
        // ambiguity into the post-watch check, so the post-watch check cannot
        // adopt X as UserSwitched(77) or raise X after a later theft.
        let mut stolen_across = Vec::new();
        let mut ambiguous_across = Vec::new();
        let immediate_samples = [
            FocusedSample {
                window: Some(77),
                acted_before: false,
                acted_during_read: true,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(10),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let out1 = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_across,
            &mut ambiguous_across,
            || {
                let i = idx.get().min(immediate_samples.len() - 1);
                idx.set(i + 1);
                immediate_samples[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |_, _| {},
            |_| true,
        );
        assert_eq!(out1, Ok(None));
        assert!(ambiguous_across.contains(&77));

        let post_watch_samples = [
            FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out2 = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_across,
            &mut ambiguous_across,
            || {
                let i = idx.get().min(post_watch_samples.len() - 1);
                idx.set(i + 1);
                post_watch_samples[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out2, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 7. Refreshing an existing guard (`FocusGuard::refresh`) preserves the
        // existing `activity_since` baseline, `user_windows_before` snapshot,
        // `current_user_window`, and theft/ambiguity history across a trailing
        // caret write instead of recapturing.
        let original_at = std::time::Instant::now() - std::time::Duration::from_secs(5);
        let existing = super::FocusGuard {
            beside: super::Beside {
                target: super::WindowTarget {
                    pid: 1,
                    window_id: 99,
                },
                focused: 10,
            },
            current_user_window: std::sync::Arc::new(std::sync::atomic::AtomicU32::new(20)),
            agent_host: None,
            user_windows_before: vec![10, 20],
            activity_since: original_at,
            last_read_started: std::sync::Arc::new(std::sync::Mutex::new(original_at)),
            capture_ambiguous: false,
            known_stolen_new: std::sync::Arc::new(std::sync::Mutex::new(vec![88])),
            known_ambiguous_new: std::sync::Arc::new(std::sync::Mutex::new(vec![77])),
        };
        let mut slot = Some(existing);
        super::FocusGuard::refresh(
            &mut slot,
            super::Beside {
                target: super::WindowTarget {
                    pid: 1,
                    window_id: 99,
                },
                focused: 10,
            },
        );
        let kept = slot.as_ref().unwrap();
        assert_eq!(kept.activity_since, original_at);
        assert_eq!(kept.user_windows_before, vec![10, 20]);
        assert_eq!(
            kept.current_user_window
                .load(std::sync::atomic::Ordering::Relaxed),
            20
        );
        assert_eq!(*kept.known_stolen_new.lock().unwrap(), vec![88]);
        assert_eq!(*kept.known_ambiguous_new.lock().unwrap(), vec![77]);
        assert_eq!(
            super::resolve_capture_live((None, false), None, 10),
            (10, true)
        );

        // 8. New `Unlisted` (or `standard: None`) window X (77) opened after
        // earlier user input (`ActedBefore`, `acted_during_read = false`) and
        // classified `Unknown`, followed by agent window (99) on confirmation
        // read: must record X in `known_ambiguous_new`, set ambiguity, and
        // refuse restoration (`Unknown`) instead of raising stale A (10).
        for placement in [
            WindowPlacement::Unlisted,
            WindowPlacement::UserDisplay { standard: None },
        ] {
            let mut stolen_u = Vec::new();
            let mut ambiguous_u = Vec::new();
            let samples_u = [
                FocusedSample {
                    window: Some(77),
                    acted_before: true,
                    acted_during_read: false,
                    acted_since_prev: false,
                },
                FocusedSample {
                    window: Some(99),
                    acted_before: true,
                    acted_during_read: false,
                    acted_since_prev: false,
                },
            ];
            let idx = Cell::new(0usize);
            let mut raised = Vec::new();
            let out_u = check_and_restore_with_history(
                10,
                99,
                None,
                &[10, 20],
                false,
                &mut stolen_u,
                &mut ambiguous_u,
                || {
                    let i = idx.get().min(samples_u.len() - 1);
                    idx.set(i + 1);
                    samples_u[i]
                },
                |w| {
                    if w == 77 {
                        placement
                    } else {
                        WindowPlacement::AgentDisplay
                    }
                },
                |w, allowed| {
                    if allowed() {
                        raised.push(w);
                    }
                },
                |_| true,
            );
            assert_eq!(out_u, Err(FocusOutcome::Unknown { user_window: 10 }));
            assert!(raised.is_empty());
            assert!(ambiguous_u.contains(&77));
        }

        // 9. Calm read of existing B (20), then user input lands while checking
        // B's placement and focus leaves B for agent window (99)
        // (`acted_since_prev = true`, `acted_during_read = false`): must NOT
        // commit B as `active_user` or raise abandoned B over a newer window C.
        let placement_input = [
            FocusedSample {
                window: Some(20),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: true,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out_p = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(placement_input.len() - 1);
                idx.set(i + 1);
                placement_input[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_p, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 10. Calm initial theft (99), then user input lands while waiting on
        // `make_main_if` before `allowed()` reads (99) again
        // (`acted_since_prev = true`): must refuse restoration (`Unknown`).
        let wait_input = [
            FocusedSample {
                window: Some(99),
                acted_before: false,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: true,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out_w = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(wait_input.len() - 1);
                idx.set(i + 1);
                wait_input[i]
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_w, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 11. Calm initial theft (99), then user input lands while waiting on
        // `make_main_if` before `allowed()` reads a newly discovered agent
        // dialog (88) twice (`sample.acted_since_prev = true`,
        // `after.acted_since_prev = false`): must keep ambiguity and refuse
        // raising stale A (10).
        let wait_new_dialog = [
            FocusedSample {
                window: Some(99),
                acted_before: false,
                acted_during_read: false,
                acted_since_prev: false,
            },
            FocusedSample {
                window: Some(88),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: true,
            },
            FocusedSample {
                window: Some(88),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
        ];
        let idx = Cell::new(0usize);
        let mut raised = Vec::new();
        let out_nd = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || {
                let i = idx.get().min(wait_new_dialog.len() - 1);
                idx.set(i + 1);
                wait_new_dialog[i]
            },
            |w| {
                if w == 88 {
                    WindowPlacement::UserDisplay {
                        standard: Some(false),
                    }
                } else {
                    WindowPlacement::AgentDisplay
                }
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_nd, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 12. Post-watch first sample carries `acted_since_prev = true` from
        // the guard's persisted `last_read_started`: if user switched A -> B
        // during the watch and a delayed theft landed on AGENT (99) before the
        // post-watch check, the check refuses raising stale A (10).
        let mut raised = Vec::new();
        let out_pw = check_and_restore_with(
            10,
            99,
            None,
            &[10, 20],
            false,
            || FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: true,
            },
            |_| WindowPlacement::AgentDisplay,
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_pw, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 13. Post-watch check after Check 1 calmly accepted A -> B (advancing
        // `activity_since` to Check 1's confirmation read): a delayed
        // agent-opened standard window X (77) arriving with ZERO further input
        // (`acted_before = false`, `acted_since_prev = false`) is classified as
        // `Stolen(77)` and restores B (20) rather than adopting X.
        let mut raised = Vec::new();
        let out_delayed = check_and_restore_with(
            20,
            99,
            None,
            &[10, 20],
            false,
            || FocusedSample {
                window: Some(77),
                acted_before: false,
                acted_during_read: false,
                acted_since_prev: false,
            },
            |w| {
                if w == 77 {
                    WindowPlacement::UserDisplay {
                        standard: Some(true),
                    }
                } else {
                    WindowPlacement::AgentDisplay
                }
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |w| w == 20,
        );
        assert_eq!(
            out_delayed,
            Err(FocusOutcome::Stolen {
                took: 77,
                restored: true,
                user_window: 20,
            })
        );
        assert_eq!(raised, vec![20]);

        // 14. Immutable capture baseline + Unknown for brand-new standard windows
        // after ANY user input since capture:
        // (a) After a user switch A -> B (with or without a Cmd+N before retry,
        //     during placement lookup, or during watch), `activity_since` remains
        //     `captured_at`, so a brand-new standard window X (77) during watch
        //     sees `acted_before = true` and resolves to `Err(FocusOutcome::Unknown)`:
        //     it NEVER raises B over a user's Cmd+N window AND NEVER silently
        //     accepts a delayed agent-opened standard window as `Ok(UserSwitched)`.
        let mut stolen_14 = Vec::new();
        let mut ambiguous_14 = Vec::new();
        let mut raised = Vec::new();
        let out_14 = check_and_restore_with_history(
            20,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_14,
            &mut ambiguous_14,
            || FocusedSample {
                window: Some(77),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |w| w == 20,
        );
        assert_eq!(out_14, Err(FocusOutcome::Unknown { user_window: 20 }));
        assert!(raised.is_empty());
        assert!(ambiguous_14.contains(&77));

        // 15. Intervening `Kept` check with `acted_since_prev: true` must NOT
        // advance `last_read_started`, AND a subsequent known-agent check with
        // `acted_before: true` (even if `acted_since_prev: false`) must NOT
        // raise stale A over an in-flight user window switch B.
        let t0 = std::time::Instant::now() - std::time::Duration::from_secs(2);
        let t1 = std::time::Instant::now();
        let mut last = t0;
        super::advance_last_read_started(&mut last, t1, true, false);
        assert_eq!(last, t0, "acted_since_prev must keep previous baseline");
        super::advance_last_read_started(&mut last, t1, false, true);
        assert_eq!(last, t0, "acted_during_read must keep previous baseline");
        super::advance_last_read_started(&mut last, t1, false, false);
        assert_eq!(
            last, t1,
            "calm read with no user input may advance baseline"
        );

        let mut stolen_15 = Vec::new();
        let mut ambiguous_15 = Vec::new();
        // Check 1: user clicked B during AXValue readback, AX still reads A -> Kept.
        let out_15a = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_15,
            &mut ambiguous_15,
            || FocusedSample {
                window: Some(10),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: true,
            },
            |_| WindowPlacement::UserDisplay {
                standard: Some(true),
            },
            |_, _| panic!("Kept must not restore"),
            |_| true,
        );
        assert_eq!(out_15a, Ok(None));
        // Check 2: B settled and trailing caret write stole focus to AGENT (99).
        // Even if `acted_since_prev` were false, preserved `acted_before: true`
        // refuses raising stale A (10).
        let mut raised = Vec::new();
        let out_15b = check_and_restore_with_history(
            10,
            99,
            None,
            &[10, 20],
            false,
            &mut stolen_15,
            &mut ambiguous_15,
            || FocusedSample {
                window: Some(99),
                acted_before: true,
                acted_during_read: false,
                acted_since_prev: false,
            },
            |_| WindowPlacement::AgentDisplay,
            |w, allowed| {
                if allowed() {
                    raised.push(w);
                }
            },
            |_| true,
        );
        assert_eq!(out_15b, Err(FocusOutcome::Unknown { user_window: 10 }));
        assert!(raised.is_empty());

        // 16. `tab` checks focus again AFTER reading the focused element's frame
        // so async focus theft during `ax::frame` is never reported as success.
        let frame_read = Cell::new(false);
        let focus_checked = Cell::new(false);
        let got: Result<Result<(f64, f64), super::WriteError>, &str> = super::finish_tab_with(
            &|| false,
            || {
                assert!(!focus_checked.get());
                frame_read.set(true);
                (12.0, 34.0)
            },
            || {
                assert!(frame_read.get(), "check_focus must run after ax::frame");
                focus_checked.set(true);
                Err("stolen-during-frame-read")
            },
        );
        assert!(frame_read.get());
        assert!(focus_checked.get());
        assert_eq!(got, Err("stolen-during-frame-read"));
    }
}
