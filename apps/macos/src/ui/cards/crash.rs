//! The crash card: drops from the menu bar icon once, in the Help Card's
//! family, at the launch after Agent Screen quit unexpectedly (issue #379,
//! `agent_screen_model::crash`). Report… puts the crash on the Bug Report
//! Card, redacted, for the user to review before anything is sent; Dismiss
//! drops it. It waits while the Help Card, the Resumed card, the Bug
//! Report Card or Peek shows.

use crate::i18n::t;
use crate::ui::kit::{BUTTONS, GAP, PADDING, RADIUS, TITLE, Tone, card_button, title_row};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};

/// The card's height: fixed, so the panel can be placed before it paints.
pub(crate) fn height() -> f32 {
    PADDING * 2. + TITLE + BUTTONS + GAP
}

pub(crate) struct CrashCard {
    shell: WeakEntity<Shell>,
}

impl CrashCard {
    pub(crate) fn new(shell: WeakEntity<Shell>) -> Self {
        Self { shell }
    }
}

impl Render for CrashCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(
            crate::ui::kit::Panel::Floating,
            RADIUS,
            self.card(window, cx),
        )
    }
}

impl CrashCard {
    fn card(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let (report, dismiss) = (self.shell.clone(), self.shell.clone());
        let title = t(
            "Agent Screen quit unexpectedly.",
            "Agent Screen 意外退出了。",
        );
        div()
            .id("crash-card")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .p(px(PADDING - 1.))
            .bg(theme.card)
            .border_2()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .text_color(theme.label)
            .child(title_row(
                "icons/alert.svg",
                theme.orange,
                title.into(),
                None,
            ))
            .child(
                div()
                    .h(px(BUTTONS))
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .child(
                        card_button("crash-report", t("Report…", "报告…"), Tone::Accent, &theme)
                            .flex_1()
                            .on_click(move |_, _, cx| {
                                tell(&report, cx, Shell::report_crash);
                            }),
                    )
                    .child(
                        card_button("crash-dismiss", t("Dismiss", "忽略"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, _, cx| {
                                tell(&dismiss, cx, Shell::dismiss_crash);
                            }),
                    ),
            )
    }
}
