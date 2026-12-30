//! A system drag session that a posted drag opens, as for a table row or a
//! file. `AppKit` ends such a session within a few tens of milliseconds and
//! drops at the last point it was dragged to, on the window that shows
//! there, so the drag goes straight to its drop point once one opens.

use super::Button;
use super::drag_keys::KeptKeys;
use super::worker::{PostedDown, Worker};
use crate::mac::cg;
use agent_screen_model::app_turn::What;
use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};
use objc2_core_graphics::{
    CGEventFlags, CGEventSource, CGEventSourceStateID, CGMouseButton, CGWindowLevelForKey,
    CGWindowLevelKey,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

const LOOK_EVERY: Duration = Duration::from_millis(1);
const REPEAT_EVERY: Duration = Duration::from_millis(8);
/// A refused drag's image slides back to its source for half a second; one
/// that was taken goes at once.
const TAKEN_WITHIN: Duration = Duration::from_millis(400);
/// The image may show for less than one look.
const SHOWS_WITHIN: Duration = Duration::from_millis(60);
const GIVE_UP: Duration = Duration::from_millis(1500);

/// How a drag's system session ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Carried {
    Taken,
    /// Nothing at the drop point took it.
    Refused,
    /// No image showed, and the user or another agent dragged meanwhile, so
    /// whether this drag opened a session can't be told.
    Unseen,
    /// The user's keyboard couldn't be kept theirs, so nothing was dragged.
    Unkept,
}

/// How much of an agent's drag went out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dragged {
    All,
    /// It opened a system drag session, which ended so.
    Carried(Carried),
    /// The user took the display over partway, and the drag let go here.
    Stopped((f64, f64)),
    /// No window to send it to.
    Nowhere,
}

/// Agents' drags in progress, on every display.
static DRAGS: AtomicUsize = AtomicUsize::new(0);

/// The drag pasteboard's count when a drag first moved. An app writes there
/// right before its session opens, which is sooner than the image shows. A
/// session that is taken at once may end with no image seen.
pub(super) struct Before {
    count: isize,
    /// Set once the count changed: whether only this drag can have done it.
    ours: Option<bool>,
}

impl Before {
    pub(super) fn now() -> Self {
        DRAGS.fetch_add(1, Ordering::SeqCst);
        Self {
            count: Self::count(),
            ours: None,
        }
    }

    fn count() -> isize {
        // SAFETY: AppKit's name constant lives as long as the process.
        NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag }).changeCount()
    }

    /// Whether the count changed since the last look.
    fn changed(&mut self) -> bool {
        if self.ours.is_some() || Self::count() == self.count {
            return false;
        }
        self.ours = Some(DRAGS.load(Ordering::SeqCst) == 1 && !users_button_down());
        true
    }
}

impl Drop for Before {
    fn drop(&mut self) {
        DRAGS.fetch_sub(1, Ordering::SeqCst);
    }
}

fn users_button_down() -> bool {
    CGEventSource::button_state(CGEventSourceStateID::HIDSystemState, CGMouseButton::Left)
}

/// Whether a drag's image shows on the display at `at`, where only the
/// gesture there can have brought it.
fn image_shows(at: (f64, f64)) -> bool {
    let dragging = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::DraggingWindowLevelKey,
    ));
    let area = cg::active_displays()
        .into_iter()
        .map(cg::display_bounds)
        .find(|area| area.contains(at));
    area.is_some_and(|area| {
        !cg::on_screen_ids_where(|_, layer, bounds| {
            layer == dragging && area.contains(bounds.mid())
        })
        .is_empty()
    })
}

impl Worker {
    /// Wait `pause` after a move of the held button. When a drag session
    /// opens meanwhile, carry it to the press's drop point, or to `to`.
    /// True once a session took over the drag, which needs no more moves.
    pub(super) fn pause_in_drag(
        &mut self,
        pause: Duration,
        to: (f64, f64),
        (button, flags): (Button, CGEventFlags),
        allowed: &dyn Fn() -> bool,
    ) -> bool {
        if self.posted.as_ref().is_some_and(|g| g.carried.is_some()) {
            return true;
        }
        let until = Instant::now() + pause;
        loop {
            if self.opens() {
                return self.carry(to, (button, flags), allowed);
            }
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return false;
            }
            thread::sleep(left.min(LOOK_EVERY));
        }
    }

    fn opens(&mut self) -> bool {
        let Some(g) = &mut self.posted else {
            return false;
        };
        g.before.as_mut().is_some_and(Before::changed) || image_shows(g.at)
    }

    /// Hold the user's keys for the gesture's next moves. False, with the
    /// gesture over, when they can't be.
    pub(super) fn keep_keys(&mut self) -> bool {
        let Some(g) = &mut self.posted else {
            return false;
        };
        let kept = g.keys.as_mut().is_none_or(KeptKeys::hold_keys);
        if !kept {
            g.carried = Some(Carried::Unkept);
        }
        kept
    }

    fn carry(
        &mut self,
        to: (f64, f64),
        (button, flags): (Button, CGEventFlags),
        allowed: &dyn Fn() -> bool,
    ) -> bool {
        let Some(g) = &self.posted else { return false };
        let (target, group, to) = (g.target, g.group, g.drop.unwrap_or(to));
        let started = Instant::now();
        // The session has the user's keyboard until it ends.
        if !self.keep_keys() {
            return true;
        }
        // The app's turn is this gesture's already. The session may end in
        // a moment, so the first move goes at once.
        if !self.post_drag(to, (target, group), button, flags, allowed) {
            return false;
        }
        let mut shows = image_shows(to);
        while !shows && started.elapsed() < SHOWS_WITHIN {
            thread::sleep(LOOK_EVERY);
            shows = image_shows(to);
        }
        let shown = shows;
        while shows && started.elapsed() < GIVE_UP && allowed() {
            thread::sleep(REPEAT_EVERY);
            if crate::mac::app_turn::take_while(target.pid, What::Pointer, allowed) {
                self.post_drag(to, (target, group), button, flags, allowed);
            }
            shows = image_shows(to);
        }
        let ours = |g: &PostedDown| g.before.as_ref().and_then(|b| b.ours) == Some(true);
        let ended = if !shown && self.posted.as_ref().is_some_and(ours) {
            Carried::Taken
        } else if !shown {
            Carried::Unseen
        } else if !shows && started.elapsed() < TAKEN_WITHIN {
            Carried::Taken
        } else {
            Carried::Refused
        };
        tracing::debug!(
            "input: the drag's session ended after {:?}: {ended:?}",
            started.elapsed()
        );
        if let Some(g) = &mut self.posted {
            g.carried = Some(ended);
        }
        true
    }
}
