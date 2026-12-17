//! The Add Device card: drops from the menu bar icon when the user clicks
//! "+ Add Device" in Peek or "Add Device…" in the menu. Shows connected
//! phones that were previously removed so they can be added back in one click,
//! lists currently connected phones, surfaces remote `EraMesh` / Tailscale
//! phones and forwards, and explains how to connect iPhone, Android, or
//! Simulator devices.

mod mesh_suggest;
mod rows;
#[cfg(test)]
mod tests;

pub(crate) use mesh_suggest::mesh_suggestion_count;

use super::kit::{BUTTONS, GAP, PADDING, RADIUS, TITLE, Tone, card_button, title_row};
use super::reply_field::{ReplyEvent, ReplyField};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::core::Core;
use crate::i18n::t;
use crate::mac::native;
use crate::phone::endpoints;
use agent_screen_model::remote_phone::parse_remote_input;
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Render, Role, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder, px,
};
use mesh_suggest::{collect_mesh_suggestions, mesh_header};
use rows::{
    GuideAction, PhoneRowData, active_device_row, guide_row, mesh_suggestion_row,
    removed_device_row, section_label,
};

pub(crate) const WIDTH: f32 = 340.;
pub(crate) const MIN_HEIGHT: f32 = 320.;
const SECTION_HEADER: f32 = 16.;
const ROW_H: f32 = 30.;
const ROW_GAP: f32 = 4.;
const GUIDE_ROW: f32 = 52.;
const REMOTE_INPUT_H: f32 = 28.;
const REMOTE_ERROR_H: f32 = 16.;
const MAX_ROWS: usize = 6;
const MAX_MESH_SUGGESTIONS: usize = 3;

#[expect(
    clippy::cast_precision_loss,
    reason = "at most MAX_ROWS rows, exact in f32"
)]
fn list_height(rows: usize) -> f32 {
    let shown = rows.min(MAX_ROWS);
    if shown == 0 {
        0.
    } else {
        shown as f32 * ROW_H + shown.saturating_sub(1) as f32 * ROW_GAP
    }
}

/// Compute card height for the current device lists so the panel can be sized
/// cleanly before painting.
pub(crate) fn height(
    removed: usize,
    active: usize,
    remote_suggestions: usize,
    has_offline_removed: bool,
    has_remote_error: bool,
) -> f32 {
    let mut h = PADDING * 2. + TITLE + BUTTONS + GAP;
    let removed_h = list_height(removed);
    if removed_h > 0. {
        h += GAP + SECTION_HEADER + ROW_GAP + removed_h;
    }
    let active_h = list_height(active);
    if active_h > 0. {
        h += GAP + SECTION_HEADER + ROW_GAP + active_h;
    }
    // Remote (EraMesh / Tailscale) section: header + address input + optional suggestions/error.
    let suggestions = remote_suggestions.min(MAX_MESH_SUGGESTIONS);
    h += GAP + SECTION_HEADER + ROW_GAP + REMOTE_INPUT_H;
    if suggestions > 0 {
        h += ROW_GAP + list_height(suggestions);
    }
    if has_remote_error {
        h += ROW_GAP + REMOTE_ERROR_H;
    }
    // Three concise platform connection tips (iPhone, Android, Simulator).
    h += GAP + SECTION_HEADER + ROW_GAP + 3. * GUIDE_ROW + 12.;
    if has_offline_removed {
        h += GAP + 26.;
    }
    h
}

/// Clamp `raw` card height to `max_height` (with a floor of [`MIN_HEIGHT`] for
/// the cap) so the title, scrollable body, and footer stay on screen on small
/// laptop displays.
pub(crate) fn clamped_height(raw: f32, max_height: f32) -> f32 {
    raw.min(max_height.max(MIN_HEIGHT))
}

/// Give macOS key focus back to the user's app and clear this card window's
/// keyable registration without touching `HelpCard`'s typing state.
fn release_window_keys(window: &mut Window, cx: &mut gpui::App) {
    if let Some(ns) = native::ns_window(window) {
        native::card_keys_for(&ns, false);
        native::give_up_keys(&ns);
    }
    window.blur(cx);
}

pub(crate) struct DeviceCard {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    remote_field: Entity<ReplyField>,
    remote_error: Option<String>,
}

impl DeviceCard {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        core: Entity<Core>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&core, |_, _, cx| cx.notify()).detach();
        let theme = theme::theme(window);
        let remote_field = cx.new(|cx| {
            ReplyField::new(
                t("100.x.y.z:5555 or :8100", "100.x.y.z:5555 或 :8100").into(),
                (theme.label, theme.secondary, theme.accent),
                cx,
            )
        });
        cx.subscribe_in(
            &remote_field,
            window,
            |card, _, event, window, cx| match event {
                ReplyEvent::Send(text) => card.submit_remote(text, window, cx),
                ReplyEvent::Cancel => {
                    card.remote_error = None;
                    release_window_keys(window, cx);
                    cx.notify();
                    let shell = card.shell.clone();
                    tell(&shell, cx, Shell::sync_device_card_size);
                }
                ReplyEvent::Focus => card.focus_remote_input(window, cx),
            },
        )
        .detach();
        cx.observe(&remote_field, |card, _, cx| {
            if card.remote_error.is_some() {
                card.remote_error = None;
                let shell = card.shell.clone();
                tell(&shell, cx, Shell::sync_device_card_size);
            }
            cx.notify();
        })
        .detach();
        Self {
            shell,
            core,
            remote_field,
            remote_error: None,
        }
    }

    pub(crate) fn has_remote_error(&self) -> bool {
        self.remote_error.is_some()
    }

    fn focus_remote_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ns) = native::ns_window(window) {
            native::card_keys_for(&ns, true);
            native::make_key(&ns);
        }
        let focus = self.remote_field.read(cx).focus.clone();
        window.focus(&focus, cx);
        cx.notify();
    }

    fn submit_remote(&mut self, raw: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Ok(endpoint) = parse_remote_input(raw, None) {
            self.remote_error = None;
            self.remote_field
                .update(cx, |field, cx| field.set_text("", cx));
            release_window_keys(window, cx);
            let shell = self.shell.clone();
            tell(&shell, cx, move |shell, cx| {
                shell.add_remote_phone(endpoint, cx);
            });
            cx.notify();
        } else {
            self.remote_error = Some(
                t(
                    "Enter host:port (e.g. 100.x.y.z:5555 or 100.x.y.z:8100)",
                    "请输入地址与端口（如 100.x.y.z:5555 或 100.x.y.z:8100）",
                )
                .to_string(),
            );
            let shell = self.shell.clone();
            tell(&shell, cx, Shell::sync_device_card_size);
            cx.notify();
        }
    }
}

impl Render for DeviceCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        theme::shadowed(
            crate::ui::kit::Panel::Floating,
            RADIUS,
            self.card(window, cx),
        )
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
        let offline_removed = core.phones.dismissed_offline_count();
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
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                release_window_keys(window, cx);
            })
            .child(title_row(
                "icons/phone.svg",
                theme.accent,
                title.into(),
                None,
            ))
            .child(
                div()
                    .id("device-card-body")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(GAP))
                    .when(!removed.is_empty(), |d| {
                        d.child(phone_section(
                            t("Removed devices detected", "已移除但仍连接的设备"),
                            "device-removed-list",
                            removed.len(),
                            removed
                                .into_iter()
                                .map(|row| removed_device_row(row, &theme, &self.shell)),
                            &theme,
                        ))
                    })
                    .when(!active.is_empty(), |d| {
                        d.child(phone_section(
                            t("Devices", "已添加设备"),
                            "device-active-list",
                            active.len(),
                            active
                                .into_iter()
                                .map(|row| active_device_row(row, &theme, &self.shell)),
                            &theme,
                        ))
                    })
                    .child(self.remote_section(&theme, cx))
                    .child(self.guide_section(&theme))
                    .when(offline_removed > 0, |d| {
                        d.child(self.restore_all_button(offline_removed, &theme))
                    }),
            )
            .child(self.footer(&theme))
    }

    /// The remote section: the address field, any parse error, and mesh
    /// quick-connect rows.
    fn remote_section(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let mesh = endpoints::cached_mesh();
        let saved = endpoints::endpoints();
        let suggestions = collect_mesh_suggestions(&mesh, &saved);
        let suggestion_count = suggestions.len();
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(ROW_GAP))
            .child(section_label(mesh_header(&mesh), theme))
            .child(
                div()
                    .h(px(REMOTE_INPUT_H))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("device-remote-input")
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .px(px(8.))
                            .rounded(px(7.))
                            .bg(theme.control)
                            .border_1()
                            .border_color(theme.card_border)
                            .flex()
                            .items_center()
                            .text_size(px(11.5))
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|card, _, window, cx| {
                                    cx.stop_propagation();
                                    card.focus_remote_input(window, cx);
                                }),
                            )
                            .child(self.remote_field.clone()),
                    )
                    .child(
                        div()
                            .id("device-remote-connect")
                            .role(Role::Button)
                            .aria_label(t("Connect", "连接"))
                            .flex_none()
                            .h_full()
                            .px(px(10.))
                            .rounded(px(7.))
                            .bg(theme.accent)
                            .hover(|s| s.opacity(0.88))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(gpui::white())
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(|card, _, window, cx| {
                                cx.stop_propagation();
                                let text = card.remote_field.read(cx).content.clone();
                                card.submit_remote(&text, window, cx);
                            }))
                            .child(t("Connect", "连接")),
                    ),
            )
            .when_some(self.remote_error.clone(), |d, err| {
                d.child(
                    div()
                        .h(px(REMOTE_ERROR_H))
                        .flex()
                        .items_center()
                        .text_size(px(10.5))
                        .text_color(theme.orange)
                        .truncate()
                        .child(err),
                )
            })
            .when(!suggestions.is_empty(), |d| {
                d.child(
                    div()
                        .id("device-mesh-suggestions")
                        .flex()
                        .flex_col()
                        .gap(px(ROW_GAP))
                        .when(suggestion_count > MAX_MESH_SUGGESTIONS, |list| {
                            list.h(px(list_height(MAX_MESH_SUGGESTIONS)))
                                .overflow_y_scroll()
                        })
                        .children(
                            suggestions
                                .into_iter()
                                .map(|item| mesh_suggestion_row(item, theme, &self.shell)),
                        ),
                )
            })
    }

    /// Three short tips: iPhone, Android and the Simulator.
    fn guide_section(&self, theme: &Theme) -> impl IntoElement {
        div()
            .flex_none()
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(section_label(
                t("Connect a phone or simulator", "连接手机或模拟器"),
                theme,
            ))
            .child(guide_row(
                t("iPhone / iPad", "iPhone / iPad"),
                t(
                    "Open iPhone Mirroring (no setup), or plug in over USB.",
                    "打开“iPhone 镜像”（免配置），或通过 USB 连接。",
                ),
                crate::phone::mirroring_installed().then(|| {
                    let open_shell = self.shell.clone();
                    GuideAction {
                        id: "device-open-mirroring",
                        label: t("Open", "打开"),
                        on_click: Box::new(move |cx: &mut gpui::App| {
                            tell(&open_shell, cx, |_, cx| {
                                Shell::open_iphone_mirroring(cx);
                            });
                        }),
                    }
                }),
                theme,
            ))
            .child(guide_row(
                t("Android", "Android"),
                t(
                    "Enable USB debugging and plug in. No extra tools needed.",
                    "开启 USB 调试并插线即可，无需额外安装工具。",
                ),
                None,
                theme,
            ))
            .child(guide_row(
                t("iOS Simulator", "iOS 模拟器"),
                t(
                    "Boot any device in Xcode Simulator; it appears automatically.",
                    "在 Xcode Simulator 中启动设备后会自动出现。",
                ),
                None,
                theme,
            ))
    }

    fn restore_all_button(&self, offline_removed: usize, theme: &Theme) -> impl IntoElement {
        let restore_all_shell = self.shell.clone();
        let restore_label = tf!(
            "Restore {offline_removed} offline removed device(s)",
            "恢复 {offline_removed} 个离线已移除设备"
        );
        div()
            .id("device-restore-all")
            .role(Role::Button)
            .aria_label(SharedString::from(restore_label.clone()))
            .flex_none()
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
            .on_click(move |_, window, cx| {
                cx.stop_propagation();
                release_window_keys(window, cx);
                tell(&restore_all_shell, cx, |shell, cx| {
                    shell.restore_offline_phones(cx);
                });
            })
            .child(restore_label)
    }

    /// Scan Again and Done.
    fn footer(&self, theme: &Theme) -> impl IntoElement {
        let scan_shell = self.shell.clone();
        let close_shell = self.shell.clone();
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
                    theme,
                )
                .flex_1()
                .on_click(move |_, window, cx| {
                    release_window_keys(window, cx);
                    tell(&scan_shell, cx, |shell, cx| {
                        Shell::refresh_mesh(cx);
                        shell.refresh_phones(cx);
                    });
                }),
            )
            .child(
                card_button("device-done", t("Done", "完成"), Tone::Plain, theme)
                    .px(px(14.))
                    .on_click(move |_, window, cx| {
                        release_window_keys(window, cx);
                        tell(&close_shell, cx, Shell::dismiss_device_card);
                    }),
            )
    }
}

/// A labelled list of phone rows that scrolls past [`MAX_ROWS`].
fn phone_section(
    label: &'static str,
    id: &'static str,
    count: usize,
    rows: impl IntoIterator<Item = impl IntoElement>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .flex_none()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(section_label(label, theme))
        .child(
            div()
                .id(id)
                .flex()
                .flex_col()
                .gap(px(4.))
                .when(count > MAX_ROWS, |list| {
                    list.h(px(list_height(MAX_ROWS))).overflow_y_scroll()
                })
                .children(rows),
        )
}
