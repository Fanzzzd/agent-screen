//! The Add Device card: drops from the menu bar icon when the user clicks
//! "+ Add Device" in Peek or "Add Device…" in the menu. Shows connected
//! phones that were previously removed so they can be added back in one click,
//! lists currently connected phones, and explains how to connect iPhone,
//! Android, or Simulator devices.

use super::help_card::{BUTTONS, GAP, PADDING, RADIUS, TITLE, Tone, card_button, title_row};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::core::Core;
use crate::i18n::t;
use agent_screen_model::phone::{PhoneId, PhoneSession};
use gpui::{
    Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement, Render, Role,
    SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder, px, svg,
};

pub const WIDTH: f32 = 340.;
const SECTION_HEADER: f32 = 16.;
const DEVICE_ROW: f32 = 34.;
const GUIDE_ROW: f32 = 46.;
const MAX_ROWS: usize = 6;

/// Compute card height for the current device lists so the panel can be sized
/// cleanly before painting.
pub fn height(removed: usize, active: usize, has_offline_removed: bool) -> f32 {
    let mut h = PADDING * 2. + TITLE + BUTTONS + GAP;
    let shown_removed = removed.min(MAX_ROWS);
    if shown_removed > 0 {
        h += GAP
            + SECTION_HEADER
            + 4.
            + shown_removed as f32 * DEVICE_ROW
            + shown_removed.saturating_sub(1) as f32 * 4.;
    }
    let shown_active = active.min(MAX_ROWS);
    if shown_active > 0 {
        h += GAP
            + SECTION_HEADER
            + 4.
            + shown_active as f32 * DEVICE_ROW
            + shown_active.saturating_sub(1) as f32 * 4.;
    }
    // Three concise platform connection tips (iPhone, Android, Simulator).
    h += GAP + SECTION_HEADER + 4. + 3. * GUIDE_ROW + 12.;
    if has_offline_removed {
        h += GAP + 26.;
    }
    h
}

pub struct DeviceCard {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
}

impl DeviceCard {
    pub fn new(shell: WeakEntity<Shell>, core: Entity<Core>, cx: &mut Context<Self>) -> Self {
        cx.observe(&core, |_, _, cx| cx.notify()).detach();
        Self { shell, core }
    }
}

impl Render for DeviceCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::shadowed(RADIUS, self.card(window, cx))
    }
}

impl DeviceCard {
    fn card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let core = self.core.read(cx);
        let removed: Vec<PhoneRowData> = core
            .phones
            .dismissed_shown()
            .into_iter()
            .map(PhoneRowData::from_session)
            .collect();
        let active: Vec<PhoneRowData> = core
            .phones
            .shown()
            .into_iter()
            .map(PhoneRowData::from_session)
            .collect();
        let removed_count = removed.len();
        let active_count = active.len();
        let offline_removed = core.phones.dismissed_offline_count();

        let scan_shell = self.shell.clone();
        let close_shell = self.shell.clone();
        let restore_all_shell = self.shell.clone();
        let title = t("Add Device", "添加设备");

        div()
            .id("device-card")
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
                "icons/phone.svg",
                theme.accent,
                title.into(),
                None,
            ))
            .when(!removed.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(section_label(
                            t("Removed devices detected", "已移除但仍连接的设备"),
                            &theme,
                        ))
                        .child(
                            div()
                                .id("device-removed-list")
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .when(removed_count > MAX_ROWS, |list| {
                                    list.h(px(
                                        MAX_ROWS as f32 * DEVICE_ROW + (MAX_ROWS - 1) as f32 * 4.
                                    ))
                                    .overflow_y_scroll()
                                })
                                .children(
                                    removed
                                        .into_iter()
                                        .map(|row| removed_device_row(row, &theme, &self.shell)),
                                ),
                        ),
                )
            })
            .when(!active.is_empty(), |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(section_label(t("Connected now", "当前已连接"), &theme))
                        .child(
                            div()
                                .id("device-active-list")
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .when(active_count > MAX_ROWS, |list| {
                                    list.h(px(
                                        MAX_ROWS as f32 * DEVICE_ROW + (MAX_ROWS - 1) as f32 * 4.
                                    ))
                                    .overflow_y_scroll()
                                })
                                .children(
                                    active
                                        .into_iter()
                                        .map(|row| active_device_row(row, &theme, &self.shell)),
                                ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .child(section_label(
                        t("Connect a phone or simulator", "连接手机或模拟器"),
                        &theme,
                    ))
                    .child(guide_row(
                        t("iPhone / iPad", "iPhone / iPad"),
                        t(
                            "Plug in over USB (WebDriverAgent) or open iPhone Mirroring.",
                            "通过 USB 连接（WebDriverAgent），或打开“iPhone 镜像”。",
                        ),
                        &theme,
                    ))
                    .child(guide_row(
                        t("Android", "Android"),
                        t(
                            "Enable USB debugging (adb) or start an Android Emulator.",
                            "开启 USB 调试（adb）或启动 Android 模拟器。",
                        ),
                        &theme,
                    ))
                    .child(guide_row(
                        t("iOS Simulator", "iOS 模拟器"),
                        t(
                            "Boot any device in Xcode Simulator; it appears automatically.",
                            "在 Xcode Simulator 中启动设备后会自动出现。",
                        ),
                        &theme,
                    )),
            )
            .when(offline_removed > 0, |d| {
                d.child(
                    div()
                        .id("device-restore-all")
                        .role(Role::Button)
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .bg(theme.control)
                        .hover(|s| s.bg(theme.control_hover))
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(11.))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.secondary)
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            tell(&restore_all_shell, cx, |shell, cx| {
                                shell.restore_offline_phones(cx)
                            });
                        })
                        .child(tf!(
                            "Restore {offline_removed} offline removed device(s)",
                            "恢复 {offline_removed} 个离线已移除设备"
                        )),
                )
            })
            .child(
                div()
                    .h(px(BUTTONS))
                    .flex_none()
                    .flex()
                    .gap(px(8.))
                    .child(
                        card_button(
                            "device-scan",
                            t("Scan Again", "重新扫描"),
                            Tone::Accent,
                            &theme,
                        )
                        .flex_1()
                        .on_click(move |_, _, cx| {
                            tell(&scan_shell, cx, |shell, cx| shell.refresh_phones(cx))
                        }),
                    )
                    .child(
                        card_button("device-done", t("Done", "完成"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, _, cx| {
                                tell(&close_shell, cx, |shell, cx| shell.dismiss_device_card(cx))
                            }),
                    ),
            )
    }
}

struct PhoneRowData {
    id: PhoneId,
    label: String,
    platform: &'static str,
    available: bool,
}

impl PhoneRowData {
    fn from_session(p: &PhoneSession) -> Self {
        Self {
            id: p.info.id.clone(),
            label: p.label(),
            platform: t(
                p.info.platform.display_name_en(),
                p.info.platform.display_name_zh(),
            ),
            available: p.info.available,
        }
    }
}

fn section_label(text: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .h(px(SECTION_HEADER))
        .flex()
        .items_center()
        .text_size(px(10.5))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(theme.secondary)
        .child(text)
}

fn removed_device_row(
    row: PhoneRowData,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let restore_id = row.id.clone();
    let shell = shell.clone();
    div()
        .h(px(DEVICE_ROW - 4.))
        .px(px(8.))
        .rounded(px(8.))
        .bg(theme.control)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(
                    svg()
                        .path("icons/phone.svg")
                        .size(px(13.))
                        .flex_none()
                        .text_color(theme.secondary),
                )
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .child(row.label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(theme.secondary)
                        .child(row.platform),
                ),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("restore-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.accent)
                .hover(|s| s.opacity(0.88))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::white())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let pid = restore_id.clone();
                    tell(&shell, cx, move |shell, cx| shell.restore_phone(pid, cx));
                })
                .child(t("Add", "添加")),
        )
}

fn active_device_row(
    row: PhoneRowData,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let open_id = row.id.clone();
    let remove_id = row.id.clone();
    let open_shell = shell.clone();
    let remove_shell = shell.clone();
    let dot = if row.available {
        theme.green
    } else {
        theme.orange
    };
    div()
        .h(px(DEVICE_ROW - 4.))
        .px(px(8.))
        .rounded(px(8.))
        .bg(theme.control)
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("open-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let pid = open_id.clone();
                    tell(&open_shell, cx, move |shell, cx| {
                        shell.dismiss_device_card(cx);
                        shell.select_phone(pid, cx);
                    });
                })
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(theme.label)
                        .child(row.label),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.5))
                        .text_color(theme.secondary)
                        .child(row.platform),
                ),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(
                    format!("card-remove-phone-{}", row.id).into(),
                ))
                .role(Role::Button)
                .aria_label(t("Remove Device", "移除设备"))
                .tooltip(|_, cx| super::shell::hint(t("Remove Device", "移除设备"), cx))
                .tooltip_show_delay(super::shell::HINT_DELAY)
                .size(px(20.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.control_hover))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    let pid = remove_id.clone();
                    tell(&remove_shell, cx, move |shell, cx| {
                        shell.remove_phone(pid, cx)
                    });
                })
                .child(
                    svg()
                        .path("icons/close.svg")
                        .size(px(9.))
                        .text_color(theme.secondary),
                ),
        )
}

fn guide_row(title: &'static str, detail: &'static str, theme: &Theme) -> impl IntoElement {
    div()
        .h(px(GUIDE_ROW))
        .px(px(8.))
        .py(px(5.))
        .rounded(px(8.))
        .bg(theme.label.opacity(0.04))
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(1.))
        .child(
            div()
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(title),
        )
        .child(
            div()
                .text_size(px(10.5))
                .line_height(px(13.5))
                .line_clamp(2)
                .text_ellipsis()
                .text_color(theme.secondary)
                .child(detail),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_height_grows_with_rows_and_caps_at_max() {
        let base = height(0, 0, false);
        let one_removed = height(1, 0, false);
        let one_each = height(1, 1, false);
        let with_offline = height(1, 1, true);
        assert!(one_removed > base);
        assert!(one_each > one_removed);
        assert!(with_offline > one_each);
        assert_eq!(height(MAX_ROWS, 0, false), height(MAX_ROWS + 5, 0, false));
    }
}
