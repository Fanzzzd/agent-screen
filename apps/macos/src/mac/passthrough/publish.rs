//! What the main thread publishes: where the picture is and who holds
//! each display. A change that rules Passthrough out ends it here.

use super::effects::end_locked;
use super::{Picture, Shared, enabled, locked};
use crate::model::{DisplayId, Rect};
use agent_screen_model::passthrough::Holder;
use std::collections::HashMap;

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
                menu_height: crate::mac::menubar_height(display),
                display,
                blocked,
            })
        }
        _ => None,
    };
    let held = crate::mac::real_input::user_button_down();
    locked(|s, os| replace_picture(os, s, picture, held));
}

pub(super) fn replace_picture(
    os: &mut impl super::os::Os,
    s: &mut Shared,
    picture: Option<Picture>,
    held: bool,
) {
    if let Some(why) = s
        .viewer
        .paint(s.state, picture, held || s.reporter.held(), s.bounds)
    {
        end_locked(os, s, why);
    }
}

pub(super) fn refresh_bounds(
    os: &mut impl super::os::Os,
    s: &mut Shared,
    old: Picture,
    bounds: Option<Rect>,
    held: bool,
) {
    if s.viewer.picture() == Some(old) {
        replace_picture(os, s, bounds.and_then(|frame| old.at_frame(frame)), held);
    }
}

pub(crate) fn publish_displays(displays: HashMap<DisplayId, Holder>) {
    if enabled() {
        locked(|s, os| {
            if let Some(why) = s.viewer.publish(s.state, displays) {
                end_locked(os, s, why);
            }
        });
    }
}

pub(crate) fn takeover_ended(display: DisplayId) {
    if enabled() {
        locked(|s, os| {
            if let Some(why) = s.viewer.hand_back(s.state, display) {
                end_locked(os, s, why);
            }
        });
    }
}
