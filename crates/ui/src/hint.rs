//! Hover hints: the dark tooltip bubble shown over controls.

use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, px,
};
use std::time::Duration;

/// How long the pointer rests on a control before its hint shows.
pub const HINT_DELAY: Duration = Duration::from_millis(300);

struct Hint(SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px(px(8.))
            .py(px(4.))
            .rounded(px(6.))
            .max_w(px(360.))
            .bg(gpui::black().opacity(0.85))
            .text_size(px(12.))
            .font_weight(gpui::FontWeight::MEDIUM)
            .text_color(gpui::white())
            .child(self.0.clone())
    }
}

/// Build a hover hint view displaying `text`.
#[must_use]
pub fn hint(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    cx.new(|_| Hint(text.into())).into()
}
