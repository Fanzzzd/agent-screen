//! Peek tile for a connected Phone Screen: its picture at the phone's own shape, with name and status.

use super::{LABEL_HEIGHT, thumb_height};
use crate::i18n::t;
use crate::ui::kit;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::{self, Theme};
use agent_screen_model::phone::PhoneSession;
use gpui::{
    InteractiveElement, IntoElement, MouseButton, ParentElement, Role, StatefulInteractiveElement,
    Styled, WeakEntity, div, prelude::FluentBuilder, px, svg,
};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;

#[expect(
    clippy::too_many_arguments,
    reason = "GPUI tile builder takes phone session, geometry, theme, and callback handles"
)]
pub(super) fn phone_tile(
    phone: &PhoneSession,
    frame: Option<CFRetained<CVPixelBuffer>>,
    active: bool,
    focused: bool,
    tile: f32,
    width: f32,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let phone_id = phone.info.id.clone();
    let group = format!("phone-tile-{phone_id}");
    let label = phone.label();
    let (status_text, status_color, tooltip_text, dot_color) = tile_status(phone, &label, theme);
    let thumb = thumb_height(tile);
    let (fit, radius, picture) = thumbnail(phone, frame, width, thumb, theme);
    let ring = if active {
        theme.accent
    } else if focused {
        theme.accent.opacity(0.6)
    } else {
        gpui::transparent_black()
    };
    let ringed = active || focused;
    let select = shell.clone();
    let select_id = phone_id.clone();
    let remove = shell.clone();
    let remove_id = phone_id.clone();
    div()
        .id(gpui::ElementId::Name(format!("phone-{phone_id}").into()))
        .group(group.clone())
        .role(Role::Button)
        .aria_label(tf!("{label}, {status_text}", "{label}，{status_text}"))
        .tooltip(move |_, cx| kit::hint(tooltip_text.clone(), cx))
        .tooltip_show_delay(crate::ui::shell::TILE_HINT_DELAY)
        .w(px(width))
        .flex()
        .flex_col()
        .active(|s| s.opacity(0.7))
        .on_click(move |_, _, cx| {
            let pid = select_id.clone();
            tell(&select, cx, move |shell, cx| shell.select_phone(pid, cx));
        })
        .child(
            div()
                .w_full()
                .h(px(thumb))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .relative()
                        .w(px(fit.0))
                        .h(px(fit.1))
                        .rounded(px(radius))
                        .overflow_hidden()
                        .child(picture)
                        .child(kit::corner_mask(radius, theme.card))
                        // Open in the Viewer, reached with the arrow keys, or
                        // hovered: a ring, as on a display's tile.
                        .child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(radius))
                                .border(px(if ringed { 2. } else { 0. }))
                                .border_color(ring)
                                .when(!ringed, |ring| {
                                    ring.group_hover(group.clone(), |s| {
                                        s.border(px(1.5)).border_color(theme.label.opacity(0.55))
                                    })
                                }),
                        )
                        .child(
                            div()
                                .id(gpui::ElementId::Name(
                                    format!("remove-phone-{phone_id}").into(),
                                ))
                                .role(Role::Button)
                                .aria_label(t("Remove Device", "移除设备"))
                                .tooltip(|_, cx| kit::hint(t("Remove Device", "移除设备"), cx))
                                .tooltip_show_delay(kit::HINT_DELAY)
                                // A 17 pt disc in a 22 pt hit area, matching display tiles.
                                .absolute()
                                .top(px(4.))
                                .right(px(4.))
                                .size(px(22.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity(0.)
                                .group_hover(group.clone(), |s| s.opacity(1.))
                                .group(format!("remove-phone-{phone_id}"))
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .on_click(move |_, _, cx| {
                                    cx.stop_propagation();
                                    let pid = remove_id.clone();
                                    tell(&remove, cx, move |shell, cx| shell.remove_phone(&pid, cx));
                                })
                                .child(
                                    div()
                                        .size(px(17.))
                                        .rounded_full()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .bg(gpui::black().opacity(0.55))
                                        .group_hover(format!("remove-phone-{phone_id}"), |s| {
                                            s.bg(gpui::black().opacity(0.75))
                                        })
                                        .child(
                                            svg()
                                                .path("icons/close.svg")
                                                .size(px(9.))
                                                .text_color(gpui::white()),
                                        ),
                                ),
                        ),
                ),
        )
        .child(tile_label(group, label, status_text, status_color, dot_color, theme))
}

fn tile_label(
    group: String,
    label: String,
    status_text: String,
    status_color: gpui::Hsla,
    dot_color: gpui::Hsla,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .h(px(LABEL_HEIGHT))
        .flex()
        .flex_col()
        .justify_center()
        .items_center()
        .gap(px(1.))
        .child(
            div()
                .max_w_full()
                .truncate()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.secondary)
                .group_hover(group, |s| s.text_color(theme.label))
                .child(label),
        )
        .child(
            div()
                .max_w_full()
                .flex()
                .items_center()
                .gap(px(4.))
                .child(div().flex_none().size(px(5.5)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(10.5))
                        .text_color(status_color)
                        .child(status_text),
                ),
        )
}

fn tile_status(
    phone: &PhoneSession,
    label: &str,
    theme: &Theme,
) -> (String, gpui::Hsla, String, gpui::Hsla) {
    let platform = t(
        phone.info.platform.display_name_en(),
        phone.info.platform.display_name_zh(),
    );
    let (status_text, status_color) = if phone.takeover {
        (
            t("You're in control", "你正在操作").to_string(),
            theme.accent,
        )
    } else if phone.help_reason.is_some() {
        (t("Needs help", "需要帮助").to_string(), theme.orange)
    } else if phone.owner.is_some() {
        let client = crate::ui::shell::shown_client(phone.agent_name());
        let line =
            match crate::ui::status::intent_detail(phone.purpose.as_deref(), phone.expect_secs) {
                Some(detail) => tf!("{client} active ({detail})", "{client} 使用中（{detail}）"),
                None => tf!("{client} active", "{client} 使用中"),
            };
        (line, theme.accent)
    } else if phone.info.available {
        (
            tf!("{platform} · Ready", "{platform} · 已连接"),
            theme.secondary,
        )
    } else {
        (t("Setup needed", "需要配置").to_string(), theme.orange)
    };
    let tooltip_text = match &phone.user_instruction {
        _ if !phone.info.available && phone.owner.is_none() => tf!(
            "{label}\n{platform}\nOpen it to see how to set it up",
            "{label}\n{platform}\n打开查看配置方法"
        ),
        // The words the agent relayed when it took the phone or asked for
        // control on the user's word, as a display's Viewer shows them.
        Some(words) if phone.owner.is_some() => tf!(
            "{label}\n{status_text}\nThe agent relayed: “{words}”",
            "{label}\n{status_text}\nagent 转达：“{words}”"
        ),
        _ => format!("{label}\n{status_text}"),
    };
    let dot_color: gpui::Hsla = if phone.takeover || phone.owner.is_some() {
        theme.accent
    } else if phone.help_reason.is_some() || !phone.info.available {
        theme.orange
    } else {
        theme.green
    };
    (status_text, status_color, tooltip_text, dot_color)
}

fn thumbnail(
    phone: &PhoneSession,
    frame: Option<CFRetained<CVPixelBuffer>>,
    width: f32,
    thumb: f32,
    theme: &Theme,
) -> ((f32, f32), f32, gpui::AnyElement) {
    // Like a portrait display's tile: the phone takes its own shape at the
    // thumbnail's full height, centered, with the corners of its glass and
    // a ring that follows them. The tile is only as wide as that picture
    // (or its labels), not a display's slot.
    let size = phone.info.logical_size();

    let fit = (width / crate::num::to_f32(size.0)).min(thumb / crate::num::to_f32(size.1));
    let fit = (
        crate::num::to_f32(size.0) * fit,
        crate::num::to_f32(size.1) * fit,
    );
    let ratio = theme::phone_screen_ratio(phone.info.platform);
    let radius = theme::phone_screen_radius(
        ratio,
        gpui::Bounds::new(
            gpui::point(px(0.), px(0.)),
            gpui::size(px(fit.0), px(fit.1)),
        ),
    );
    let picture = match frame {
        Some(frame) if phone.info.available => {
            theme::phone_picture(frame, phone.info.screen_size).into_any_element()
        }
        _ => div()
            .size_full()
            .bg(theme.screen_empty)
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .path("icons/phone.svg")
                    .size(px(16.))
                    .text_color(gpui::white().opacity(0.7)),
            )
            .into_any_element(),
    };
    (fit, radius, picture)
}
