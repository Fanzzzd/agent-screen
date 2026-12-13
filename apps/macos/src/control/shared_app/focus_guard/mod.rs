use super::{Beside, ControlError, WindowTarget, ax, names, off, title_of};
use gpui::AsyncApp;
use std::future::Future;
use std::time::{Duration, Instant};

mod focus_restore;
#[cfg(test)]
use focus_restore::check_and_restore_with;
use focus_restore::check_and_restore_with_history;

#[cfg(test)]
mod tests;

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
pub(super) struct FocusGuard {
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
    pub(super) fn refresh(slot: &mut Option<Self>, b: Beside) {
        if slot.is_none() {
            *slot = Some(Self::capture(b));
        }
    }

    pub(super) fn capture(b: Beside) -> Self {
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

    /// Thefts and ambiguous windows a check found stay known to the next one.
    fn remember(&self, known_stolen: Vec<u32>, known_ambiguous: Vec<u32>) {
        let mut stolen = self
            .known_stolen_new
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for w in known_stolen {
            if !stolen.contains(&w) {
                stolen.push(w);
            }
        }
        let mut ambiguous = self
            .known_ambiguous_new
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for w in known_ambiguous {
            if !ambiguous.contains(&w) {
                ambiguous.push(w);
            }
        }
    }

    pub(super) fn check_sync(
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
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let mut known_ambiguous = self
            .known_ambiguous_new
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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
            || read_focus(pid, activity_since, &last_read_started),
            |w| placement_of(pid, w),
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
            |target_user| confirm_focused(pid, target_user, stopped),
        );
        if stopped() {
            return Err(stopped_err());
        }
        self.remember(known_stolen, known_ambiguous);
        match outcome {
            Ok(Some(new_user_window)) => {
                self.current_user_window
                    .store(new_user_window, std::sync::atomic::Ordering::Relaxed);
                return Ok(());
            }
            Ok(None) => return Ok(()),
            Err(
                FocusOutcome::Stolen { user_window, .. } | FocusOutcome::Unknown { user_window },
            ) => {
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
                let took_name = if took == self.beside.target.window_id {
                    format!("your window {}", n.agent)
                } else {
                    format!("its window {}", title_of(took))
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

/// What the agent is told when the app moved focus off the user's window.
fn focus_stolen_message(what: &str, app: &str, user: &str, took: &str, restored: bool) -> String {
    let after = if restored {
        format!("so Agent Screen gave it back to {user}")
    } else {
        format!("and Agent Screen could not give focus back to {user}")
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
pub(super) async fn check_focus(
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
pub(super) async fn check_around<T, E, Fut>(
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

/// One read of the app's focused window, with whether the user's keys or
/// clicks overlapped it.
fn read_focus(
    pid: i32,
    activity_since: Instant,
    last_read_started: &std::sync::Mutex<Instant>,
) -> FocusedSample {
    // Capture `read_started` BEFORE querying `acted_since_prev` so
    // the `[prev, ...]` and `[read_started, ...]` intervals overlap
    // with zero gap, and only advance `last_read_started` when no
    // user input was observed in `[prev, end_of_read]`.
    let read_started = Instant::now();
    let prev = *last_read_started
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let acted_before = user_key_or_click_since(activity_since);
    let acted_since_prev = user_key_or_click_since(prev);
    let window = ax::strict_focused_window_or_sheet_id(pid);
    let acted_during_read = user_key_or_click_since(read_started);
    {
        let mut slot = last_read_started
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        advance_last_read_started(&mut slot, read_started, acted_since_prev, acted_during_read);
    }
    FocusedSample {
        window,
        acted_before,
        acted_during_read,
        acted_since_prev,
    }
}

/// Where a window sits, as far as accessibility and the window list say.
fn placement_of(pid: i32, w: u32) -> WindowPlacement {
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
}

/// Whether `target_user` has focus within 100 ms of the restoring write.
fn confirm_focused(pid: i32, target_user: u32, stopped: &dyn Fn() -> bool) -> bool {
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
}
