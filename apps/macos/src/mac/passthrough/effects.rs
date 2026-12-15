//! Interpreting the model's effects, and the one exit path.
//!
//! macOS may refuse an association, a warp or the cursor's hide or show.
//! A refusal during an entry undoes it, and the event goes on as if
//! Passthrough had never come on. A refusal during a leave is kept and
//! retried by the watch (`recover`) until the mouse is attached and the
//! cursor shows again.

use super::os::Os;
use super::{GUARD, Shared, Stats, locked};
use crate::mac::real_input::Associated;
use agent_screen_model::passthrough::{Effect, Leave, Point, State};
use objc2_core_graphics::CGEvent;
use serde_json::json;
use std::time::Instant;

/// How many times the watch retries a leave's refused warp, 50 ms apart,
/// before it attaches the mouse anyway: the cursor guard then brings the
/// cursor off the display, and the user's mouse moves again.
const WARP_TRIES: u32 = 10;

/// Whether the effects all went through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Applied {
    Done,
    /// macOS refused the entry's association or warp, and the entry was
    /// undone: the event goes on untouched.
    EntryFailed,
}

/// Interpret the model's effects in order. `event` is the tapped event,
/// None for a forced end, which has no event to stamp. `entering`: these
/// are an entry's, which a refusal undoes.
pub(super) fn apply(
    os: &mut impl Os,
    s: &mut Shared,
    effects: &[Effect],
    event: Option<&CGEvent>,
    tapped: Instant,
    entering: bool,
) -> Applied {
    let mut warped = None;
    let mut applied = Applied::Done;
    for effect in effects {
        match *effect {
            Effect::Disassociate => {
                if os.associate(false) == Associated::Done {
                    s.disassociated = true;
                } else if entering {
                    applied = Applied::EntryFailed;
                    break;
                }
            }
            Effect::Reassociate => {
                reassociate(os, s);
                // Associating again puts the cursor on whole points: a
                // forced end, with no tapped event to carry the place on,
                // left it up to 2 device px off `drawn`. A move posted
                // there lands on the fraction, as a tapped move does.
                if event.is_none()
                    && !s.disassociated
                    && let Some(p) = warped
                {
                    os.post_move(p);
                }
            }
            Effect::HideSystemCursor => {
                set_cursor_hidden(os, s, true);
                if entering && !s.hidden {
                    applied = Applied::EntryFailed;
                    break;
                }
            }
            Effect::ShowSystemCursor => set_cursor_hidden(os, s, false),
            Effect::StartTakeover(display) => {
                // The agent's input stops here, on this thread, before the
                // user's arrives; Core hears of it when the main thread can.
                os.exclude_agent(display);
                os.start_takeover(display);
            }
            Effect::SetEventLocation(p) => {
                if let Some(event) = event {
                    os.set_location(event, p);
                }
            }
            Effect::WarpTo(p) => {
                if !os.warp(p) {
                    tracing::warn!("passthrough: the warp to {p:?} was refused");
                    if entering {
                        applied = Applied::EntryFailed;
                        break;
                    }
                    if s.state.is_on() {
                        end_locked(os, s, Leave::EntryFailed);
                        break;
                    }
                    s.pending_warp = Some(p);
                    continue;
                }
                warped = Some(p);
                if s.state.is_on() {
                    s.display_point = Some(p);
                    note_display_point(&mut s.stats, p);
                } else {
                    s.display_point = None;
                    s.pending_warp = None;
                }
            }
            Effect::DrawCursor(p) => os.draw(Some(p), tapped),
            Effect::ClearDrawnCursor => os.draw(None, tapped),
            Effect::Deliver(_, p) => {
                if let Some(event) = event {
                    os.deliver(event, p);
                }
            }
        }
    }
    if applied == Applied::EntryFailed {
        undo_entry(os, s, event, tapped);
    }
    GUARD.lock().on = s.state.display();
    if s.needs_recovery() {
        super::WAKE.notify_all();
    }
    applied
}

/// macOS refused an entry's step: back off as if it had never come on,
/// the cursor where it was, the tapped event where it was going.
fn undo_entry(os: &mut impl Os, s: &mut Shared, event: Option<&CGEvent>, tapped: Instant) {
    let State::On { drawn, .. } = s.state else {
        return;
    };
    let g = s.last_geometry();
    let mut effects = s.state.end(Leave::EntryFailed, &g);
    // The cursor never got to the display: it stays where it is.
    effects.retain(|e| !matches!(e, Effect::WarpTo(_)));
    tracing::warn!("passthrough: macOS refused the entry at {drawn:?}; it is undone");
    s.reporter.leave();
    if let Some(event) = event {
        os.set_location(event, drawn);
    }
    apply(os, s, &effects, None, tapped, false);
}

/// Attach the mouse again, unless a leave's warp is still to land: the
/// user's motion would carry a cursor still on the display. Kept for the
/// watch when macOS refuses.
fn reassociate(os: &mut impl Os, s: &mut Shared) {
    if !s.disassociated || s.pending_warp.is_some() {
        return;
    }
    match os.associate(true) {
        Associated::Done | Associated::LoanHolds => {
            s.disassociated = false;
            s.recovery_tries = 0;
        }
        Associated::Failed => {
            tracing::warn!("passthrough: attaching the mouse again was refused; the watch retries");
        }
    }
}

fn set_cursor_hidden(os: &mut impl Os, s: &mut Shared, hide: bool) {
    if s.hidden == hide {
        return;
    }
    if os.cursor_hidden(hide) {
        s.hidden = hide;
    } else {
        tracing::warn!(
            "passthrough: the cursor's {} was refused",
            if hide { "hide" } else { "show" }
        );
    }
}

/// The watch, while Off: retry what a leave left undone, the warp first.
/// Whether anything is still left.
pub(super) fn recover(os: &mut impl Os, s: &mut Shared) -> bool {
    if s.state.is_on() || !s.needs_recovery() {
        return false;
    }
    s.recovery_tries += 1;
    // A grant took ownership after a failed leave. Its own restoration
    // uses the saved visible point. Never warp underneath a running loan.
    if os.loan() {
        s.pending_warp = None;
    }
    if let Some(p) = s.pending_warp {
        if os.warp(p) {
            s.pending_warp = None;
        } else if s.recovery_tries >= WARP_TRIES {
            tracing::warn!(
                "passthrough: the warp to {p:?} kept failing; the mouse is attached anyway"
            );
            s.pending_warp = None;
        }
    }
    if s.disassociated {
        reassociate(os, s);
    }
    if s.hidden {
        set_cursor_hidden(os, s, false);
    }
    let left = s.needs_recovery();
    if !left {
        s.recovery_tries = 0;
        tracing::info!("passthrough: the leave's refused steps went through");
    }
    left
}

fn note_display_point(stats: &mut Stats, p: Point) {
    let min = stats.display_min.get_or_insert(p);
    min.x = min.x.min(p.x);
    min.y = min.y.min(p.y);
    let max = stats.display_max.get_or_insert(p);
    max.x = max.x.max(p.x);
    max.y = max.y.max(p.y);
}

/// Note a leave: the log, the measures, the place the cursor guard leaves
/// alone for a moment, and the end of any press the Takeover's watch
/// still takes for held.
pub(super) fn note_leave(
    os: &mut impl Os,
    s: &mut Shared,
    why: Leave,
    display: Option<crate::model::DisplayId>,
    drawn: Point,
    effects: &[Effect],
) {
    let warp = effects.iter().find_map(|e| match e {
        Effect::WarpTo(p) => Some(*p),
        _ => None,
    });
    let leave = json!({
        "why": format!("{why:?}"),
        "drawn": point_json(drawn),
        "warp": warp.map(point_json),
        "ms": crate::mac::activity::now_ms(),
    });
    tracing::info!("passthrough: off ({why:?}) at {warp:?}");
    GUARD.lock().last_leave = display.map(|id| (Instant::now(), id, warp.unwrap_or(drawn)));
    s.stats.leaves.push(leave);
    if s.stats.leaves.len() > 32 {
        s.stats.leaves.remove(0);
    }
    s.entered = None;
    s.saw_takeover = false;
    if let (Some(display), Some(held)) = (display, s.reporter.leave()) {
        os.report(display, held, Instant::now());
    }
}

/// The one exit path for a forced end, with the turn held and the lock
/// taken.
pub(super) fn end_locked(os: &mut impl Os, s: &mut Shared, why: Leave) {
    let State::On { drawn, display } = s.state else {
        return;
    };
    let g = s.last_geometry();
    let effects = s.state.end(why, &g);
    note_leave(os, s, why, Some(display), drawn, &effects);
    apply(os, s, &effects, None, Instant::now(), false);
}

/// End Passthrough for `why`, from any thread: `debugPassthroughEnd`
/// stands in for a lock or an Input Grant, which a test can't cause.
pub(crate) fn end(why: &str) -> Result<(), String> {
    let why = match why {
        "lock" => Leave::ScreenLocked,
        "grant" => Leave::InputGrant,
        "borrow" => Leave::KeyboardBorrow,
        "collapse" => Leave::ViewerCollapsed,
        other => {
            return Err(format!(
                "no forced end {other:?}: lock, grant, borrow or collapse"
            ));
        }
    };
    locked(|s, os| end_locked(os, s, why));
    Ok(())
}

pub(super) fn point_json(p: Point) -> serde_json::Value {
    json!([p.x, p.y])
}
