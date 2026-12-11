//! The pieces every card and Settings window shares: tones, badges, the
//! card family's metrics, buttons, titles and hover hints.

mod button;
mod card;
mod hint;

pub use button::{Keyboard, button, click_button, key_button, key_button_if, ring_shadow};
pub use card::{
    card_button, forget_painted, label_row, painted, painted_button, painted_buttons, reason_text,
    title_row,
};
pub use hint::{HINT_DELAY, hint};

pub const PADDING: f32 = 14.;
pub const GAP: f32 = 8.;
pub const TITLE: f32 = 20.;
/// Two lines of the reason; the tooltip has all of it.
pub const REASON: f32 = 36.;
pub const LABEL: f32 = 16.;
pub const BUTTONS: f32 = 30.;
pub const RADIUS: f32 = 18.;

/// How a card button stands out.
#[derive(Clone, Copy, PartialEq)]
pub enum Tone {
    /// Orange, with the hand: the Help Card's step-in buttons.
    Orange,
    Plain,
    /// Red text with a stop mark: ending an Input Grant.
    Stop,
    /// The accent color, with no mark: the Bug Report Card's Open on GitHub.
    Accent,
}

/// What a waiting card's badge says: a request for the user's approval
/// (a window, the mouse), or any other request that waits for them.
#[derive(Clone, Copy)]
pub enum Badge {
    Approval,
    Waiting,
}

/// Chinese sets a little tighter: its glyphs fill the em, so Latin
/// leading reads loose.
pub fn zh() -> bool {
    crate::i18n::lang() == crate::i18n::Lang::ZhHans
}

/// Minutes and seconds: 01:05.
pub fn clock(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// Digits of one width, so a ticking clock doesn't jitter.
pub fn tabular() -> gpui::FontFeatures {
    gpui::FontFeatures(std::sync::Arc::new(vec![("tnum".into(), 1)]))
}
