//! Settings controls re-exported from `agent_screen_ui::widgets`, with
//! macOS's localized Cancel label bound onto `confirm_box`.

use crate::i18n::t;
use crate::ui::theme::Theme;
pub(super) use agent_screen_ui::widgets::{
    Frame, busy, done, dot, link, pane_header, pane_status, row, section, segmented, small_button,
    state, title, toggle,
};
use gpui::{AnyElement, App, Hsla, SharedString};

/// An inline confirmation under the row that asked: what turning it on
/// allows and how it ends, Cancel, and the verb in `color`.
#[expect(
    clippy::too_many_arguments,
    reason = "macOS confirm_box wrapper mirrors agent_screen_ui::widgets::confirm_box"
)]
pub(super) fn confirm_box(
    id: &'static str,
    color: Hsla,
    question: &'static str,
    body: impl Into<SharedString>,
    verb: &'static str,
    inset: bool,
    theme: &Theme,
    cancel: impl Fn(&mut App) + 'static,
    go: impl Fn(&mut App) + 'static,
) -> AnyElement {
    agent_screen_ui::widgets::confirm_box(
        id,
        color,
        question,
        body,
        t("Cancel", "取消"),
        verb,
        inset,
        theme,
        cancel,
        go,
    )
}
