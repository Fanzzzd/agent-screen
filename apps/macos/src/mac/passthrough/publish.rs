//! What the main thread publishes: where the picture is and who holds
//! each display. A change that rules Passthrough out ends it here.

use super::effects::end_locked;
use super::{Picture, enabled, shared};
use crate::model::{DisplayId, Rect};
use agent_screen_model::passthrough::{Holder, Leave};
use std::collections::HashMap;
use std::time::Instant;

/// One display, as the shell's observer of Core publishes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    /// Live, Takeover, Manual or Review: Blocked comes from the picture.
    pub(crate) holder: Holder,
    pub(crate) keyboard_borrow: bool,
}

thread_local! {
    /// The Viewer's NSWindow, for `debug_resize`.
    pub(super) static VIEWER: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The Viewer shows `display` in `content` of `window`, or nothing.
/// Called on the main thread on every paint and display change.
pub(crate) fn publish_picture(
    window: Option<&objc2_app_kit::NSWindow>,
    content: Option<[f64; 4]>,
    display: Option<DisplayId>,
    blocked: bool,
) {
    if !enabled() {
        return;
    }
    if let Some(window) = window {
        VIEWER.with(|v| v.set(std::ptr::from_ref(window) as usize));
    }
    let picture = match (window, content, display) {
        (Some(window), Some(content), Some(display)) => {
            let f = window.frame();
            let top = crate::mac::native::primary_height() - (f.origin.y + f.size.height);
            Some(Picture {
                window: u32::try_from(window.windowNumber()).unwrap_or(0),
                frame: Rect::new(f.origin.x, top, f.size.width, f.size.height),
                content,
                display,
                blocked,
            })
        }
        _ => None,
    };
    // Before the lock: the observer's state is its own.
    let held = crate::mac::real_input::user_button_down();
    let mut s = shared();
    s.frame_read = Some(Instant::now());
    if s.state.is_on() {
        let on = s.state.display();
        let moved = s.picture.zip(picture).is_some_and(|(a, b)| {
            let (a, b) = (a.rect(), b.rect());
            (a.x, a.y, a.width, a.height) != (b.x, b.y, b.width, b.height)
        });
        let why = match picture {
            None => Some(Leave::ViewerCollapsed),
            Some(p) if Some(p.display) != on => Some(Leave::ViewerSwitched),
            Some(p) if p.blocked => Some(Leave::NotOperable),
            // A release must not land off a picture that moved under the
            // drag (the model's `release`).
            Some(_) if moved && held => Some(Leave::ViewerCollapsed),
            _ => None,
        };
        if let Some(why) = why {
            // The leave warps by the picture the drag was on.
            end_locked(&mut s, why);
        }
    }
    s.picture = picture;
}

/// Who holds each Agent Display, from the shell's observer of Core.
pub(crate) fn publish_displays(displays: HashMap<DisplayId, Shown>) {
    if !enabled() {
        return;
    }
    let mut s = shared();
    if let Some(on) = s.state.display() {
        let now = displays.get(&on).copied();
        if now.is_some_and(|d| d.holder == Holder::Takeover) {
            s.saw_takeover = true;
        }
        let why = match now {
            None => Some(Leave::DisplayEnded),
            Some(d) if d.holder == Holder::Review && s.entered != Some(Holder::Review) => {
                Some(Leave::DisplayEnded)
            }
            Some(d) if d.keyboard_borrow => Some(Leave::KeyboardBorrow),
            Some(d) if d.holder == Holder::Live && s.saw_takeover => Some(Leave::TakeoverEnded),
            _ => None,
        };
        if let Some(why) = why {
            end_locked(&mut s, why);
        }
    }
    s.displays = displays;
}

/// The Takeover of `display` ended: the user's pointer leaves a display an
/// agent works on again.
pub(crate) fn takeover_ended(display: DisplayId) {
    if !enabled() {
        return;
    }
    let mut s = shared();
    if s.state.display() == Some(display) {
        end_locked(&mut s, Leave::TakeoverEnded);
    }
}
