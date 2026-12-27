//! Shared UI kit re-exports from `agent_screen_ui`, plus macOS-specific card
//! helpers (`CVPixelBuffer` thumbnailing and painted-button debug bounds).

mod card;
#[cfg(test)]
mod metrics;

pub(crate) use agent_screen_ui::elevation;
#[cfg(test)]
pub(crate) use agent_screen_ui::small_key_button;
pub(crate) use agent_screen_ui::{
    BUTTONS, ButtonSize, Fill, GAP, HINT_DELAY, Keyboard, Keycap, LABEL, PADDING, Panel, RADIUS,
    REASON, THUMB_RADIUS, TITLE, Tone, button, click_button, clock, corner_mask, hint, kbd_chord,
    key_button, key_button_if, paint_corner_mask, tabular,
};
pub(crate) use card::{
    button_row, card_button, corner_close, dialog, display_thumb, forget_painted, label_row,
    painted, painted_button, painted_buttons, progress_bar, reason_text, title_row,
};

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
