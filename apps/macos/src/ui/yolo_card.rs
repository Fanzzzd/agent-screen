//! The YOLO Resumed card: drops from the menu bar icon, in the Help
//! Card's family, at the launch after Agent Screen's own update restart
//! brought YOLO back on (ADR 0037). It says so, with Stop, which switches
//! to Ask, and OK, which leaves YOLO on. It stays until answered, and goes
//! when YOLO ends another way. It waits while the Help Card, the Resumed
//! card, the Bug Report Card or Peek shows.

use super::help_card::{
    self, BUTTONS, GAP, PADDING, RADIUS, REASON, TITLE, Tone, card_button, reason_text, title_row,
};
use super::shell::{Shell, tell};
use super::theme;
use crate::i18n::t;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};

/// The card's height: fixed, so the panel can be placed before it paints.
pub fn height() -> f32 {
    PADDING * 2. + TITLE + REASON + BUTTONS + GAP * 2.
}

pub struct YoloCard {
    shell: WeakEntity<Shell>,
}

impl YoloCard {
    pub fn new(shell: WeakEntity<Shell>) -> Self {
        Self { shell }
    }
}

impl Render for YoloCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(RADIUS, self.card(window, cx))
    }
}

impl YoloCard {
    fn card(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let zh = help_card::zh();
        let (stop, ok) = (self.shell.clone(), self.shell.clone());
        let title = t("YOLO is back on after the update", "更新后已恢复 YOLO");
        div()
            .id("yolo-resumed-card")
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
                "icons/autonomy.svg",
                theme.red,
                title.into(),
                None,
            ))
            .child(
                reason_text(
                    t(
                        "Agent Screen kept YOLO on through its update restart. Stop switches to Ask.",
                        "Agent Screen 更新重启后保留了 YOLO。停止后切换到询问。",
                    )
                    .into(),
                    zh,
                )
                .h(px(REASON))
                .text_color(theme.secondary),
            )
            .child(
                div()
                    .h(px(BUTTONS))
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .child(
                        card_button("yolo-resumed-stop", t("Stop", "停止"), Tone::Stop, &theme)
                            .flex_1()
                            .on_click(move |_, _, cx| {
                                tell(&stop, cx, |shell, cx| shell.yolo_resumed_stop(cx))
                            }),
                    )
                    .child(
                        card_button("yolo-resumed-ok", t("OK", "好"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, _, cx| {
                                tell(&ok, cx, |shell, cx| shell.yolo_resumed_ok(cx))
                            }),
                    ),
            )
    }
}
