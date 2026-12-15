//! What others hear of the user's native input through Passthrough: a
//! Takeover's watch for Done Signals (ADR 0027) hears presses, motion,
//! scrolls and keys, with the buttons held; the shell hears which app the
//! user's press reached, so only that app may come forward by it.

use super::os::Os;
use super::{Activated, Press, STILL_THERE, Shared, WAKE, enabled, shared};
use crate::model::DisplayId;
use agent_screen_model::passthrough::{Activity, Point, State};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventType};
use std::time::Instant;

/// The activity a tapped event is, None for one the watch ignores.
pub(super) fn activity(kind: CGEventType, cg: &CGEvent) -> Option<Activity> {
    use CGEventType as T;
    let button = || {
        u32::try_from(CGEvent::integer_value_field(
            Some(cg),
            CGEventField::MouseEventButtonNumber,
        ))
        .unwrap_or(2)
    };
    Some(match kind {
        T::MouseMoved | T::LeftMouseDragged | T::RightMouseDragged | T::OtherMouseDragged => {
            Activity::Motion
        }
        T::LeftMouseDown => Activity::Down(0),
        T::RightMouseDown => Activity::Down(1),
        T::OtherMouseDown => Activity::Down(button()),
        T::LeftMouseUp => Activity::Up(0),
        T::RightMouseUp => Activity::Up(1),
        T::OtherMouseUp => Activity::Up(button()),
        T::ScrollWheel => Activity::Scroll,
        T::KeyDown | T::KeyUp | T::FlagsChanged => Activity::Key,
        _ => return None,
    })
}

/// While On: the watch of the display hears `activity`, and a press is
/// noted for `user_activated`.
pub(super) fn heard(os: &mut impl Os, s: &mut Shared, activity: Activity, now: Instant) {
    let State::On { display, .. } = s.state else {
        return;
    };
    if let Activity::Down(_) = activity
        && let Some(point) = s.display_point
    {
        s.pressed = Some(Press {
            at: now,
            display,
            point,
        });
        WAKE.notify_all();
    }
    if let Some(held) = s.reporter.note(activity, now) {
        os.report(display, held);
    }
}

/// A key of the user's, which Passthrough lets through: on while the
/// pointer is on a display, else to the display whose app the user's last
/// press reached, while that app is still in front and takes the keys.
/// The Viewer forwards none of them, so the watch hears them here.
pub(super) fn key(s: &mut Shared, front: Option<i32>, now: Instant) -> Option<(DisplayId, bool)> {
    let display = s.state.display().or_else(|| typing_to(s, front))?;
    Some((display, s.reporter.note(Activity::Key, now)?))
}

fn typing_to(s: &Shared, front: Option<i32>) -> Option<DisplayId> {
    let a = s.activated?;
    (front == Some(a.pid) && s.displays.contains_key(&a.display)).then_some(a.display)
}

/// The topmost window's app at `point` on the display, Agent Screen's own
/// left out. Blocking: the window list.
fn app_at(point: Point) -> Option<i32> {
    let me = crate::num::own_pid();
    crate::mac::cg::on_screen_windows()
        .into_iter()
        .filter(|w| w.target.pid != me && w.alpha > 0.0)
        .find(|w| w.bounds.contains((point.x, point.y)))
        .map(|w| w.target.pid)
}

/// Find the app the user's latest press reached, outside the lock: the
/// watch does it soon after the press, `user_activated` at once if the
/// watch hasn't yet.
pub(super) fn resolve_press() {
    let Some(press) = shared().pressed else {
        return;
    };
    let pid = app_at(press.point);
    let mut s = shared();
    if s.pressed != Some(press) {
        return;
    }
    s.pressed = None;
    s.activated = pid.map(|pid| Activated {
        at: press.at,
        display: press.display,
        pid,
    });
    if let Some(pid) = pid {
        log::debug!(
            "passthrough: the user's press on display {} reached pid {pid}",
            press.display
        );
    }
}

/// Whether `pid` is the app the user's press through Passthrough reached
/// in the last `STILL_THERE`: it came to the front by their own click,
/// and needs neither the front given back nor a reminder of where it is.
/// Any other app, an agent's on another display included, gets both.
/// Blocking: may read the window list.
pub(crate) fn user_activated(pid: i32) -> bool {
    if !enabled() {
        return false;
    }
    resolve_press();
    is_activated(&shared(), pid, Instant::now())
}

pub(super) fn is_activated(s: &Shared, pid: i32, now: Instant) -> bool {
    s.activated
        .is_some_and(|a| a.pid == pid && now.saturating_duration_since(a.at) < STILL_THERE)
}
