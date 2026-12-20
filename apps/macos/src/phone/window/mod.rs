//! Operate a phone shown in a macOS window: iPhone Mirroring and the iOS
//! Simulator share this transport. Input goes to the window's process as
//! background SkyLight events, so the user's cursor, front app and windows
//! stay theirs (ADR 0001).
//!
//! An adapter looks up its window as a [`PhoneWindow`] and calls the
//! methods here with phone screenshot coordinates. Viewer pointer input goes
//! through [`live_input`], which keeps a held press on the window that
//! received the press.

mod gesture;
mod guard;
mod keys;
mod post;
mod target;

pub(crate) use guard::{as_user, guard};
pub(crate) use target::{live_input, release_direct_press, release_held_press};

use super::DirectInput;
use crate::model::{Rect, WindowTarget};
use agent_screen_model::phone::{PhoneInfo, ScrollDirection};
use objc2_core_graphics::CGEventFlags;

/// Map phone screenshot coordinates `(x, y)` into global macOS screen points
/// inside `content_bounds`.
pub(crate) fn phone_to_window_point(
    coord: (f64, f64),
    screen_size: (u32, u32),
    content_bounds: Rect,
) -> (f64, f64) {
    let sw = f64::from(screen_size.0.max(1));
    let sh = f64::from(screen_size.1.max(1));
    let u = (coord.0 / sw).clamp(0.0, 1.0);
    let v = (coord.1 / sh).clamp(0.0, 1.0);
    (
        content_bounds.x + u * content_bounds.width,
        content_bounds.y + v * content_bounds.height,
    )
}

/// A phone's macOS window as one lookup saw it: the window to post to, its
/// full bounds, the rect showing the phone's display, and the phone's screen
/// size in screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PhoneWindow {
    pub(crate) target: WindowTarget,
    pub(crate) bounds: Rect,
    pub(crate) content: Rect,
    pub(crate) screen: (u32, u32),
}

/// How an adapter looks up the window showing phone `info`.
pub(crate) type FindWindow = fn(&PhoneInfo) -> Result<PhoneWindow, String>;

impl PhoneWindow {
    /// The global screen point showing phone point `at`.
    fn point(&self, at: (f64, f64)) -> (f64, f64) {
        phone_to_window_point(at, self.screen, self.content)
    }

    pub(crate) fn tap(&self, at: (f64, f64)) -> Result<(), String> {
        gesture::tap(self.target, self.bounds, self.point(at))
    }

    pub(crate) fn double_tap(&self, at: (f64, f64)) -> Result<(), String> {
        gesture::double_tap(self.target, self.bounds, self.point(at))
    }

    pub(crate) fn long_press(&self, at: (f64, f64), hold_ms: u64) -> Result<(), String> {
        gesture::long_press(self.target, self.bounds, self.point(at), hold_ms)
    }

    pub(crate) fn swipe(&self, from: (f64, f64), to: (f64, f64), ms: u64) -> Result<(), String> {
        let (from, to) = (self.point(from), self.point(to));
        gesture::swipe(self.target, self.bounds, from, to, ms)
    }

    /// A phased trackpad scroll burst at `at`: scrolls lists and switches
    /// Home Screen pages without grabbing icons.
    pub(crate) fn scroll_burst(
        &self,
        at: (f64, f64),
        direction: ScrollDirection,
        amount: u32,
    ) -> Result<(), String> {
        gesture::scroll_burst(self.target, self.bounds, self.point(at), direction, amount)
    }

    pub(crate) fn type_text(&self, text: &str) -> Result<(), String> {
        keys::type_text(self.target, self.bounds, text)
    }

    pub(crate) fn key_chord(&self, keycode: u16, flags: CGEventFlags) -> Result<(), String> {
        keys::key_chord(self.target, self.bounds, keycode, flags)
    }

    /// Press the app's menu item for ⌘`cmd_char` through Accessibility;
    /// `false` when it is blocked, missing or failed, so the caller can
    /// fall back to [`Self::key_chord`].
    pub(crate) fn press_menu_shortcut(&self, cmd_char: &str, cmd_modifiers: i64) -> bool {
        keys::press_menu_shortcut(self.target, cmd_char, cmd_modifiers)
    }

    /// Forward one real-time Viewer pointer or scroll event.
    pub(crate) fn send(&self, input: DirectInput) -> Result<(), String> {
        match input {
            DirectInput::PointerDown { x, y, click_count } => {
                gesture::pointer_down(self.target, self.bounds, self.point((x, y)), click_count)
            }
            DirectInput::PointerDrag { x, y } => {
                gesture::pointer_drag(self.target, self.bounds, self.point((x, y)))
            }
            DirectInput::PointerUp { x, y, click_count } => {
                gesture::pointer_up(self.target, self.bounds, self.point((x, y)), click_count)
            }
            DirectInput::Scroll {
                x,
                y,
                dx,
                dy,
                phase,
            } => gesture::scroll_wheel(
                self.target,
                self.bounds,
                self.point((x, y)),
                (dx, dy),
                phase,
            ),
        }
    }
}
