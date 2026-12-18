//! The pieces every card and Settings window shares: tones, badges, the
//! card family's metrics, buttons, titles and hover hints.

mod button;
mod card;
mod corners;
pub(crate) mod elevation;
mod hint;

pub(crate) use button::{
    Keyboard, button, click_button, key_button, key_button_if, small_key_button,
};
pub(crate) use card::{
    button_row, card_button, dialog, display_thumb, forget_painted, label_row, painted,
    painted_button, painted_buttons, reason_text, title_row,
};
pub(crate) use corners::{corner_mask, paint_corner_mask};
pub(crate) use elevation::Panel;
pub(crate) use hint::{HINT_DELAY, hint};

pub(crate) const PADDING: f32 = 14.;
pub(crate) const GAP: f32 = 8.;
pub(crate) const TITLE: f32 = 20.;
/// Two lines of the reason; the tooltip has all of it.
pub(crate) const REASON: f32 = 36.;
pub(crate) const LABEL: f32 = 16.;
pub(crate) const BUTTONS: f32 = 30.;
pub(crate) const RADIUS: f32 = 18.;
pub(crate) const THUMB_RADIUS: f32 = 9.;

/// Leave room for the continuous curve at both ends of a text control.
pub(crate) fn control_radius(height: f32) -> gpui::Pixels {
    gpui::px(height * 0.4)
}

/// How a card button stands out.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Tone {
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
pub(crate) enum Badge {
    Approval,
    Waiting,
}

/// Chinese sets a little tighter: its glyphs fill the em, so Latin
/// leading reads loose.
pub(crate) fn zh() -> bool {
    crate::i18n::lang() == crate::i18n::Lang::ZhHans
}

/// Minutes and seconds: 01:05.
pub(crate) fn clock(seconds: u64) -> String {
    format!("{:02}:{:02}", seconds / 60, seconds % 60)
}

/// Digits of one width, so a ticking clock doesn't jitter.
pub(crate) fn tabular() -> gpui::FontFeatures {
    gpui::FontFeatures::new([(gpui::FontFeatureTag::expect_valid(*b"tnum"), 1)])
}
