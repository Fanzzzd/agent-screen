//! The Resumed card: drops from the menu bar icon, in the Help Card's
//! family, when an agent ended a Takeover itself after a Done Signal
//! (ADR 0027). It names the agent and gives its reason, with Take Over,
//! which opens the display and takes it over again, and OK. It leaves
//! after `RESUMED_NOTICE`, or when the user takes the display over again
//! another way. Notices from several displays show one after another;
//! one waits while the Help Card or Peek shows.

use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::kit::{
    self, BUTTONS, GAP, PADDING, RADIUS, REASON, TITLE, Tone, card_button, reason_text, title_row,
};
use crate::ui::shell::{Shell, tell};
use crate::ui::theme;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};

/// One line under the reason: what Take Over does.
const NOTE: f32 = 16.;

/// The card's height: fixed, so the panel can be placed before it paints.
pub(crate) fn height() -> f32 {
    PADDING * 2. + TITLE + REASON + NOTE + BUTTONS + GAP * 3.
}

/// What the card shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Shown {
    pub display: DisplayId,
    pub agent: String,
    pub reason: String,
}

pub(crate) struct ResumedCard {
    shell: WeakEntity<Shell>,
    pub shown: Option<Shown>,
}

impl ResumedCard {
    pub(crate) fn new(shell: WeakEntity<Shell>) -> Self {
        Self { shell, shown: None }
    }
}

impl Render for ResumedCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(kit::Panel::Floating, RADIUS, self.card(window, cx))
    }
}

impl ResumedCard {
    fn card(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let zh = kit::zh();
        let Some(shown) = self.shown.clone() else {
            return div().id("resumed-card");
        };
        let (take, ok) = (self.shell.clone(), self.shell.clone());
        let display = shown.display;
        let title = tf!("{} continued", "{} 已继续", shown.agent);
        div()
            .id("resumed-card")
            .role(Role::Dialog)
            .aria_label(SharedString::from(title.clone()))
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
            .child(title_row("icons/alert.svg", theme.orange, title, None))
            .child(reason_text(shown.reason, zh).h(px(REASON)))
            .child(
                div()
                    .h(px(NOTE))
                    .flex_none()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .line_clamp(1)
                    .text_ellipsis()
                    .text_color(theme.secondary)
                    .child(t(
                        "It judged your step done. Not yet? Take over again.",
                        "它判断你已完成。未完成可重新接手。",
                    )),
            )
            .child(
                div()
                    .h(px(BUTTONS))
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .child(
                        card_button(
                            "resumed-take-over",
                            t("Take Over", "接手操作"),
                            Tone::Accent,
                            &theme,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            tell(&take, cx, move |shell, cx| {
                                shell.resumed_take_over(display, cx);
                            });
                        }),
                    )
                    .child(
                        card_button("resumed-ok", t("OK", "好"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, _, cx| {
                                tell(&ok, cx, move |shell, cx| shell.dismiss_resumed(display, cx));
                            }),
                    ),
            )
    }
}
