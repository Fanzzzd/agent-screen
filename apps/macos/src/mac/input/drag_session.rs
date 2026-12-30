//! A system drag session that a posted drag opens, as for a table row or a
//! file. `AppKit` ends such a session within a few tens of milliseconds and
//! drops at the last point it was dragged to, on the window that shows
//! there, so the drag goes straight to its drop point once one opens.

use super::Button;
use super::on_agent_display_at;
use super::worker::Worker;
use crate::mac::cg;
use agent_screen_model::app_turn::What;
use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag};
use objc2_core_graphics::{CGEventFlags, CGWindowLevelForKey, CGWindowLevelKey};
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

/// The drag pasteboard's count. An app writes there right before its
/// session opens, which is sooner than the image shows.
pub(super) fn written() -> isize {
    // SAFETY: AppKit's name constant lives as long as the process.
    NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag }).changeCount()
}

/// Whether a drag's image shows on an Agent Display.
fn image_shows() -> bool {
    let dragging = i64::from(CGWindowLevelForKey(
        CGWindowLevelKey::DraggingWindowLevelKey,
    ));
    !cg::on_screen_ids_where(|_, layer, bounds| layer == dragging && on_agent_display_at(bounds))
        .is_empty()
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
        g.written.take_if(|before| written() != *before).is_some() || image_shows()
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
        // The app's turn is this gesture's already. The session may end in
        // a moment, so the first move goes at once.
        self.post_drag(to, (target, group), button, flags, allowed);
        // The session takes the user's keyboard until it ends (`drag_keys`).
        let front = super::server_front();
        let _keys = (front > 0 && front != target.pid && front != crate::num::own_pid())
            .then(|| crate::mac::key_hold::start_yielding(front));
        let mut shows = image_shows();
        while !shows && started.elapsed() < SHOWS_WITHIN {
            thread::sleep(LOOK_EVERY);
            shows = image_shows();
        }
        let shown = shows;
        while shows && started.elapsed() < GIVE_UP && allowed() {
            thread::sleep(REPEAT_EVERY);
            if crate::mac::app_turn::take_while(target.pid, What::Pointer, allowed) {
                self.post_drag(to, (target, group), button, flags, allowed);
            }
            shows = image_shows();
        }
        let taken = !shown || !shows && started.elapsed() < TAKEN_WITHIN;
        tracing::debug!(
            "input: the drag's session ended after {:?}, taken {taken}",
            started.elapsed()
        );
        if let Some(g) = &mut self.posted {
            g.carried = Some(if taken {
                Carried::Taken
            } else {
                Carried::Refused
            });
        }
        true
    }
}
