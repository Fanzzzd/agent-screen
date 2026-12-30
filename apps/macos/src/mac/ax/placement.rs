mod batch;

use super::actions::{with_moves_direct, with_moves_direct_if};
use super::ffi::{
    application, attribute, elements_attribute, set_attribute_answer_if, string_attribute,
    try_elements_attribute, window_id,
};
use super::set_size;
use super::window::{
    ax_value, set_position, set_position_if, set_size_if, size_value, window_element,
};
use crate::model::{Rect, WindowTarget};
use agent_screen_model::claims::MoveClaim;
use objc2_application_services::{AXError, AXUIElement, AXValue, AXValueType};
use objc2_core_foundation::{CFRetained, CFString, CGPoint, CGSize};

#[derive(Debug, thiserror::Error)]
pub(crate) enum MoveError {
    #[error("no such window")]
    NoWindow,
    #[error("the app rejected the change")]
    Rejected,
    /// macOS reports the screen as locked, so Accessibility refuses window
    /// queries and moves (#423).
    #[error("the screen is locked; unlock the Mac and retry")]
    ScreenLocked,
    /// The screen is unlocked, yet macOS `notifyd` lock-shield flags are stuck
    /// non-zero (for example after a WindowServer restart while locked), so
    /// AppKit Accessibility refuses to vend or move windows until the Mac is
    /// locked and unlocked once (#423).
    #[error(
        "macOS Accessibility is blocked by a stuck lock-screen shield while unlocked (often after a WindowServer restart); lock and unlock the Mac once (Control-Command-Q) to restore Accessibility"
    )]
    LockShieldStuck,
    /// The display ended or entered Takeover before the AX write ran.
    #[error("the display ended")]
    Cancelled,
    /// Sent off the Agent Displays, the window is still on one. It stays
    /// claimed there.
    #[error("the window is still on an Agent Display")]
    StillOnAgentDisplay,
    /// The other window manager did not acknowledge the claim before the move.
    #[error("the window manager did not confirm its claim: {0}")]
    ClaimNotApplied(String),
}

impl MoveError {
    fn lock_message(self) -> Option<&'static str> {
        match self {
            Self::ScreenLocked => Some("the screen is locked; unlock the Mac and retry"),
            Self::LockShieldStuck => Some(
                "macOS Accessibility is blocked by a stuck lock-screen shield while unlocked (often after a WindowServer restart); lock and unlock the Mac once (Control-Command-Q) to restore Accessibility",
            ),
            _ => None,
        }
    }
}

/// Human-readable reason when macOS Accessibility is blocked by a locked screen
/// or a sustained stuck lock-screen shield (#423). Blocking: a suspected
/// stuck shield waits up to 300 ms to confirm. Viewer input and background
/// tidies skip this check. Hidden-app placement also checks the shield
/// before a SkyLight transaction, since it bypasses `AXPosition`.
pub(crate) fn lock_shield_error_message() -> Option<&'static str> {
    lock_shield_move_error().and_then(MoveError::lock_message)
}

fn lock_shield_move_error() -> Option<MoveError> {
    match crate::mac::cg::lock_shield_state() {
        agent_screen_model::diagnostics::LockShieldState::Clear => None,
        agent_screen_model::diagnostics::LockShieldState::ScreenLocked => {
            Some(MoveError::ScreenLocked)
        }
        agent_screen_model::diagnostics::LockShieldState::StuckShield { .. } => {
            Some(MoveError::LockShieldStuck)
        }
    }
}

pub(crate) fn move_into(target: WindowTarget, bounds: Rect) -> Result<(), MoveError> {
    move_into_if(target, bounds, || true)
}

/// Like `move_into`, re-checking `still_valid()` after AX window lookup and
/// after App Turn acquisition immediately before each `AXPosition`/`AXSize`
/// mutation so an ended display or Takeover never moves a window.
pub(crate) fn move_into_if(
    target: WindowTarget,
    bounds: Rect,
    still_valid: impl Fn() -> bool,
) -> Result<(), MoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    // A removed display has empty bounds; the window would land in a
    // corner of the main screen.
    if bounds.width <= 80.0 || bounds.height <= 80.0 {
        return Err(MoveError::Rejected);
    }
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    move_element_into_if(&window, bounds, &still_valid)
}

/// Outcome of moving every eligible `AXWindow` of a process into `bounds`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct MoveAllOutcome {
    /// Window IDs of eligible `AXWindow` elements that moved successfully.
    pub(crate) moved: Vec<u32>,
    /// Eligible `AXWindow` elements whose move failed.
    pub(crate) failed: usize,
    /// Eligible `AXWindow` elements that sit in `bounds` but have no window ID:
    /// `AppKit` makes a deferred window only once its app shows.
    pub(crate) unmade: usize,
    /// Elements in `AXWindows` whose `AXRole` could not be read yet.
    pub(crate) undescribed: usize,
    /// Eligible or unidentified `AXWindow` elements outside the verified
    /// `allowed` set. Non-zero blocks process-wide unhide so excluded windows
    /// cannot be exposed on the user's screen.
    pub(crate) unapproved: usize,
    /// True when `still_valid()` turned false and cancelled placement.
    pub(crate) cancelled: bool,
}

impl MoveAllOutcome {
    /// True only when at least one eligible window moved and no window failed,
    /// is still to be made, stayed undescribed, sat outside the verified allowed set, or was
    /// cancelled.
    pub(crate) fn is_complete(&self) -> bool {
        !self.cancelled
            && self.failed == 0
            && self.unmade == 0
            && self.undescribed == 0
            && self.unapproved == 0
            && !self.moved.is_empty()
    }

    /// True when `AXWindows` exposed any moved, failed, unmade, undescribed,
    /// or unapproved window.
    pub(crate) fn saw_window(&self) -> bool {
        self.failed > 0
            || self.unmade > 0
            || self.undescribed > 0
            || self.unapproved > 0
            || !self.moved.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllowedWindowCheck {
    Allow,
    IgnoreNonWindow,
    Undescribed,
    Unapproved,
}

fn classify_allowed_window(
    role: Option<&str>,
    id: Option<u32>,
    allowed: &std::collections::HashSet<u32>,
) -> AllowedWindowCheck {
    match role {
        Some("AXWindow") => match id {
            Some(wid) if allowed.contains(&wid) => AllowedWindowCheck::Allow,
            _ => AllowedWindowCheck::Unapproved,
        },
        Some(_) => AllowedWindowCheck::IgnoreNonWindow,
        None => AllowedWindowCheck::Undescribed,
    }
}

/// Move every window of `pid` into `bounds`, re-checking `still_valid()` before
/// each window and before each AX write so an ended display or Takeover never
/// moves a window.
pub(crate) fn move_all_into_if(
    pid: i32,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
) -> MoveAllOutcome {
    move_filtered_into_if(pid, bounds, None, still_valid)
}

/// Move only windows of `pid` whose window ID is listed in `allowed` into
/// `bounds`, requiring complete coverage of all current eligible `AXWindow`
/// elements. If any eligible `AXWindow` is outside `allowed`, lacks a window
/// ID, or has an unreadable `AXRole`, fails closed without moving or marking
/// complete so process-wide unhide cannot expose unapproved windows.
pub(crate) fn move_selected_into_if(
    pid: i32,
    bounds: Rect,
    allowed: &std::collections::HashSet<u32>,
    still_valid: &dyn Fn() -> bool,
) -> MoveAllOutcome {
    move_filtered_into_if(pid, bounds, Some(allowed), still_valid)
}

fn move_filtered_into_if(
    pid: i32,
    bounds: Rect,
    allowed: Option<&std::collections::HashSet<u32>>,
    still_valid: &dyn Fn() -> bool,
) -> MoveAllOutcome {
    if !still_valid() {
        return MoveAllOutcome {
            cancelled: true,
            ..MoveAllOutcome::default()
        };
    }
    let mut windows = elements_attribute(&application(pid), "AXWindows");
    if !still_valid() {
        return MoveAllOutcome {
            cancelled: true,
            ..MoveAllOutcome::default()
        };
    }
    if let Some(allowed) = allowed {
        let mut selected = Vec::with_capacity(windows.len());
        let mut undescribed = 0usize;
        let mut unapproved = 0usize;
        for w in windows {
            if !still_valid() {
                return MoveAllOutcome {
                    cancelled: true,
                    ..MoveAllOutcome::default()
                };
            }
            match classify_allowed_window(
                string_attribute(&w, "AXRole").as_deref(),
                window_id(&w),
                allowed,
            ) {
                AllowedWindowCheck::Allow => selected.push(w),
                AllowedWindowCheck::IgnoreNonWindow => {}
                AllowedWindowCheck::Undescribed => undescribed += 1,
                AllowedWindowCheck::Unapproved => unapproved += 1,
            }
        }
        if undescribed > 0 || unapproved > 0 {
            return MoveAllOutcome {
                undescribed,
                unapproved,
                ..MoveAllOutcome::default()
            };
        }
        if selected.is_empty() {
            return MoveAllOutcome::default();
        }
        windows = selected;
    }
    match batch::move_hidden(pid, bounds, &windows, still_valid) {
        batch::BatchResult::Done(outcome) => return outcome,
        batch::BatchResult::NotApplicable => {}
    }
    let mut outcome = MoveAllOutcome::default();
    for w in windows {
        if !still_valid() {
            outcome.cancelled = true;
            break;
        }
        match string_attribute(&w, "AXRole").as_deref() {
            Some("AXWindow") => {}
            Some(_) => continue,
            None => {
                outcome.undescribed += 1;
                continue;
            }
        }
        match move_element_into_if(&w, bounds, still_valid) {
            Ok(()) => match window_id(&w) {
                Some(id) => outcome.moved.push(id),
                // An app may take the write and clamp or ignore it.
                None if super::frame(&w).is_some_and(|f| bounds.contains(f.mid())) => {
                    outcome.unmade += 1;
                }
                None => outcome.failed += 1,
            },
            Err(MoveError::Cancelled) => {
                outcome.cancelled = true;
                break;
            }
            Err(MoveError::ClaimNotApplied(_)) => {
                outcome.failed += 1;
                if crate::mac::claims::confirm_deadline()
                    .is_some_and(|deadline| std::time::Instant::now() >= deadline)
                {
                    break;
                }
            }
            Err(_) => outcome.failed += 1,
        }
    }
    outcome
}

/// Center a window element inside `bounds`, shrunk to fit, unless a pop-up
/// already fits where the app opened it. A window going
/// onto a claimed display for an agent is claimed first; one going back to
/// the user there isn't moved (`claims::returning`). A claimed window going anywhere
/// else keeps its claim until it is off every claimed display, and keeps it
/// when it doesn't get off. Re-checks `still_valid` before claiming, after
/// acquiring the App Turn, and before every AX write. Blocking.
pub(crate) fn move_element_into_if(
    window: &AXUIElement,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    if bounds.width <= 80.0 || bounds.height <= 80.0 {
        return Err(MoveError::Rejected);
    }
    move_element_with(window, bounds, still_valid, || {
        fit_into_if(window, bounds, still_valid)
    })
}

/// Put a window going back to the user at exactly `frame`, the frame
/// `cg::return_to` checked, with the claim rules of `move_element_into_if`.
/// Position, size, then position again, as `set_frame_asked_if`. Blocking.
pub(crate) fn set_element_frame_if(
    window: &AXUIElement,
    frame: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    if frame.width <= 0.0 || frame.height <= 0.0 {
        return Err(MoveError::Rejected);
    }
    // The displays may change since `cg::return_to` checked the frame: each
    // write checks its middle again once it has the App Turn.
    // Ownership again after the display lookup, which blocks.
    let guard = || still_valid() && crate::mac::cg::still_clear(frame) && still_valid();
    move_element_with(window, frame, still_valid, || {
        let at = || set_position_if(window, frame.x, frame.y, guard);
        match at() {
            None if !guard() => return Err(MoveError::Cancelled),
            None | Some(false) => return Err(MoveError::Rejected),
            Some(true) => {}
        }
        // An app that keeps windows on one screen clamps a size against
        // where the window was: place it again at its size.
        if (set_size_if(window, frame.width, frame.height, guard).is_none() || at().is_none())
            && !guard()
        {
            return Err(MoveError::Cancelled);
        }
        Ok(())
    })
}

/// `set_element_frame_if` for a window by its target. Blocking.
pub(crate) fn set_frame_into_if(
    target: WindowTarget,
    frame: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    set_element_frame_if(&window, frame, still_valid)
}

/// A window element's size, as Accessibility reports it.
fn element_size(window: &AXUIElement) -> Option<(f64, f64)> {
    attribute(window, "AXSize")
        .and_then(|v| size_value(&v))
        .map(|size| (size.width, size.height))
}

/// A window's size for its return (`stranding::window_size`): the window
/// list's frame, else Accessibility's size, else the default. Blocking.
pub(crate) fn return_size(target: WindowTarget) -> (f64, f64) {
    agent_screen_model::stranding::window_size(
        crate::mac::cg::window_bounds(target.window_id),
        || window_element(target).and_then(|w| element_size(&w)),
    )
}

/// `return_size` for a window element. Blocking.
pub(crate) fn element_return_size(window: &AXUIElement) -> (f64, f64) {
    let listed = window_id(window).and_then(crate::mac::cg::window_bounds);
    agent_screen_model::stranding::window_size(listed, || element_size(window))
}

/// Move a window onto `bounds` with `write`, claiming it first when it
/// goes onto a claimed display for an agent, refusing a return to the
/// user there (`claims::returning`), and releasing a claim once it is off
/// every claimed display. Blocking.
fn move_element_with(
    window: &AXUIElement,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
    write: impl FnOnce() -> Result<(), MoveError>,
) -> Result<(), MoveError> {
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let id = window_id(window);
    // Moving before its claim is published, and until the claim's check
    // after the move is done (`claims::moving`).
    let _moving = id.map(crate::mac::claims::moving);
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let claim = match id {
        Some(id) => {
            Some(crate::mac::claims::moving_into(id, bounds).map_err(MoveError::ClaimNotApplied)?)
        }
        None => None,
    };
    if claim == Some(MoveClaim::Refuse) {
        return Err(MoveError::Rejected);
    }
    let onto_claimed = claim == Some(MoveClaim::Claim);
    let moved = match with_moves_direct_if(window, None, still_valid, write) {
        // A return cut short, as by a display reconfiguration after its
        // first write, is done once the window is with the user anyway.
        Err(error) if crate::mac::claims::is_returning() => {
            if id.is_some_and(crate::mac::cg::landed_settled) {
                tracing::info!(
                    "window {id:?}: a return was cut short ({error}) but it is back with the user"
                );
                Ok(())
            } else {
                Err(error)
            }
        }
        moved => moved,
    };
    match id {
        Some(id) if !onto_claimed && crate::mac::claims::display_of(id).is_some() => {
            let off = crate::mac::claims::release_once_off(id, moved.is_ok());
            moved.and(if off {
                Ok(())
            } else {
                Err(MoveError::StillOnAgentDisplay)
            })
        }
        _ => moved,
    }
}

fn fitted_frame(bounds: Rect, size: CGSize) -> Rect {
    let area = bounds.inset(40.0, 40.0);
    let width = size.width.min(area.width);
    let height = size.height.min(area.height);
    let (x, y) = area.mid();
    Rect::new(x - width / 2.0, y - height / 2.0, width, height)
}

fn fit_into_if(
    window: &AXUIElement,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    let listed = window_id(window).and_then(crate::mac::cg::listed);
    let frame = listed.map(|w| w.bounds).or_else(|| super::frame(window));
    if agent_screen_model::open_menu::keep_popup_frame(
        bounds,
        frame,
        string_attribute(window, "AXSubrole").as_deref(),
        listed.map(|w| w.layer),
    ) {
        return still_valid().then_some(()).ok_or(MoveError::Cancelled);
    }
    let size = attribute(window, "AXSize")
        .and_then(|v| size_value(&v))
        .unwrap_or(CGSize::new(800.0, 600.0));
    let fitted = fitted_frame(bounds, size);
    match set_position_if(window, fitted.x, fitted.y, still_valid) {
        None if !still_valid() => return Err(MoveError::Cancelled),
        None | Some(false) => return Err(MoveError::Rejected),
        Some(true) => {}
    }
    finish_size(window, size, fitted, still_valid)
}

fn finish_size(
    window: &AXUIElement,
    size: CGSize,
    fitted: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), MoveError> {
    if (fitted.width, fitted.height) != (size.width, size.height)
        && set_size_if(window, fitted.width, fitted.height, still_valid).is_none()
        && !still_valid()
    {
        return Err(MoveError::Cancelled);
    }
    Ok(())
}

/// Move a window's top-left origin without writing `AXSize`, as a title-bar
/// drag does. Called on every Viewer drag tick, which discards the error,
/// so it never waits on the lock-shield check (#423).
pub(crate) fn set_window_position(target: WindowTarget, x: f64, y: f64) -> Result<(), MoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    with_moves_direct(&window, None, || {
        if !set_position(&window, x, y) {
            return Err(MoveError::Rejected);
        }
        Ok(())
    })
}

/// Put a window back at an exact global frame. Its callers (hand-back,
/// keep-inside tidy) only log or discard the error, so it never waits on
/// the lock-shield check (#423).
pub(crate) fn set_frame(target: WindowTarget, frame: Rect) -> Result<(), MoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    with_moves_direct(&window, None, || {
        if !set_position(&window, frame.x, frame.y) {
            return Err(MoveError::Rejected);
        }
        set_size(&window, frame.width, frame.height);
        Ok(())
    })
}

/// Restore a window's exact origin and size, returning true only when
/// Accessibility accepts both `AXPosition` and `AXSize`.
pub(crate) fn restore_frame(window: &AXUIElement, frame: Rect, allowed: &dyn Fn() -> bool) -> bool {
    // Hiding or minimizing may have taken long enough for the display
    // layout to change. Check inside each App Turn, including on retry.
    with_moves_direct_if(window, None, allowed, || {
        let pos_ok =
            set_position_if(window, frame.x, frame.y, allowed).ok_or(MoveError::Cancelled)?;
        let size_ok =
            set_size_if(window, frame.width, frame.height, allowed).ok_or(MoveError::Cancelled)?;
        if pos_ok && size_ok {
            Ok(())
        } else {
            Err(MoveError::Rejected)
        }
    })
    .is_ok()
}

/// Put a window back at an exact frame for a caller that holds its
/// process's input gate itself, as a real-input loan does. Each write may
/// block on the app, so `live` is asked right before each one: `Err` says
/// why the rest were left out, `Ok(false)` that the app refused a position.
pub(crate) fn set_frame_holding_gate(
    window: &AXUIElement,
    frame: Rect,
    live: &dyn Fn() -> Result<(), &'static str>,
) -> Result<bool, &'static str> {
    let _moving = window_id(window).map(crate::mac::claims::moving);
    write_frame_while(live, |name| {
        let value = if name == "AXSize" {
            ax_value(AXValueType::CGSize, &CGSize::new(frame.width, frame.height))
        } else {
            ax_value(AXValueType::CGPoint, &CGPoint::new(frame.x, frame.y))
        };
        // SAFETY: `name` and `value` are live CF objects and the element is live; a busy or gone app only makes the request return an error.
        value.is_some_and(|v| unsafe {
            window.set_attribute_value(&CFString::from_str(name), &v) == AXError::Success
        })
    })
}

fn write_frame_while(
    live: &dyn Fn() -> Result<(), &'static str>,
    write: impl Fn(&str) -> bool,
) -> Result<bool, &'static str> {
    let write = |name| live().map(|()| write(name));
    let placed = write("AXPosition")?;
    write("AXSize")?;
    // An app that keeps windows on one screen clamps a size against where
    // the window was: place it again at its size.
    Ok(placed && write("AXPosition")?)
}

/// Give a window the frame an agent asked for. Position, size, then
/// position again: an app that keeps its windows on one screen clamps a
/// size against where the window was, and the second move puts it where
/// asked once it has its new size. Every write is made whatever the app
/// answers to the one before: Chromium answers with an error and takes the
/// frame anyway (#167). An error means some write was refused, and only the
/// frame the window has after says what happened.
/// Like `set_frame_asked`, re-checking `still_valid()` after AX window lookup
/// and after App Turn acquisition immediately before each `AXPosition` and
/// `AXSize` write so an ended display or Takeover never mutates the frame.
pub(crate) fn set_frame_asked_if(
    target: WindowTarget,
    frame: Rect,
    still_valid: impl Fn() -> bool,
) -> Result<(), MoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let window = window_element(target).ok_or(MoveError::NoWindow)?;
    if !still_valid() {
        return Err(MoveError::Cancelled);
    }
    let write = |name: &str, value: Option<CFRetained<AXValue>>| -> Result<AXError, MoveError> {
        let Some(value) = value else {
            return Ok(AXError::IllegalArgument);
        };
        set_attribute_answer_if(&window, name, &value, &still_valid).ok_or(MoveError::Cancelled)
    };
    let at = || ax_value(AXValueType::CGPoint, &CGPoint::new(frame.x, frame.y));
    let answers = with_moves_direct_if(&window, None, &still_valid, || {
        let first = write("AXPosition", at())?;
        let second = write(
            "AXSize",
            ax_value(AXValueType::CGSize, &CGSize::new(frame.width, frame.height)),
        )?;
        let third = write("AXPosition", at())?;
        Ok([first, second, third])
    })?;
    if answers.iter().all(|a| *a == AXError::Success) {
        Ok(())
    } else {
        tracing::info!(
            "window {}: setting its frame, the app answered AXPosition {}, AXSize {}, AXPosition {}",
            target.window_id,
            answers[0].0,
            answers[1].0,
            answers[2].0
        );
        Err(MoveError::Rejected)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ReparkMoveError {
    #[error("repark frame write timed out")]
    TimedOut,
    #[error("repark frame write failed")]
    Failed,
}

/// Bounded-timeout Accessibility frame write for `Core::repark` shifts (`M3`, `L2`),
/// re-checking `still_valid()` before lookup, after App Turn acquisition, and
/// before each `AXPosition`/`AXSize` write so a Take Back, Hand Over, or
/// `keep_reopened_with_user` commit cancels the shift cleanly (#413).
pub(crate) fn set_frame_repark_if(
    target: WindowTarget,
    frame: Rect,
    timeout_secs: f32,
    still_valid: impl Fn() -> bool,
) -> Result<(), ReparkMoveError> {
    // Moving from the start to the end of the move (`claims::moving`).
    let _moving = crate::mac::claims::moving(target.window_id);
    if !still_valid() {
        return Ok(());
    }
    let app = application(target.pid);
    // SAFETY: `app` is a live AX element, and setting its messaging timeout only stores the value on it.
    unsafe { app.set_messaging_timeout(timeout_secs) };
    let list = try_elements_attribute(&app, "AXWindows").map_err(|err| {
        if err == AXError::CannotComplete {
            ReparkMoveError::TimedOut
        } else {
            ReparkMoveError::Failed
        }
    })?;
    let mut found = None;
    for w in list {
        // SAFETY: `w` is a live AX element, and setting its messaging timeout only stores the value on it.
        unsafe { w.set_messaging_timeout(timeout_secs) };
        if window_id(&w) == Some(target.window_id) {
            found = Some(w);
            break;
        }
    }
    let window = found.ok_or(ReparkMoveError::Failed)?;
    if !still_valid() {
        return Ok(());
    }
    let write = |name: &str, value: Option<CFRetained<AXValue>>| -> Result<AXError, MoveError> {
        let Some(value) = value else {
            return Ok(AXError::IllegalArgument);
        };
        set_attribute_answer_if(&window, name, &value, &still_valid).ok_or(MoveError::Cancelled)
    };
    let at = || ax_value(AXValueType::CGPoint, &CGPoint::new(frame.x, frame.y));
    let answers = match with_moves_direct_if(&window, Some(timeout_secs), &still_valid, || {
        let first = write("AXPosition", at())?;
        let second = write(
            "AXSize",
            ax_value(AXValueType::CGSize, &CGSize::new(frame.width, frame.height)),
        )?;
        let third = write("AXPosition", at())?;
        Ok([first, second, third])
    }) {
        Ok(answers) => answers,
        Err(MoveError::Cancelled) => return Ok(()),
        Err(_) => return Err(ReparkMoveError::Failed),
    };
    if answers.contains(&AXError::CannotComplete) {
        return Err(ReparkMoveError::TimedOut);
    }
    if answers.iter().all(|a| *a == AXError::Success) {
        return Ok(());
    }
    if crate::mac::cg::window_bounds(target.window_id)
        .is_some_and(|b| (b.x - frame.x).abs() <= 2.0 && (b.y - frame.y).abs() <= 2.0)
    {
        return Ok(());
    }
    Err(ReparkMoveError::Failed)
}

#[cfg(test)]
mod allowed_filter_tests {
    use super::{AllowedWindowCheck, MoveAllOutcome, classify_allowed_window};
    use std::collections::HashSet;

    #[test]
    fn allowed_window_filter_flags_unapproved_unidentified_and_undescribed_windows() {
        let allowed = HashSet::from([101, 102]);
        assert_eq!(
            classify_allowed_window(Some("AXWindow"), Some(101), &allowed),
            AllowedWindowCheck::Allow
        );
        assert_eq!(
            classify_allowed_window(Some("AXWindow"), Some(999), &allowed),
            AllowedWindowCheck::Unapproved
        );
        assert_eq!(
            classify_allowed_window(Some("AXWindow"), None, &allowed),
            AllowedWindowCheck::Unapproved
        );
        assert_eq!(
            classify_allowed_window(None, Some(101), &allowed),
            AllowedWindowCheck::Undescribed
        );
        assert_eq!(
            classify_allowed_window(Some("AXSheet"), Some(200), &allowed),
            AllowedWindowCheck::IgnoreNonWindow
        );

        let partial = MoveAllOutcome {
            moved: vec![101],
            failed: 0,
            unmade: 0,
            undescribed: 0,
            unapproved: 1,
            cancelled: false,
        };
        assert!(!partial.is_complete());
        assert!(partial.saw_window());
    }
}

#[cfg(test)]
mod tests {
    use super::write_frame_while;
    use std::cell::{Cell, RefCell};

    #[test]
    fn a_loan_that_ends_during_a_write_makes_no_further_one() {
        const ALL: [&str; 3] = ["AXPosition", "AXSize", "AXPosition"];
        for ends_in in 0..=ALL.len() {
            let live = Cell::new(ends_in > 0);
            let written = RefCell::new(Vec::new());
            let placed = write_frame_while(&|| live.get().then_some(()).ok_or("stopped"), |name| {
                written.borrow_mut().push(name.to_owned());
                live.set(written.borrow().len() < ends_in);
                true
            });
            assert_eq!(*written.borrow(), ALL[..ends_in]);
            let whole = ends_in == ALL.len();
            assert_eq!(placed, if whole { Ok(true) } else { Err("stopped") });
        }
    }
}
