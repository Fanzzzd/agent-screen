//! Shared GPUI 0.3 design system for Agent Screen across macOS, Windows, and Linux.
//!
//! Holds the single canonical icon set, Light/Dark color tokens, elevation shadows,
//! AppKit-measured button metrics, keyboard-accessible controls, floating card
//! anatomy, and Settings/Shell widgets without any OS-specific FFI.

pub mod assets;
pub mod button;
pub mod card;
pub mod chrome;
pub mod corners;
pub mod elevation;
pub mod hint;
pub mod kbd;
pub mod metrics;
pub mod theme;
pub mod widgets;

pub use assets::{Assets, ICON_PATHS};
pub use button::{
    Fill, Keyboard, Tone, button, click_button, icon_button, key_button, key_button_if,
    small_key_button,
};
pub use chrome::{BadgeTone, display_bezel, empty_state, notice_banner, status_badge};
pub use corners::{corner_mask, paint_corner_mask};
pub use elevation::{FOCUS_RING, Panel, focus_ring, inset_glow, inset_ring};
pub use hint::{HINT_DELAY, hint};
pub use kbd::{Keycap, kbd_chord};
pub use metrics::{
    BUTTONS, ButtonSize, GAP, LABEL, PADDING, RADIUS, REASON, THUMB_RADIUS, TITLE, clock, tabular,
};
pub use theme::{
    Theme, ceil_count, count_f32, count_f64, fit_contain, palette, phone_screen_radius,
    phone_screen_ratio, set_accent, theme, theme_for_appearance,
};
