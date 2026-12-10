//! The Add Device card: drops from the menu bar icon when the user clicks
//! "+ Add Device" in Peek or "Add Device…" in the menu. Shows connected
//! phones that were previously removed so they can be added back in one click,
//! lists currently connected phones, surfaces remote EraMesh / Tailscale
//! phones and forwards, and explains how to connect iPhone, Android, or
//! Simulator devices.

use super::help_card::{BUTTONS, GAP, PADDING, RADIUS, TITLE, Tone, card_button, title_row};
use super::reply_field::{ReplyEvent, ReplyField};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::core::Core;
use crate::i18n::t;
use crate::mac::native;
use crate::phone::endpoints;
use agent_screen_model::phone::{PhoneId, PhoneSession};
use agent_screen_model::remote_phone::{
    MeshSnapshot, RemoteEndpoint, RemoteKind, parse_remote_input,
};
use gpui::{
    AppContext, Context, Entity, InteractiveElement, IntoElement, MouseButton, ParentElement,
    Render, Role, SharedString, StatefulInteractiveElement, Styled, WeakEntity, Window, div,
    prelude::FluentBuilder, px, svg,
};

pub const WIDTH: f32 = 340.;
pub const MIN_HEIGHT: f32 = 320.;
const SECTION_HEADER: f32 = 16.;
const ROW_H: f32 = 30.;
const ROW_GAP: f32 = 4.;
const GUIDE_ROW: f32 = 52.;
const REMOTE_INPUT_H: f32 = 28.;
const REMOTE_ERROR_H: f32 = 16.;
const MAX_ROWS: usize = 6;
const MAX_MESH_SUGGESTIONS: usize = 3;

fn list_height(rows: usize) -> f32 {
    let shown = rows.min(MAX_ROWS);
    if shown == 0 {
        0.
    } else {
        shown as f32 * ROW_H + shown.saturating_sub(1) as f32 * ROW_GAP
    }
}

/// Quick-connect remote suggestion surfaced from local EraMesh / Tailscale.
#[derive(Clone, Debug)]
struct MeshSuggestion {
    id: String,
    title: String,
    detail: String,
    badge: &'static str,
    online: bool,
    endpoint: RemoteEndpoint,
}

fn collect_mesh_suggestions(mesh: &MeshSnapshot, saved: &[RemoteEndpoint]) -> Vec<MeshSuggestion> {
    let mut seen: std::collections::HashSet<PhoneId> =
        saved.iter().map(RemoteEndpoint::phone_id).collect();
    let mut out = Vec::new();
    for fwd in &mesh.forwards {
        if !seen.insert(fwd.endpoint.phone_id()) {
            continue;
        }
        let kind_tag = match fwd.endpoint.kind {
            RemoteKind::Android => "ADB",
            RemoteKind::IosWda => "iOS",
        };
        out.push(MeshSuggestion {
            id: format!("mesh-fwd-{}", fwd.endpoint.phone_id()),
            title: fwd.peer.clone(),
            detail: format!("{} · {}", fwd.listen, kind_tag),
            badge: "EraMesh",
            online: true,
            endpoint: fwd.endpoint.clone(),
        });
    }
    let mut peer_suggestions = Vec::new();
    for peer in &mesh.peers {
        let Some(kind) = peer.suggested_kind else {
            continue;
        };
        let ep = peer.to_endpoint(kind);
        if !seen.insert(ep.phone_id()) {
            continue;
        }
        let kind_tag = match kind {
            RemoteKind::Android => "ADB",
            RemoteKind::IosWda => "iOS",
        };
        peer_suggestions.push((
            peer.network,
            MeshSuggestion {
                id: format!("mesh-peer-{}", ep.phone_id()),
                title: peer.name.clone(),
                detail: format!("{} · {}", ep.host, kind_tag),
                badge: peer.network.label(),
                online: peer.online,
                endpoint: ep,
            },
        ));
    }
    // Keep online peers ahead of offline peers, and prioritize Tailscale ahead
    // of EraMesh within equal online status.
    peer_suggestions.sort_by_key(|(net, item)| {
        let offline_rank = u8::from(!item.online);
        let net_rank = match net {
            agent_screen_model::remote_phone::MeshNetwork::Tailscale => 0u8,
            agent_screen_model::remote_phone::MeshNetwork::EraMesh => 1u8,
            agent_screen_model::remote_phone::MeshNetwork::Direct => 2u8,
        };
        (offline_rank, net_rank)
    });
    out.extend(peer_suggestions.into_iter().map(|(_, item)| item));
    out
}

/// Number of quick-connect EraMesh/Tailscale rows currently shown in the card.
pub fn mesh_suggestion_count() -> usize {
    let mesh = endpoints::cached_mesh();
    let saved = endpoints::endpoints();
    collect_mesh_suggestions(&mesh, &saved).len()
}

/// Compute card height for the current device lists so the panel can be sized
/// cleanly before painting.
pub fn height(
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
pub fn clamped_height(raw: f32, max_height: f32) -> f32 {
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

pub struct DeviceCard {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    remote_field: Entity<ReplyField>,
    remote_error: Option<String>,
}

impl DeviceCard {
    pub fn new(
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
                ReplyEvent::Send(text) => card.submit_remote(text.clone(), window, cx),
                ReplyEvent::Cancel => {
                    card.remote_error = None;
                    release_window_keys(window, cx);
                    cx.notify();
                    let shell = card.shell.clone();
                    tell(&shell, cx, |shell, cx| shell.sync_device_card_size(cx));
                }
                ReplyEvent::Focus => card.focus_remote_input(window, cx),
            },
        )
        .detach();
        cx.observe(&remote_field, |card, _, cx| {
            if card.remote_error.is_some() {
                card.remote_error = None;
                let shell = card.shell.clone();
                tell(&shell, cx, |shell, cx| shell.sync_device_card_size(cx));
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

    pub fn has_remote_error(&self) -> bool {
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

    fn submit_remote(&mut self, raw: String, window: &mut Window, cx: &mut Context<Self>) {
        match parse_remote_input(&raw, None) {
            Ok(endpoint) => {
                self.remote_error = None;
                self.remote_field
                    .update(cx, |field, cx| field.set_text("", cx));
                release_window_keys(window, cx);
                let shell = self.shell.clone();
                tell(&shell, cx, move |shell, cx| {
                    shell.add_remote_phone(endpoint, cx)
                });
                cx.notify();
            }
            Err(_) => {
                self.remote_error = Some(
                    t(
                        "Enter host:port (e.g. 100.x.y.z:5555 or 100.x.y.z:8100)",
                        "请输入地址与端口（如 100.x.y.z:5555 或 100.x.y.z:8100）",
                    )
                    .to_string(),
                );
                let shell = self.shell.clone();
                tell(&shell, cx, |shell, cx| shell.sync_device_card_size(cx));
                cx.notify();
            }
        }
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

        let mesh = endpoints::cached_mesh();
        let saved = endpoints::endpoints();
        let suggestions = collect_mesh_suggestions(&mesh, &saved);
        let suggestion_count = suggestions.len();
        let eramesh_proxy = mesh.eramesh_running
            && !mesh.eramesh_tunnel_active
            && mesh.eramesh_proxy_addr.is_some();
        let mesh_header = match (mesh.eramesh_running, mesh.tailscale_running, eramesh_proxy) {
            (true, true, true) => t(
                "Remote (Tailscale · EraMesh Proxy)",
                "远程设备（Tailscale · EraMesh 代理）",
            ),
            (true, true, false) => t(
                "Remote (Tailscale · EraMesh)",
                "远程设备（Tailscale · EraMesh）",
            ),
            (false, true, _) => t("Remote (Tailscale)", "远程设备（Tailscale）"),
            (true, false, true) => t("Remote (EraMesh Proxy)", "远程设备（EraMesh 代理）"),
            (true, false, false) => t("Remote (EraMesh)", "远程设备（EraMesh）"),
            (false, false, _) => t(
                "Remote (Tailscale / EraMesh)",
                "远程设备（Tailscale / EraMesh）",
            ),
        };
        let remote_error = self.remote_error.clone();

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
                        d.child(
                            div()
                                .flex_none()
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
                                            list.h(px(list_height(MAX_ROWS))).overflow_y_scroll()
                                        })
                                        .children(removed.into_iter().map(|row| {
                                            removed_device_row(row, &theme, &self.shell)
                                        })),
                                ),
                        )
                    })
                    .when(!active.is_empty(), |d| {
                        d.child(
                            div()
                                .flex_none()
                                .flex()
                                .flex_col()
                                .gap(px(4.))
                                .child(section_label(t("Devices", "已添加设备"), &theme))
                                .child(
                                    div()
                                        .id("device-active-list")
                                        .flex()
                                        .flex_col()
                                        .gap(px(4.))
                                        .when(active_count > MAX_ROWS, |list| {
                                            list.h(px(list_height(MAX_ROWS))).overflow_y_scroll()
                                        })
                                        .children(active.into_iter().map(|row| {
                                            active_device_row(row, &theme, &self.shell)
                                        })),
                                ),
                        )
                    })
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .flex_col()
                            .gap(px(ROW_GAP))
                            .child(section_label(mesh_header, &theme))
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
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                                cx.stop_propagation()
                                            })
                                            .on_click(cx.listener(|card, _, window, cx| {
                                                cx.stop_propagation();
                                                let text =
                                                    card.remote_field.read(cx).content.clone();
                                                card.submit_remote(text, window, cx);
                                            }))
                                            .child(t("Connect", "连接")),
                                    ),
                            )
                            .when_some(remote_error, |d, err| {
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
                                        .children(suggestions.into_iter().map(|item| {
                                            mesh_suggestion_row(item, &theme, &self.shell)
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex_none()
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
                                    "Open iPhone Mirroring (no setup), or plug in over USB.",
                                    "打开“iPhone 镜像”（免配置），或通过 USB 连接。",
                                ),
                                crate::phone::mirroring_installed().then(|| {
                                    let open_shell = self.shell.clone();
                                    GuideAction {
                                        id: "device-open-mirroring",
                                        label: t("Open", "打开"),
                                        on_click: Box::new(move |cx: &mut gpui::App| {
                                            tell(&open_shell, cx, |shell, cx| {
                                                shell.open_iphone_mirroring(cx)
                                            });
                                        }),
                                    }
                                }),
                                &theme,
                            ))
                            .child(guide_row(
                                t("Android", "Android"),
                                t(
                                    "Enable USB debugging and plug in. No extra tools needed.",
                                    "开启 USB 调试并插线即可，无需额外安装工具。",
                                ),
                                None,
                                &theme,
                            ))
                            .child(guide_row(
                                t("iOS Simulator", "iOS 模拟器"),
                                t(
                                    "Boot any device in Xcode Simulator; it appears automatically.",
                                    "在 Xcode Simulator 中启动设备后会自动出现。",
                                ),
                                None,
                                &theme,
                            )),
                    )
                    .when(offline_removed > 0, |d| {
                        d.child({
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
                                        shell.restore_offline_phones(cx)
                                    });
                                })
                                .child(restore_label)
                        })
                    }),
            )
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
                        .on_click(move |_, window, cx| {
                            release_window_keys(window, cx);
                            tell(&scan_shell, cx, |shell, cx| {
                                shell.refresh_mesh(cx);
                                shell.refresh_phones(cx);
                            })
                        }),
                    )
                    .child(
                        card_button("device-done", t("Done", "完成"), Tone::Plain, &theme)
                            .px(px(14.))
                            .on_click(move |_, window, cx| {
                                release_window_keys(window, cx);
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
            platform: t(p.info.platform_label_en(), p.info.platform_label_zh()),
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

fn mesh_suggestion_row(
    item: MeshSuggestion,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let endpoint = item.endpoint;
    let shell = shell.clone();
    let add_aria = SharedString::from(format!("Add {}", item.title));
    let dot_color = if item.online {
        theme.green
    } else {
        theme.secondary.opacity(0.45)
    };
    let title_color = if item.online {
        theme.label
    } else {
        theme.secondary
    };
    div()
        .flex_none()
        .h(px(ROW_H))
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
                .child(div().flex_none().size(px(6.)).rounded_full().bg(dot_color))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.5))
                        .font_weight(gpui::FontWeight::MEDIUM)
                        .text_color(title_color)
                        .child(item.title),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(px(10.))
                        .text_color(theme.secondary)
                        .child(item.detail),
                )
                .when(!item.online, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.label.opacity(0.06))
                            .text_size(px(9.5))
                            .text_color(theme.secondary)
                            .child(t("Offline", "离线")),
                    )
                }),
        )
        .child(
            div()
                .id(gpui::ElementId::Name(item.id.into()))
                .role(Role::Button)
                .aria_label(add_aria)
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.label.opacity(0.08))
                .hover(|s| s.bg(theme.control_hover))
                .text_size(px(10.5))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    let ep = endpoint.clone();
                    tell(&shell, cx, move |shell, cx| shell.add_remote_phone(ep, cx));
                })
                .tooltip(move |_, cx| {
                    super::shell::hint(
                        match item.badge {
                            "EraMesh" => t("Connect over EraMesh", "通过 EraMesh 连接"),
                            "Tailscale" => t("Connect over Tailscale", "通过 Tailscale 连接"),
                            _ => t("Connect remote device", "连接远程设备"),
                        },
                        cx,
                    )
                })
                .tooltip_show_delay(super::shell::HINT_DELAY)
                .child(t("Add", "添加")),
        )
}

fn removed_device_row(
    row: PhoneRowData,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let restore_id = row.id.clone();
    let shell = shell.clone();
    let restore_aria = SharedString::from(format!("Add {}", row.label));
    div()
        .flex_none()
        .h(px(ROW_H))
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
                .aria_label(restore_aria)
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.accent)
                .hover(|s| s.opacity(0.88))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(gpui::white())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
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
    let open_aria = SharedString::from(format!("Open {}", row.label));
    let available = row.available;
    div()
        .flex_none()
        .h(px(ROW_H))
        .px(px(8.))
        .rounded(px(8.))
        .bg(theme.control)
        .hover(|s| s.bg(theme.control_hover))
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
                .aria_label(open_aria)
                .min_w_0()
                .flex_1()
                .flex()
                .items_center()
                .gap(px(6.))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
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
                )
                .when(!available, |d| {
                    d.child(
                        div()
                            .flex_none()
                            .text_size(px(10.))
                            .text_color(theme.orange)
                            .child(t("Setup needed", "待设置")),
                    )
                }),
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
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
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

struct GuideAction {
    id: &'static str,
    label: &'static str,
    on_click: Box<dyn Fn(&mut gpui::App)>,
}

fn guide_row(
    title: &'static str,
    detail: &'static str,
    action: Option<GuideAction>,
    theme: &Theme,
) -> impl IntoElement {
    div()
        .h(px(GUIDE_ROW))
        .px(px(8.))
        .py(px(6.))
        .rounded(px(8.))
        .bg(theme.label.opacity(0.04))
        .flex()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .flex_1()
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
                ),
        )
        .children(action.map(|action| {
            let on_click = action.on_click;
            div()
                .id(action.id)
                .role(Role::Button)
                .aria_label(action.label)
                .flex_none()
                .px(px(8.))
                .py(px(3.))
                .rounded(px(6.))
                .bg(theme.control)
                .hover(|s| s.bg(theme.control_hover))
                .text_size(px(11.))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(theme.label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    release_window_keys(window, cx);
                    on_click(cx);
                })
                .child(action.label)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_height_grows_with_rows_and_caps_at_max() {
        let base = height(0, 0, 0, false, false);
        let one_removed = height(1, 0, 0, false, false);
        let one_each = height(1, 1, 0, false, false);
        let with_mesh = height(1, 1, 2, false, false);
        let with_error = height(1, 1, 2, false, true);
        let with_offline = height(1, 1, 2, true, true);
        assert!(one_removed > base);
        assert!(one_each > one_removed);
        assert!(with_mesh > one_each);
        assert!(with_error > with_mesh);
        assert!(with_offline > with_error);
        assert_eq!(
            height(MAX_ROWS, 0, 0, false, false),
            height(MAX_ROWS + 5, 0, 0, false, false)
        );
        assert_eq!(
            height(0, 0, MAX_MESH_SUGGESTIONS, false, false),
            height(0, 0, MAX_MESH_SUGGESTIONS + 5, false, false)
        );
    }

    #[test]
    fn clamped_height_fits_compact_display_and_respects_floor() {
        let tall = height(MAX_ROWS, MAX_ROWS, MAX_MESH_SUGGESTIONS, true, true);
        assert!(tall > 800.0);
        // 800 pt visible height with 16 pt margin -> 784 pt max.
        assert_eq!(clamped_height(tall, 784.0), 784.0);
        // Shorter cards keep their natural height.
        let compact = height(0, 1, 0, false, false);
        assert!(compact < 784.0);
        assert_eq!(clamped_height(compact, 784.0), compact);
        // Very tiny max_height floors the cap at MIN_HEIGHT.
        assert_eq!(clamped_height(tall, 180.0), MIN_HEIGHT);
        assert_eq!(clamped_height(260.0, 180.0), 260.0);
    }

    #[test]
    fn collect_mesh_suggestions_retains_more_than_three_peers_and_skips_saved() {
        use agent_screen_model::remote_phone::{MeshForward, MeshNetwork, MeshPeer};

        let fwd_ep = RemoteEndpoint {
            kind: RemoteKind::IosWda,
            host: "127.0.0.1".into(),
            port: 18100,
            mjpeg_port: Some(19100),
            name: Some("iPhone Lab".into()),
            network: MeshNetwork::EraMesh,
        };
        let saved_ep = RemoteEndpoint {
            kind: RemoteKind::Android,
            host: "10.223.1.2".into(),
            port: 5555,
            mjpeg_port: None,
            name: Some("pixel-2".into()),
            network: MeshNetwork::EraMesh,
        };
        let mesh = MeshSnapshot {
            eramesh_running: true,
            forwards: vec![MeshForward {
                listen: "127.0.0.1:18100".into(),
                target: "wda".into(),
                peer: "iPhone Lab".into(),
                endpoint: fwd_ep,
            }],
            peers: (1..=5)
                .map(|i| MeshPeer {
                    network: MeshNetwork::EraMesh,
                    name: format!("pixel-{i}"),
                    host: format!("10.223.1.{i}"),
                    dns_name: None,
                    os: Some("android".into()),
                    online: true,
                    suggested_kind: Some(RemoteKind::Android),
                })
                .collect(),
            ..MeshSnapshot::default()
        };

        let suggestions = collect_mesh_suggestions(&mesh, &[saved_ep]);
        // 1 forward + 4 unsaved peers = 5 suggestions (no 3-peer truncation).
        assert_eq!(suggestions.len(), 5);
        assert_eq!(suggestions[0].title, "iPhone Lab");
        assert!(suggestions.iter().all(|s| s.title != "pixel-2"));
        assert!(suggestions.iter().any(|s| s.title == "pixel-5"));
    }

    #[test]
    fn collect_mesh_suggestions_prioritizes_online_and_tailscale_ahead_of_eramesh() {
        use agent_screen_model::remote_phone::{MeshNetwork, MeshPeer};

        let mesh = MeshSnapshot {
            eramesh_running: true,
            tailscale_running: true,
            peers: vec![
                MeshPeer {
                    network: MeshNetwork::EraMesh,
                    name: "eramesh-online".into(),
                    host: "10.223.1.10".into(),
                    dns_name: None,
                    os: Some("android".into()),
                    online: true,
                    suggested_kind: Some(RemoteKind::Android),
                },
                MeshPeer {
                    network: MeshNetwork::Tailscale,
                    name: "ts-offline".into(),
                    host: "100.64.0.20".into(),
                    dns_name: None,
                    os: Some("ios".into()),
                    online: false,
                    suggested_kind: Some(RemoteKind::IosWda),
                },
                MeshPeer {
                    network: MeshNetwork::EraMesh,
                    name: "eramesh-offline".into(),
                    host: "10.223.1.11".into(),
                    dns_name: None,
                    os: Some("ios".into()),
                    online: false,
                    suggested_kind: Some(RemoteKind::IosWda),
                },
                MeshPeer {
                    network: MeshNetwork::Tailscale,
                    name: "ts-online".into(),
                    host: "100.64.0.10".into(),
                    dns_name: None,
                    os: Some("android".into()),
                    online: true,
                    suggested_kind: Some(RemoteKind::Android),
                },
            ],
            ..MeshSnapshot::default()
        };

        let suggestions = collect_mesh_suggestions(&mesh, &[]);
        let titles: Vec<&str> = suggestions.iter().map(|s| s.title.as_str()).collect();
        assert_eq!(
            titles,
            vec![
                "ts-online",
                "eramesh-online",
                "ts-offline",
                "eramesh-offline"
            ]
        );
    }
}
