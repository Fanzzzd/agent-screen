//! The phone's keys: the dock under the screen and the side keys beside
//! the card.

use super::super::{
    PHONE_CONTROL, PHONE_DOCK, PHONE_HEADER, PHONE_INSET, PHONE_KEY_DEPTH, PHONE_KEY_DEPTH_HOVER,
    PHONE_KEY_DEPTH_PRESSED, PHONE_KEY_GUTTER, PHONE_KEY_REACH, Viewer, measure,
};
use crate::i18n::t;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::{self, Theme};
use agent_screen_model::phone::{PhoneId, PhoneKey, PhoneSession};
use agent_screen_model::phone_caps::{dock_keys, side_keys};
use gpui::{
    InteractiveElement, IntoElement, MouseButton, ParentElement, Role, SharedString,
    StatefulInteractiveElement, Styled, WeakEntity, div, prelude::FluentBuilder, px,
};

/// A dock key's element id, title and tooltip.
fn dock_label(key: PhoneKey, is_ios: bool) -> Option<(&'static str, &'static str, &'static str)> {
    match key {
        PhoneKey::Back => Some((
            "phone-back",
            t("Back", "返回"),
            t("Android Back", "返回上一级"),
        )),
        PhoneKey::Home => Some((
            "phone-home",
            t("Home", "主屏"),
            t("Home Screen (⌘1)", "返回主屏幕 (⌘1)"),
        )),
        PhoneKey::Recents => Some((
            "phone-recents",
            if is_ios {
                t("Switcher", "多任务")
            } else {
                t("Recents", "多任务")
            },
            if is_ios {
                t("App Switcher (⌘2)", "应用切换器 (⌘2)")
            } else {
                t("Recent Apps (⌘2)", "最近应用 (⌘2)")
            },
        )),
        PhoneKey::Menu => Some((
            "phone-menu",
            t("Spotlight", "搜索"),
            t("Spotlight Search (⌘3)", "聚焦搜索 (⌘3)"),
        )),
        _ => None,
    }
}

impl Viewer {
    /// The phone's dock keys, derived from its live connection capabilities:
    /// one capsule, segmented, as wide as the screen above it and
    /// concentric with the card's bottom corners. On a landscape phone it
    /// stops growing and centers.
    pub(super) fn phone_dock(&self, phone: &PhoneSession, theme: &Theme) -> gpui::Div {
        let caps = crate::phone::caps(&phone.info);
        let is_ios = phone.info.platform.is_ios();
        let dock_keys: Vec<(&'static str, &'static str, &'static str, PhoneKey)> =
            dock_keys(caps.keys, phone.info.platform)
                .into_iter()
                .filter_map(|key| {
                    dock_label(key, is_ios).map(|(id, title, tip)| (id, title, tip, key))
                })
                .collect();

        // One capsule, segmented, as wide as the screen above it and
        // concentric with the card's bottom corners. On a landscape phone it
        // stops growing and centers.
        let count = dock_keys.len();
        let mut dock_bar = div()
            .flex_1()
            .max_w(px(420.))
            .h(px(PHONE_CONTROL))
            .flex()
            .items_center()
            .rounded_full()
            .bg(theme.control);
        for (index, (elem_id, title, tip, key)) in dock_keys.into_iter().enumerate() {
            let pid = phone.info.id.clone();
            let shell = self.shell.clone();
            if index > 0 {
                dock_bar = dock_bar.child(
                    div()
                        .flex_none()
                        .w(px(1.))
                        .h(px(14.))
                        .bg(theme.secondary.opacity(0.25)),
                );
            }
            dock_bar = dock_bar.child(
                div()
                    .id(elem_id)
                    .role(Role::Button)
                    .aria_label(title)
                    .tooltip(move |_, cx| crate::ui::shell::hint(tip, cx))
                    .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(8.))
                    // GPUI clips to rectangles, so the end segments round
                    // their outer side for the hover to match the capsule.
                    .when(index == 0, Styled::rounded_l_full)
                    .when(index + 1 == count, Styled::rounded_r_full)
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.label)
                    .hover(|s| s.bg(theme.control_hover))
                    .active(|s| s.opacity(0.7))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        let pid = pid.clone();
                        tell(&shell, cx, move |shell, cx| shell.phone_key(pid, key, cx));
                    })
                    .child(div().min_w_0().truncate().child(title))
                    .child(measure(elem_id)),
            );
        }

        div()
            .flex_none()
            .h(px(PHONE_DOCK))
            .px(px(PHONE_INSET))
            .flex()
            .items_center()
            .justify_center()
            .when(count > 0, |d| d.child(dock_bar))
    }

    /// The side keys the phone can press, beside the screen's upper half:
    /// on the left the mute switch and the two volume keys, on the right
    /// the power key. A phone on its side shows none, and with none the
    /// card has no gutter beside it.
    pub(super) fn with_side_keys(
        &self,
        card: gpui::Stateful<gpui::Div>,
        phone: &PhoneSession,
        screen_size: (f64, f64),
        theme: &Theme,
    ) -> gpui::AnyElement {
        let caps = crate::phone::caps(&phone.info);
        let portrait = screen_size.1 >= screen_size.0;
        let keys = if portrait {
            side_keys(caps.keys)
        } else {
            Vec::new()
        };
        let rail = |right: bool| {
            div()
                .absolute()
                .top(px(PHONE_HEADER + 1.))
                .bottom(px(PHONE_DOCK + 1.))
                .w(px(PHONE_KEY_GUTTER + PHONE_KEY_REACH))
                .map(|d| if right { d.right_0() } else { d.left_0() })
        };
        let span = |key| match key {
            PhoneKey::Mute => (0.17, 0.045),
            PhoneKey::VolumeUp => (0.255, 0.085),
            PhoneKey::VolumeDown => (0.37, 0.085),
            _ => (0.27, 0.13),
        };
        let mut rails = [rail(false), rail(true)];
        for &(key, right) in &keys {
            let rail = &mut rails[usize::from(right)];
            *rail = std::mem::replace(rail, div()).child(side_key(
                key,
                span(key),
                right,
                phone.info.available,
                phone.info.id.clone(),
                self.shell.clone(),
                theme,
            ));
        }
        let [left, right] = rails;
        let (has_left, has_right) = (keys.iter().any(|(_, r)| !r), keys.iter().any(|(_, r)| *r));
        let card = card.when(!self.morphing && !self.collapsing, |d| {
            let gutter = if keys.is_empty() {
                0.
            } else {
                2. * f64::from(PHONE_KEY_GUTTER)
            };
            d.child(super::super::resize::handles(
                agent_screen_model::viewer_frame::ResizeLimits {
                    minimum: (super::super::PHONE_MIN_WIDTH + gutter, 500.),
                    aspect: screen_size.0 / screen_size.1,
                },
            ))
        });

        theme::in_margin(
            div()
                .size_full()
                .relative()
                .flex()
                .when(!keys.is_empty(), |d| d.px(px(PHONE_KEY_GUTTER)))
                .child(card)
                .when(has_left, |d| d.child(left))
                .when(has_right, |d| d.child(right)),
        )
        .into_any_element()
    }
}

/// One of a phone's side keys: a machined nub in the card's own fill and
/// edge, standing `PHONE_KEY_DEPTH` off the card. It reaches out a point
/// under the pointer and sinks in while pressed. While the phone is not
/// available, it stays in place, quieter.
/// `span` is the key's top and length as fractions of the rail beside the
/// screen.
fn side_key(
    key: PhoneKey,
    (top, len): (f32, f32),
    right: bool,
    available: bool,
    phone: PhoneId,
    shell: WeakEntity<Shell>,
    theme: &Theme,
) -> impl IntoElement {
    let (id, group, name) = match key {
        PhoneKey::Mute => ("phone-key-mute", "phone-key-mute-g", t("Mute", "静音")),
        PhoneKey::VolumeUp => (
            "phone-key-volume-up",
            "phone-key-volume-up-g",
            t("Volume Up", "调高音量"),
        ),
        PhoneKey::VolumeDown => (
            "phone-key-volume-down",
            "phone-key-volume-down-g",
            t("Volume Down", "调低音量"),
        ),
        _ => (
            "phone-key-power",
            "phone-key-power-g",
            t("Power / Lock", "电源 / 锁屏"),
        ),
    };
    let tip: SharedString = name.into();
    let live = available;

    let nub = div()
        .id(id)
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(PHONE_KEY_DEPTH))
        .bg(theme.card)
        .border_color(theme.card_border)
        .border_t_1()
        .border_b_1()
        .map(|d| {
            // Flush with the card's outer edge, open toward it.
            if right {
                d.left(px(PHONE_KEY_REACH)).border_r_1().rounded_r(px(1.5))
            } else {
                d.right(px(PHONE_KEY_REACH)).border_l_1().rounded_l(px(1.5))
            }
        })
        .when(!live, |d| d.opacity(0.5))
        .when(live, |d| {
            d.group_hover(group, |s| {
                s.w(px(PHONE_KEY_DEPTH_HOVER))
                    .border_color(theme.secondary.opacity(0.55))
            })
            .group_active(group, |s| s.w(px(PHONE_KEY_DEPTH_PRESSED)))
        });

    div()
        .id(group)
        .group(group)
        .role(Role::Button)
        .aria_label(name)
        .tooltip(move |_, cx| crate::ui::shell::hint(tip.clone(), cx))
        .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
        .absolute()
        .left_0()
        .right_0()
        .top(gpui::relative(top))
        .h(gpui::relative(len))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(live, |d| {
            d.on_click(move |_, _, cx| {
                let phone = phone.clone();
                tell(&shell, cx, move |shell, cx| shell.phone_key(phone, key, cx));
            })
        })
        .child(nub)
        .child(measure(id))
}
