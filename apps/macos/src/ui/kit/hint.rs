//! Hover hints, the dark bubble over any control.

use gpui::{
    AnyView, App, AppContext, Context, IntoElement, ParentElement, Render, SharedString, Styled,
    Window, div, px,
};

/// How long the pointer rests on a control before its hint shows.
pub(crate) const HINT_DELAY: std::time::Duration = std::time::Duration::from_millis(300);

/// A hover hint.
struct Hint(SharedString);

impl Render for Hint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        // The same dark bubble in light and dark mode, like a macOS tooltip
        // over media.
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

pub(crate) fn hint(text: impl Into<SharedString>, cx: &mut App) -> AnyView {
    cx.new(|_| Hint(text.into())).into()
}
