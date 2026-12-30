use super::borrow::{SetupStop, sleep_watching};
use super::bounded::BoundedOp;
use super::source::{Source, restore_source_if_still};
use crate::mac::{app, ax};
use crate::model::WindowTarget;
use agent_screen_model::ime::handback_confirmed;
use objc2_core_foundation::CFBoolean;
use std::thread;
use std::time::{Duration, Instant};

/// After the user's app comes back to the front, wait this long before
/// replaying keys an armed hold kept, so the caret is back.
const REPLAY_SETTLE: Duration = Duration::from_millis(200);

/// The user's front app and focused/main window saved before a borrow takes
/// keyboard focus.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct SavedFront {
    pub(super) pid: Option<i32>,
    pub(super) window: Option<u32>,
    pub(super) main: Option<u32>,
}

pub(super) fn save_front() -> SavedFront {
    let pid = app::frontmost_pid();
    let theirs = pid.filter(|&p| p != crate::num::own_pid());
    let window = theirs.and_then(ax::focused_window_id);
    let main = theirs.and_then(|p| {
        let app = ax::application(p);
        // SAFETY: `app` is a live AX application element; the call only sets a timeout on it.
        unsafe { app.set_messaging_timeout(0.1) };
        ax::window_id(&*ax::element_attribute(&app, "AXMainWindow")?)
    });
    SavedFront { pid, window, main }
}

fn restore_allowed(hold_id: Option<crate::mac::armed_hold::LockId>, deadline: Instant) -> bool {
    Instant::now() < deadline
        && hold_id.is_none_or(|id| crate::mac::armed_hold::within_hold_budget(id, deadline))
}

fn restore_saved_windows(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    deadline: Instant,
    hold_id: Option<crate::mac::armed_hold::LockId>,
    cancelled: &dyn Fn() -> bool,
) {
    let theirs = |w: &u32| front != target.pid || *w != target.window_id;
    return_windows_while(
        front,
        saved.main.filter(theirs),
        saved.window.filter(|w| Some(*w) != saved.main && theirs(w)),
        &|| !cancelled() && restore_allowed(hold_id, deadline),
    );
}

/// Make the user's window `main` of app `front` main again, then focus
/// `focused`, a panel apart from it: a panel can't become main but can take
/// focus. `ok` is asked again right before each write, after finding the
/// window and waiting for the app's turn.
pub(in crate::mac) fn return_windows_while(
    front: i32,
    main: Option<u32>,
    focused: Option<u32>,
    ok: &dyn Fn() -> bool,
) {
    let target = |window_id| WindowTarget {
        pid: front,
        window_id,
    };
    let left_behind = return_windows_with(
        main,
        focused,
        |w, ok| ax::make_main_if(target(w), ok),
        |w, name, ok| {
            ax::window_element(target(w)).is_some_and(|w| {
                ax::set_attribute_if(&w, name, CFBoolean::new(true), ok).unwrap_or(false)
            })
        },
        ok,
    );
    for window in left_behind {
        tracing::info!("front: window {window} of pid {front} did not get its place back");
    }
}

/// Which of the windows stay as they are. `make_main` and `write` ask their
/// last argument once they are done waiting.
pub(super) fn return_windows_with(
    main: Option<u32>,
    focused: Option<u32>,
    make_main: impl Fn(u32, &dyn Fn() -> bool) -> bool,
    write: impl Fn(u32, &str, &dyn Fn() -> bool) -> bool,
    ok: &dyn Fn() -> bool,
) -> Vec<u32> {
    let main = main.filter(|&w| !make_main(w, ok));
    let focused = focused.filter(|&w| !write(w, "AXFocused", ok) && !write(w, "AXMain", ok));
    main.into_iter().chain(focused).collect()
}

/// Sample focus state for hand-back confirmation so a slow per-app window
/// query cannot mask another app or non-activating panel taking global
/// keyboard focus during the query: checks global focus before the window
/// read, reads the window, then reads frontmost and global focus AFTER the
/// window read completes.
pub(crate) fn read_handback_focus_with(
    saved_pid: Option<i32>,
    our_pid: i32,
    read_window: impl FnOnce(i32) -> Option<u32>,
    mut read_front: impl FnMut() -> Option<i32>,
    mut read_focused_app: impl FnMut() -> Option<i32>,
) -> (Option<i32>, Option<i32>, Option<u32>) {
    let focused_before = read_focused_app();
    if saved_pid.is_none() || focused_before != saved_pid {
        return (read_front(), focused_before, None);
    }
    let focused_window_now = saved_pid.filter(|&p| p != our_pid).and_then(read_window);
    let front_now = read_front();
    let focused_app_now = read_focused_app();
    (front_now, focused_app_now, focused_window_now)
}

pub(super) fn finish_borrow_hold(id: crate::mac::armed_hold::LockId, confirmed: bool) -> bool {
    crate::mac::armed_hold::unlock_id(id);
    confirmed
}

pub(super) fn handback_confirmed_now(saved: SavedFront, target: WindowTarget) -> bool {
    let our_pid = crate::num::own_pid();
    let (front_now, focused_app_now, focused_window_now) = read_handback_focus_with(
        saved.pid,
        our_pid,
        ax::focused_window_id,
        app::frontmost_pid,
        ax::focused_app_pid,
    );
    let confirmed = handback_confirmed(
        saved.pid,
        saved.window,
        target.pid,
        target.window_id,
        front_now,
        focused_app_now,
        focused_window_now,
    );
    if !confirmed {
        tracing::warn!(
            "ime: hand-back couldn't confirm saved front {saved:?} (front_now={front_now:?}, focused_app_now={focused_app_now:?}, focused_window_now={focused_window_now:?}, target={target:?})"
        );
    }
    confirmed
}

/// Core hand-back and armed-hold release choreography, separated from OS
/// calls so same-PID window restoration, global focus-owner verification,
/// and failed-confirmation key dropping are unit-tested directly.
#[expect(
    clippy::too_many_arguments,
    reason = "handback helper accepts injected focus, confirmation, and key-drop hooks for unit tests"
)]
pub(super) fn complete_handback_with(
    saved: SavedFront,
    target: WindowTarget,
    held: bool,
    mut restore_windows: impl FnMut(i32, SavedFront, WindowTarget),
    mut bring_front: impl FnMut(i32),
    mut wait_for_focus_back: impl FnMut(i32, Option<u32>),
    mut clear_holding: impl FnMut(),
    mut restore_source: impl FnMut(),
    mut read_front_and_focused: impl FnMut(Option<i32>) -> (Option<i32>, Option<i32>, Option<u32>),
    mut finish_hold: impl FnMut(bool) -> bool,
) -> bool {
    if let Some(front) = saved.pid {
        restore_windows(front, saved, target);
        bring_front(front);
        let want_window = saved
            .window
            .filter(|&w| front != target.pid || w != target.window_id);
        wait_for_focus_back(front, want_window);
    }
    clear_holding();
    restore_source();
    let (front_now, focused_app_now, focused_window_now) = read_front_and_focused(saved.pid);
    let confirmed = handback_confirmed(
        saved.pid,
        saved.window,
        target.pid,
        target.window_id,
        front_now,
        focused_app_now,
        focused_window_now,
    );
    if held {
        finish_hold(confirmed)
    } else {
        confirmed
    }
}

pub(super) fn unconfirmed_handback_suffix(restored: bool) -> &'static str {
    if restored {
        ""
    } else {
        "; the user's previous app couldn't be confirmed back in front"
    }
}

/// Wait up to 500 ms for hand-back to complete, requiring BOTH `frontmost_pid`
/// and AX focus (plus the saved window when known) so the wait never exits
/// early while `frontmost_pid` is still catching up to AX focus.
pub(super) fn wait_for_handback_with(
    saved: SavedFront,
    target: WindowTarget,
    mut read_focus: impl FnMut() -> (Option<i32>, Option<i32>, Option<u32>),
    mut retry_windows: impl FnMut(),
    mut sleep: impl FnMut(Duration),
    mut elapsed: impl FnMut() -> Duration,
) -> bool {
    let mut retried = false;
    while elapsed() < Duration::from_millis(500) {
        let (front_now, focused_app_now, focused_window_now) = read_focus();
        let ready = if saved.window.is_some() {
            handback_confirmed(
                saved.pid,
                saved.window,
                target.pid,
                target.window_id,
                front_now,
                focused_app_now,
                focused_window_now,
            )
        } else {
            front_now == saved.pid && focused_app_now == saved.pid
        };
        if ready {
            return true;
        }
        if !retried && elapsed() >= Duration::from_millis(200) {
            retried = true;
            retry_windows();
        }
        sleep(Duration::from_millis(20));
    }
    false
}

/// Emergency non-blocking hand-off when an armed hold expired (either before
/// entering restoration OR mid-restoration, including when Agent Screen itself
/// was the saved front app) while the agent's app still owns frontmost focus.
/// Never runs once Takeover has cancelled the borrow. Rechecks same-PID
/// focused window INSIDE `give_front_if`'s guard so a user switching windows
/// in that PID during lock acquisition is never overridden.
#[expect(
    clippy::too_many_arguments,
    reason = "emergency handback helper accepts injected activation and wait hooks for unit tests"
)]
pub(super) fn emergency_handback_with(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    cancelled: &dyn Fn() -> bool,
    mut frontmost_pid: impl FnMut() -> Option<i32>,
    mut focused_window_id: impl FnMut(i32) -> Option<u32>,
    mut give_front_if: impl FnMut(i32, u32, &mut dyn FnMut() -> bool) -> bool,
    mut activate_if: impl FnMut(i32, &mut dyn FnMut() -> bool) -> bool,
) {
    if cancelled() || frontmost_pid() != Some(target.pid) {
        return;
    }
    if let Some(win) = saved
        .window
        .filter(|&w| front != target.pid || w != target.window_id)
    {
        let mut allowed = || {
            !cancelled()
                && frontmost_pid() == Some(target.pid)
                && (front != target.pid || focused_window_id(target.pid) == Some(target.window_id))
                && frontmost_pid() == Some(target.pid)
                && !cancelled()
        };
        let _ = give_front_if(front, win, &mut allowed);
    }
    if front != target.pid {
        let mut allowed = || !cancelled() && frontmost_pid() == Some(target.pid);
        let _ = activate_if(front, &mut allowed);
    }
}

fn emergency_handback(
    front: i32,
    saved: SavedFront,
    target: WindowTarget,
    cancelled: &dyn Fn() -> bool,
) {
    emergency_handback_with(
        front,
        saved,
        target,
        cancelled,
        app::frontmost_pid,
        ax::focused_window_id,
        |pid, win, allowed| crate::mac::input::give_front_if(pid, win, allowed),
        |pid, allowed| app::activate_if(pid, allowed),
    );
}

/// Put the user's front app and window back (unless Takeover cancelled this
/// display), restore their input source if our temporary source is still
/// active, and release any armed hold only once global keyboard focus and
/// window ownership are confirmed. Returns whether hand-back was confirmed.
pub(super) fn give_back(
    saved: SavedFront,
    target: WindowTarget,
    source: Option<(&Source, &str)>,
    hold_id: Option<crate::mac::armed_hold::LockId>,
    cancelled: &std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
) -> bool {
    let our_pid = crate::num::own_pid();
    let hand = HandBack {
        saved,
        target,
        hold_id,
        cancelled,
        our_pid,
        before_restore: app::frontmost_pid(),
        returned_at: std::cell::Cell::new(None),
        focus_reader: std::cell::RefCell::new(BoundedOp::new(Box::new(move || {
            read_handback_focus_with(
                saved.pid,
                our_pid,
                ax::focused_window_id,
                app::frontmost_pid,
                ax::focused_app_pid,
            )
        }))),
    };
    let confirmed = complete_handback_with(
        saved,
        target,
        hold_id.is_some(),
        |front, _, _| hand.restore_windows(front),
        |front| hand.bring_front(front),
        |_front, _want| hand.wait_for_focus_back(),
        || super::set_holding(0),
        || {
            if let Some((before, wanted_id)) = source {
                restore_source_if_still(before, wanted_id);
            }
        },
        |_pid| hand.read_focus(),
        |confirmed| hand.finish_hold(confirmed),
    );
    if !confirmed && !hand.cancelled() {
        tracing::warn!(
            "ime: hand-back couldn't confirm saved front {saved:?} for target {target:?}; held key downs dropped if armed"
        );
    }
    confirmed
}

type FocusRead = (Option<i32>, Option<i32>, Option<u32>);

struct HandBack<'a> {
    saved: SavedFront,
    target: WindowTarget,
    hold_id: Option<crate::mac::armed_hold::LockId>,
    cancelled: &'a std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
    our_pid: i32,
    /// The front app when the hand-back began.
    before_restore: Option<i32>,
    /// When the user's app was last confirmed back in front.
    returned_at: std::cell::Cell<Option<Instant>>,
    focus_reader: std::cell::RefCell<BoundedOp<FocusRead, Box<dyn FnMut() -> FocusRead + Send>>>,
}

impl HandBack<'_> {
    fn cancelled(&self) -> bool {
        (self.cancelled)()
    }

    fn hold_deadline(&self, margin_ms: u64, fallback: Duration) -> Option<Instant> {
        let Some(id) = self.hold_id else {
            return Some(Instant::now() + fallback);
        };
        match crate::mac::armed_hold::hold_budget(id) {
            crate::mac::armed_hold::HoldBudget::Until(dl) => Some(
                dl.checked_sub(Duration::from_millis(margin_ms))
                    .unwrap_or(dl),
            ),
            crate::mac::armed_hold::HoldBudget::Ended => None,
        }
    }

    fn hold_spent(&self, margin_ms: u64, fallback: Duration) -> bool {
        self.hold_deadline(margin_ms, fallback)
            .is_none_or(|dl| !restore_allowed(self.hold_id, dl))
    }

    fn put_front_back(&self, front: i32, deadline: Instant) {
        let (target, hold_id) = (self.target, self.hold_id);
        if let Some(win) = self
            .saved
            .window
            .filter(|&w| front != target.pid || w != target.window_id)
        {
            let _ = crate::mac::input::give_front_if(front, win, || {
                !self.cancelled() && restore_allowed(hold_id, deadline)
            });
        }
        if !self.cancelled() && front != target.pid && app::frontmost_pid() != Some(front) {
            let _ = app::activate_if(front, || {
                !self.cancelled() && restore_allowed(hold_id, deadline)
            });
        }
    }

    fn restore_windows(&self, front: i32) {
        if self.cancelled() {
            return;
        }
        let (saved, target, hold_id) = (self.saved, self.target, self.hold_id);
        if let Some(ax_deadline) = self.hold_deadline(300, Duration::from_millis(400))
            && restore_allowed(hold_id, ax_deadline)
            && front != self.our_pid
        {
            self.put_front_back(front, ax_deadline);
            if !self.cancelled() && restore_allowed(hold_id, ax_deadline) {
                let cancel_worker = std::sync::Arc::clone(self.cancelled);
                let mut restorer = BoundedOp::new(move || {
                    restore_saved_windows(
                        front,
                        saved,
                        target,
                        ax_deadline,
                        hold_id,
                        &*cancel_worker,
                    );
                });
                let _ = restorer.run_until(ax_deadline);
            }
        }
        // If the hold already expired BEFORE entering OR expired DURING
        // normal restoration above (including when `front == our_pid`
        // deferred activation to the next step), run emergency non-blocking
        // hand-off while the agent app still owns frontmost focus.
        if !self.cancelled()
            && hold_id.is_some()
            && self.hold_spent(300, Duration::from_millis(400))
        {
            emergency_handback(front, saved, target, &**self.cancelled);
        }
    }

    fn bring_front(&self, front: i32) {
        if self.cancelled() {
            return;
        }
        let (saved, target, hold_id) = (self.saved, self.target, self.hold_id);
        if front != target.pid || app::frontmost_pid() != Some(front) {
            if let Some(dl) = self.hold_deadline(250, Duration::from_secs(1))
                && restore_allowed(hold_id, dl)
            {
                return_front_before(front, dl, hold_id, self.cancelled);
                if app::frontmost_pid() == Some(front) {
                    self.returned_at.set(Some(Instant::now()));
                }
            }
            // If hold expired before or during `return_front_before`
            // (including when Agent Screen itself was `front`), fall
            // through to emergency hand-off instead of stranding the agent
            // app in front.
            if !self.cancelled()
                && hold_id.is_some()
                && app::frontmost_pid() == Some(target.pid)
                && self.hold_spent(250, Duration::from_secs(1))
            {
                emergency_handback(front, saved, target, &**self.cancelled);
            }
        }
    }

    fn wait_for_focus_back(&self) {
        if self.cancelled() {
            return;
        }
        let (saved, target, hold_id) = (self.saved, self.target, self.hold_id);
        let start = Instant::now();
        let ready = wait_for_handback_with(
            saved,
            target,
            || {
                if self.cancelled() {
                    return (None, None, None);
                }
                let Some(dl) = self.hold_deadline(200, Duration::from_millis(500)) else {
                    return (None, None, None);
                };
                self.focus_reader
                    .borrow_mut()
                    .run_until(dl)
                    .unwrap_or((None, None, None))
            },
            || {
                if !self.cancelled()
                    && let Some(dl) = self.hold_deadline(200, Duration::from_millis(500))
                    && restore_allowed(hold_id, dl)
                    && let Some(front) = saved.pid.filter(|&p| p != self.our_pid)
                {
                    self.put_front_back(front, dl);
                }
            },
            thread::sleep,
            || {
                if self.cancelled() {
                    return Duration::from_millis(500);
                }
                match self.hold_deadline(200, Duration::from_millis(500)) {
                    Some(dl) if Instant::now() < dl => start.elapsed(),
                    _ => Duration::from_millis(500),
                }
            },
        );
        // If focus was still unconfirmed when the hold expired during the
        // final wait, attempt non-blocking emergency handback before
        // finishing so the agent app isn't left in front.
        if !ready
            && !self.cancelled()
            && hold_id.is_some()
            && let Some(front) = saved.pid
            && self.hold_spent(200, Duration::from_millis(500))
        {
            emergency_handback(front, saved, target, &**self.cancelled);
        }
    }

    fn read_focus(&self) -> FocusRead {
        let (saved, target) = (self.saved, self.target);
        if self.cancelled() {
            return (None, None, None);
        }
        if self.hold_id.is_some()
            && let Some(at) = self.returned_at.get()
            && self.before_restore != saved.pid
            && let Some(dl) = self.hold_deadline(150, REPLAY_SETTLE)
        {
            let left = REPLAY_SETTLE
                .saturating_sub(at.elapsed())
                .min(dl.saturating_duration_since(Instant::now()));
            if !left.is_zero() {
                let _ = sleep_watching(left, || self.cancelled().then_some(SetupStop::Cancelled));
            }
        }
        if self.cancelled() {
            return (None, None, None);
        }
        let Some(dl) = self.hold_deadline(100, Duration::from_millis(500)) else {
            if let Some(front) = saved.pid {
                emergency_handback(front, saved, target, &**self.cancelled);
            }
            return (None, None, None);
        };
        self.focus_reader
            .borrow_mut()
            .run_until(dl)
            .unwrap_or((None, None, None))
    }

    fn finish_hold(&self, confirmed: bool) -> bool {
        if let Some(id) = self.hold_id {
            if self.cancelled() {
                crate::mac::armed_hold::unlock_id(id);
                false
            } else {
                finish_borrow_hold(id, confirmed)
            }
        } else {
            confirmed
        }
    }
}

/// Bring the user's app `front` back to the front strictly before `deadline`
/// (while `hold_id` has not expired and Takeover has not cancelled), issuing
/// non-blocking `app::activate_if` first and bounding the `AXFrontmost` write
/// through `BoundedOp` + `ax::set_attribute_if` so neither activation nor a
/// delayed AX IPC can move focus after the armed hold releases the user's
/// input or Takeover begins.
fn return_front_before(
    front: i32,
    deadline: Instant,
    hold_id: Option<crate::mac::armed_hold::LockId>,
    cancelled: &std::sync::Arc<dyn Fn() -> bool + Send + Sync>,
) {
    if cancelled() {
        return;
    }
    let _ = app::activate_if(front, || !cancelled() && restore_allowed(hold_id, deadline));
    if cancelled() || app::frontmost_pid() == Some(front) || !restore_allowed(hold_id, deadline) {
        return;
    }
    let cancel_worker = std::sync::Arc::clone(cancelled);
    let mut setter = BoundedOp::new(move || {
        ax::set_attribute_if(
            &ax::application(front),
            "AXFrontmost",
            CFBoolean::new(true),
            || !cancel_worker() && restore_allowed(hold_id, deadline),
        )
        .unwrap_or(false)
    });
    let _ = setter.run_until(deadline);
    let asked = Instant::now();
    let mut retried = false;
    while !cancelled() && app::frontmost_pid() != Some(front) && restore_allowed(hold_id, deadline)
    {
        if !retried && asked.elapsed() > Duration::from_millis(120) {
            retried = true;
            if !app::activate_if(front, || !cancelled() && restore_allowed(hold_id, deadline)) {
                break;
            }
        }
        let step =
            Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now()));
        if step.is_zero() {
            break;
        }
        thread::sleep(step);
    }
}

/// Bring the user's app `front` back to the front, waiting up to 1 s, but
/// stop waiting once `stop` says so, as when the user acts: then what they
/// did stands. Some apps, Electron ones and
/// Dia, take `AXFrontmost` and stay behind; `NSRunningApplication` brings
/// those.
pub(crate) fn return_front_unless(front: i32, stop: impl Fn() -> bool) {
    if stop() {
        return;
    }
    if app::ask_front_if(front, || !stop()).is_none() && stop() {
        return;
    }
    let asked = Instant::now();
    let mut fallback = false;
    while app::frontmost_pid() != Some(front) && asked.elapsed() < Duration::from_secs(1) {
        if stop() {
            return;
        }
        if !fallback && asked.elapsed() > Duration::from_millis(200) {
            fallback = true;
            tracing::debug!("front: pid {front} ignored AXFrontmost; activating it");
            if !app::activate_if(front, || !stop()) {
                // It quit, or macOS refused: waiting won't change that.
                break;
            }
        }
        thread::sleep(Duration::from_millis(20));
    }
    if app::frontmost_pid() != Some(front) && !stop() {
        tracing::warn!("front: pid {front} didn't come back to the front");
    }
}
