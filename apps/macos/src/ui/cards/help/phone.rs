//! The Help Card for a connected phone: its Phone Access Request, Control Request or Help Request.

use super::HelpCard;
use super::body::{buttons, caption, card};
use super::picture;
use crate::i18n::t;
use crate::ui::kit::{Badge, HINT_DELAY, THUMB_RADIUS, Tone, card_button, corner_mask, hint};
use crate::ui::shell::tell;
use crate::ui::theme::{self, Theme};
use agent_screen_model::phone::{PhoneCard, PhoneId};
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, div, px,
};

impl HelpCard {
    /// The card for a connected phone: its Phone Access Request, its
    /// Control Request during a Takeover, or its Help Request, each as a
    /// display's (ADR 0033).
    pub(super) fn render_phone(
        &mut self,
        phone: PhoneCard,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let req_id = match phone {
            PhoneCard::Access(id) => id,
            PhoneCard::Control(id) => return self.render_phone_control(id, theme, cx),
            PhoneCard::Help(id) => return self.render_phone_help(id, theme, cx),
        };
        let core = self.core.read(cx);
        let Some(req) = core.phones.requests.iter().find(|r| r.id == req_id) else {
            return div().into_any_element();
        };
        let agent = crate::ui::shell::shown_client(&req.owner.client);
        let phone_name = req.phone_name.clone();
        let choices = core.catalog.lookups.get(&req_id);
        let adding = choices.is_some();
        let multiple = choices.is_some_and(|ids| ids.len() > 1);
        let next_shell = self.shell.clone();
        let platform_label = t(
            req.platform.display_name_en(),
            req.platform.display_name_zh(),
        );
        let title = tf!(
            "{agent} asks to control {phone_name}",
            "{agent} 想要操控 {phone_name}"
        );
        let mut body = if let Some(holder) = &req.held_by {
            tf!(
                "{holder} is currently using this phone. Allow hands control to {agent}.",
                "{holder} 正在使用这台手机。允许后会把控制权交给 {agent}。"
            )
        } else if let Some(reason) = &req.reason {
            reason.clone()
        } else {
            t(
                "Allow lets it see and operate this phone screen. You can take over anytime in the Viewer.",
                "允许后它可查看并操控手机画面。随时可在 Viewer 中接手操作。",
            )
            .to_string()
        };
        if req.kept_note {
            body = format!("{body} {}", t("You kept this phone.", "你保留了这台手机。"));
        }
        let caption_text = if adding {
            let route = core
                .catalog
                .found
                .get(&req.phone_id)
                .map(crate::ui::device_card::route_detail)
                .unwrap_or_default();
            tf!(
                "Visible until removed · {route}",
                "添加后对 Agent 可见，直到移除 · {route}"
            )
        } else {
            format!("{platform_label} · {phone_name}")
        };
        let (allow_shell, decline_shell) = (self.shell.clone(), self.shell.clone());
        card(title, body, Badge::Approval, theme)
            .child(caption(caption_text, theme))
            .child(
                buttons()
                    .children(multiple.then(|| {
                        card_button("phone-next", t("Next", "下一台"), Tone::Plain, theme)
                            .px(px(8.))
                            .on_click(move |_, _, cx| {
                                tell(&next_shell, cx, move |shell, cx| {
                                    shell.next_phone_candidate(req_id, cx);
                                });
                            })
                    }))
                    .child(
                        card_button(
                            "phone-allow",
                            if adding {
                                t("Add & Allow", "添加并允许")
                            } else {
                                t("Allow", "允许")
                            },
                            Tone::Orange,
                            theme,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            tell(&allow_shell, cx, move |shell, cx| {
                                shell.answer_phone_access(req_id, true, cx);
                            });
                        }),
                    )
                    .child(
                        card_button("phone-decline", t("Decline", "拒绝"), Tone::Plain, theme)
                            .px(px(16.))
                            .on_click(move |_, _, cx| {
                                tell(&decline_shell, cx, move |shell, cx| {
                                    shell.answer_phone_access(req_id, false, cx);
                                });
                            }),
                    ),
            )
            .into_any_element()
    }

    /// A phone's Control Request during a Takeover, as a display's: the
    /// agent's reason, with Let It Continue or Keep Control.
    fn render_phone_control(
        &mut self,
        id: PhoneId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let core = self.core.read(cx);
        let Some(phone) = core.phones.get(&id) else {
            return div().into_any_element();
        };
        let Some(reason) = phone.control_request.clone() else {
            return div().into_any_element();
        };
        let agent = crate::ui::shell::shown_client(phone.agent_name());
        let label = phone.label();
        let (give, keep) = (self.shell.clone(), self.shell.clone());
        let (give_id, keep_id) = (id.clone(), id);
        card(
            tf!("{agent} asks to continue", "{agent} 想继续操作"),
            reason,
            Badge::Waiting,
            theme,
        )
        .child(caption(label, theme))
        .child(
            buttons()
                .child(
                    card_button(
                        "phone-control-continue",
                        t("Let It Continue", "让它继续"),
                        Tone::Orange,
                        theme,
                    )
                    .flex_1()
                    .on_click(move |_, _, cx| {
                        let id = give_id.clone();
                        tell(&give, cx, move |shell, cx| shell.phone_hand_back(&id, cx));
                    }),
                )
                .child(
                    card_button(
                        "phone-control-keep",
                        t("Keep Control", "保持接手"),
                        Tone::Plain,
                        theme,
                    )
                    .px(px(16.))
                    .on_click(move |_, _, cx| {
                        let id = keep_id.clone();
                        tell(&keep, cx, move |shell, cx| {
                            shell.phone_keep_control(&id, cx);
                        });
                    }),
                ),
        )
        .into_any_element()
    }

    /// A phone's Help Request, as a display's: its picture, which opens
    /// the Viewer, the reason, and Take Over, Continue or Later.
    fn render_phone_help(
        &mut self,
        id: PhoneId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let core = self.core.read(cx);
        let Some(phone) = core.phones.get(&id) else {
            return div().into_any_element();
        };
        let Some(reason) = phone.help_reason.clone() else {
            return div().into_any_element();
        };
        let agent = crate::ui::shell::shown_client(phone.agent_name());
        let label = phone.label();
        let fit = picture(phone.info.logical_size());
        let screen = phone.info.screen_size;
        let picture = match self.phone_streams.read(cx).frame(&id) {
            Some(frame) => theme::phone_picture(frame, screen).into_any_element(),
            None => div().size_full().into_any_element(),
        };
        let (open, take_over, go_on, later) = (
            self.shell.clone(),
            self.shell.clone(),
            self.shell.clone(),
            self.shell.clone(),
        );
        let (open_id, take_id, go_id, later_id) = (id.clone(), id.clone(), id.clone(), id);
        card(
            tf!("{agent} needs your help", "{agent} 需要你的协助"),
            reason,
            Badge::Waiting,
            theme,
        )
        .child(
            div()
                .id("phone-help-picture")
                .flex()
                .justify_center()
                .role(Role::Button)
                .aria_label(t("Open in Viewer", "在 Viewer 中打开"))
                .tooltip(|_, cx| hint(t("Open in Viewer", "在 Viewer 中打开"), cx))
                .tooltip_show_delay(HINT_DELAY)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    let id = open_id.clone();
                    tell(&open, cx, move |shell, cx| shell.select_phone(id, cx));
                })
                .child(
                    div()
                        .relative()
                        .w(px(fit.0))
                        .h(px(fit.1))
                        .rounded(px(THUMB_RADIUS))
                        .overflow_hidden()
                        .bg(theme.screen_empty)
                        .child(picture)
                        .child(corner_mask(THUMB_RADIUS, theme.asking_card))
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(THUMB_RADIUS))
                                .hover(|s| s.border(px(2.)).border_color(theme.orange)),
                        ),
                ),
        )
        .child(caption(label, theme))
        .child(
            buttons()
                .child(
                    card_button(
                        "phone-help-take-over",
                        t("Take Over", "接手操作"),
                        Tone::Orange,
                        theme,
                    )
                    .flex_1()
                    .on_click(move |_, _, cx| {
                        let id = take_id.clone();
                        tell(&take_over, cx, move |shell, cx| {
                            shell.phone_open_for_help(&id, cx);
                        });
                    }),
                )
                .child(
                    card_button(
                        "phone-help-continue",
                        t("Continue", "继续"),
                        Tone::Plain,
                        theme,
                    )
                    .px(px(16.))
                    .on_click(move |_, _, cx| {
                        let id = go_id.clone();
                        tell(&go_on, cx, move |shell, cx| shell.phone_continue(&id, cx));
                    }),
                )
                .child(
                    card_button("phone-help-later", t("Later", "稍后"), Tone::Plain, theme)
                        .px(px(16.))
                        .on_click(move |_, _, cx| {
                            let id = later_id.clone();
                            tell(&later, cx, move |shell, cx| shell.phone_help_later(&id, cx));
                        }),
                ),
        )
        .into_any_element()
    }
}
