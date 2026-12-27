use super::{DeviceCard, Shell, Theme, section_label, t, tell};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneRoute};
use agent_screen_model::remote_phone::{MeshNetwork, parse_remote_input};
use gpui::{
    Context, Div, InteractiveElement, ParentElement, Role, StatefulInteractiveElement, Styled, div,
    px,
};

#[derive(Clone)]
pub(super) enum Page {
    List,
    Routes(PhoneId),
    Switch { from: PhoneId, to: PhoneId },
    Remove(PhoneId),
    Mirror(PhoneId),
}

pub(crate) fn route_label(p: &PhoneInfo) -> String {
    if !matches!(p.route, PhoneRoute::Adb | PhoneRoute::AdbEndpoint) || !p.is_physical {
        return t(p.platform_label_en(), p.platform_label_zh()).to_owned();
    }
    let addr = p.id.strip_prefix("android:").unwrap_or(&p.serial);
    if !addr.contains(':') && !addr.contains("_adb-tls-") {
        return "USB".into();
    }
    let ep = crate::phone::endpoints::endpoint_for_phone_id(&p.id)
        .or_else(|| parse_remote_input(addr).ok());
    let Some(ep) = ep else {
        return t("Wireless ADB", "无线 ADB").into();
    };
    network_label(&ep).to_owned()
}

fn network_label(ep: &agent_screen_model::remote_phone::RemoteEndpoint) -> &'static str {
    match ep.network {
        MeshNetwork::Direct
            if ep
                .host
                .rsplit_once('.')
                .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("local"))
                || ep
                    .host
                    .parse::<std::net::Ipv4Addr>()
                    .is_ok_and(|a| a.is_private())
                || ep
                    .host
                    .parse::<std::net::Ipv6Addr>()
                    .is_ok_and(|a| a.is_unique_local()) =>
        {
            t("LAN", "局域网")
        }
        MeshNetwork::Direct => t("Direct TCP", "TCP 直连"),
        other => other.label(),
    }
}

pub(crate) fn route_detail(p: &PhoneInfo) -> String {
    let label = route_label(p);
    if matches!(p.route, PhoneRoute::Adb | PhoneRoute::AdbEndpoint) && p.is_physical {
        let addr = p.id.strip_prefix("android:").unwrap_or(&p.serial);
        format!("{label} · {addr}")
    } else if matches!(
        p.route,
        PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending | PhoneRoute::IosUsbUnsupported
    ) {
        let suffix = p
            .serial
            .get(p.serial.len().saturating_sub(6)..)
            .unwrap_or_default();
        format!("{label} · …{suffix}")
    } else {
        label
    }
}

#[derive(Clone)]
enum Action {
    Page(Page),
    Select(PhoneId, Option<PhoneId>),
    Link(PhoneId, Option<PhoneId>),
    Remove(PhoneId),
    View(PhoneId),
    Forget(PhoneId),
}

impl DeviceCard {
    pub(crate) fn preview(
        &mut self,
        surface: &str,
        id: PhoneId,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let cat = &self.core.read(cx).catalog;
        self.page = match surface {
            "add-device-routes" => Page::Routes(id),
            "add-device-mirror" if id.starts_with("ios-mirror:") => Page::Mirror(id),
            "add-device-switch" => Page::Switch {
                from: cat.active_for(&id).cloned().ok_or("no active route")?,
                to: id,
            },
            "add-device-remove" if cat.selected(&id) => Page::Remove(id),
            _ => return Err("No matching device for this preview".into()),
        };
        cx.notify();
        Ok(())
    }

    pub(crate) fn reset_page(&mut self) {
        self.page = Page::List;
    }

    fn act(&mut self, action: Action, cx: &mut Context<Self>) {
        self.page = Page::List;
        match action {
            Action::Page(page) => self.page = page,
            Action::Select(id, old) => tell(&self.shell, cx, move |s, cx| {
                s.change_phone(&id, old.as_deref(), cx);
            }),
            Action::Link(mir, usb) => tell(&self.shell, cx, move |s, cx| {
                s.pair_mirror(&mir, usb.as_deref(), cx);
            }),
            Action::Remove(id) => tell(&self.shell, cx, move |s, cx| s.remove_phone(&id, cx)),
            Action::Forget(id) => tell(&self.shell, cx, move |s, cx| s.forget_endpoint(&id, cx)),
            Action::View(id) => tell(&self.shell, cx, move |s, cx| {
                s.dismiss_device_card(cx);
                s.select_phone(id, cx);
            }),
        }
        cx.notify();
        tell(&self.shell, cx, Shell::sync_device_card_size);
    }

    fn entry(
        key: String,
        name: String,
        detail: String,
        button: Option<(&'static str, Action)>,
        theme: &Theme,
        cx: &Context<Self>,
    ) -> Div {
        let mut row = div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(7.))
            .rounded(px(8.))
            .p(px(8.))
            .bg(theme.control)
            .child(
                div()
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .flex_col()
                    .child(div().truncate().text_size(px(12.)).child(name))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(theme.secondary)
                            .child(detail),
                    ),
            );
        if let Some((label, action)) = button {
            row = row.child(
                div()
                    .id(gpui::ElementId::Name(key.into()))
                    .role(Role::Button)
                    .aria_label(label)
                    .flex_none()
                    .rounded(px(6.))
                    .px(px(9.))
                    .py(px(5.))
                    .bg(theme.label.opacity(0.08))
                    .hover(|s| s.bg(theme.control_hover))
                    .text_size(px(11.))
                    .text_color(theme.accent)
                    .child(label)
                    .on_click(cx.listener(move |card, _, window, cx| {
                        super::release_window_keys(window, cx);
                        card.act(action.clone(), cx);
                    })),
            );
        }
        row
    }

    fn list_devices(&self, mut list: Div, theme: &Theme, cx: &Context<Self>) -> Div {
        let cat = &self.core.read(cx).catalog;

        if cat.added().next().is_some() {
            list = list.child(section_label(t("Added devices", "已添加设备"), theme));
        }
        for (id, name) in cat.added() {
            let mut detail = cat.found.get(id).map_or_else(
                || t("Offline", "离线").to_owned(),
                |p| {
                    let state = if p.available {
                        t("Connected", "已连接")
                    } else {
                        t("Setup needed", "需要配置")
                    };
                    format!("{} · {state}", route_detail(p))
                },
            );
            let count = cat.related(id).len();
            if count > 1 {
                detail.push_str(&tf!(" · {count} routes", " · {count} 种连接方式"));
            }
            list = list.child(Self::entry(
                format!("manage-{id}"),
                name.to_owned(),
                detail,
                Some((t("Manage", "管理"), Action::Page(Page::Routes(id.clone())))),
                theme,
                cx,
            ));
        }
        list = list.child(section_label(t("Discovered devices", "发现的设备"), theme));
        let candidates = cat.candidates();
        if candidates.is_empty() {
            list = list.child(t("No other devices found.", "暂未发现其他设备。"));
        }
        for p in candidates {
            let id = &p.id;
            let routes = cat.related(id);
            let mut detail = routes
                .iter()
                .filter_map(|k| cat.found.get(k))
                .map(route_detail)
                .collect::<Vec<_>>()
                .join("  /  ");
            if !cat.can_select(p) {
                detail.push_str(t(" · Offline or unverified", " · 离线或身份未确认"));
            }
            let button = if !cat.can_select(p) && p.route != PhoneRoute::AdbEndpoint {
                list = list.child(Self::entry(
                    format!("waiting-{id}"),
                    p.name.clone(),
                    detail,
                    None,
                    theme,
                    cx,
                ));
                continue;
            } else if !cat.can_select(p) {
                (t("Forget address", "移除地址"), Action::Forget(id.clone()))
            } else if p.route == PhoneRoute::IphoneMirroring && cat.linked().is_none() {
                (
                    t("Identify…", "确认设备…"),
                    Action::Page(Page::Mirror(id.clone())),
                )
            } else if routes.len() > 1 {
                (t("Add…", "添加…"), Action::Page(Page::Routes(id.clone())))
            } else {
                (t("Add", "添加"), Action::Select(id.clone(), None))
            };
            list = list.child(Self::entry(
                format!("add-{id}"),
                p.name.clone(),
                detail,
                Some(button),
                theme,
                cx,
            ));
        }
        let note = t(
            "Agents can request or take control of added devices according to your Autonomy Mode.",
            "添加后，Agent 可按当前自主模式请求或直接控制设备。",
        );
        list = list.child(
            div()
                .text_size(px(11.))
                .text_color(theme.secondary)
                .child(note),
        );

        list
    }

    fn list_routes(&self, id: &str, mut list: Div, theme: &Theme, cx: &Context<Self>) -> Div {
        let cat = &self.core.read(cx).catalog;

        list = list.child(section_label(t("Connection methods", "连接方式"), theme));
        let current = cat.active_for(id);
        for route in cat.related(id) {
            let Some(p) = cat.found.get(&route) else {
                list = list.child(Self::entry(
                    format!("offline-{route}"),
                    route,
                    t("Offline", "离线").into(),
                    None,
                    theme,
                    cx,
                ));
                continue;
            };
            let button = match current {
                _ if !cat.can_select(p) => None,
                None => Some((t("Use", "使用"), Action::Select(route.clone(), None))),
                Some(old) if *old == route => {
                    Some((t("Open", "打开"), Action::View(route.clone())))
                }
                Some(old) => Some((
                    t("Switch…", "切换…"),
                    Action::Page(Page::Switch {
                        from: old.clone(),
                        to: route.clone(),
                    }),
                )),
            };
            let label = if current == Some(&route) {
                t("Current", "当前")
            } else if p.available {
                t("Available", "可用")
            } else {
                t("Setup needed", "需要配置")
            };
            list = list.child(Self::entry(
                format!("route-{route}"),
                route_detail(p),
                format!("{} · {label}", p.name),
                button,
                theme,
                cx,
            ));
        }
        if cat.linked().is_none() && id.starts_with("ios-mirror:window:") && current.is_some() {
            list = list.child(Self::entry(
                "mirror-link".into(),
                t("Link to a USB iPhone", "关联 USB iPhone").into(),
                t(
                    "Linking ends current mirror control.",
                    "关联将结束当前镜像控制。",
                )
                .into(),
                Some((
                    t("Identify…", "确认设备…"),
                    Action::Page(Page::Mirror(id.to_owned())),
                )),
                theme,
                cx,
            ));
        }
        if let Some((mir, _)) = cat.linked()
            && cat.group(mir) == cat.group(id)
        {
            list = list.child(Self::entry(
                "unlink".into(),
                t("iPhone Mirroring", "iPhone 镜像").into(),
                t(
                    "Unlinking stops mirror control.",
                    "取消关联将停止镜像控制。",
                )
                .into(),
                Some((t("Unlink", "取消关联"), Action::Link(mir.to_owned(), None))),
                theme,
                cx,
            ));
        }
        if let Some(old) = current {
            list = list.child(Self::entry(
                "remove-device".into(),
                t("Remove device", "移除设备").into(),
                t(
                    "Includes all its connections.",
                    "包括这台设备的所有连接方式。",
                )
                .into(),
                Some((
                    t("Remove…", "移除…"),
                    Action::Page(Page::Remove(old.clone())),
                )),
                theme,
                cx,
            ));
        }

        list
    }

    pub(super) fn devices(&self, theme: &Theme, cx: &Context<Self>) -> Div {
        let core = self.core.read(cx);
        let cat = &core.catalog;
        let mut list = div().flex_none().flex().flex_col().gap(px(6.));
        if cat.save_failed {
            list = list.child(t(
                "Changes are temporary. Unable to save device preferences.",
                "设备设置保存失败，更改仅本次有效。",
            ));
        }
        if !matches!(self.page, Page::List) {
            list = list.child(
                super::card_button(
                    "device-back",
                    t("Back to devices", "返回设备列表"),
                    super::Tone::Plain,
                    theme,
                )
                .on_click(cx.listener(|c, _, _, cx| c.act(Action::Page(Page::List), cx))),
            );
        }
        match &self.page {
            Page::List => return self.list_devices(list, theme, cx),
            Page::Routes(id) => return self.list_routes(id, list, theme, cx),
            Page::Switch { from, to } => {
                if let Some(p) = cat.found.get(to) {
                    list = list.child(Self::entry(
                        "confirm-switch".into(),
                        route_detail(p),
                        t(
                            "Switching ends current control. Agents need new approval.",
                            "切换将结束当前控制，Agent 需要重新申请。",
                        )
                        .into(),
                        Some((
                            t("Switch", "确认切换"),
                            Action::Select(to.clone(), Some(from.clone())),
                        )),
                        theme,
                        cx,
                    ));
                }
            }
            Page::Remove(id) => {
                if let Some((_, name)) = cat.added().find(|(key, _)| *key == id) {
                    list = list.child(Self::entry(
                        "confirm-remove".into(),
                        name.to_owned(),
                        t(
                            "Stop all control and remove every connection?",
                            "停止控制并移除所有连接方式？",
                        )
                        .into(),
                        Some((t("Remove", "确认移除"), Action::Remove(id.clone()))),
                        theme,
                        cx,
                    ));
                }
            }
            Page::Mirror(mir) => {
                list = list.child(t(
                    "Which iPhone is in this mirror window? Linking does not grant control.",
                    "镜像中是哪台 iPhone？关联不会授予控制权。",
                ));
                for p in cat.found.values().filter(|p| {
                    matches!(
                        p.route,
                        PhoneRoute::IosCoreDevice
                            | PhoneRoute::IosUsbPending
                            | PhoneRoute::IosUsbUnsupported
                    ) && !p
                        .os_version
                        .as_deref()
                        .is_some_and(|v| v.starts_with("iPadOS"))
                }) {
                    list = list.child(Self::entry(
                        format!("link-{}", p.id),
                        p.name.clone(),
                        format!("USB · {}", p.serial),
                        Some((
                            t("Same phone", "是这台"),
                            Action::Link(mir.clone(), Some(p.id.clone())),
                        )),
                        theme,
                        cx,
                    ));
                }
                if cat.selected(mir) {
                    return list;
                }
                list = list.child(Self::entry(
                    "separate".into(),
                    t("Another iPhone", "另一台 iPhone").into(),
                    t("Only for this mirror window.", "仅限当前镜像窗口。").into(),
                    Some((
                        t("Add separately", "单独添加"),
                        Action::Select(mir.clone(), None),
                    )),
                    theme,
                    cx,
                ));
            }
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn concrete_network_labels_distinguish_lan_and_mesh_addresses() {
        for (address, label) in [
            ("192.168.1.42:5555", t("LAN", "局域网")),
            ("pixel.local:5555", t("LAN", "局域网")),
            ("100.81.24.16:5555", "Tailscale"),
            ("10.223.0.9:5555", "EraMesh"),
            ("203.0.113.4:5555", t("Direct TCP", "TCP 直连")),
        ] {
            let endpoint = parse_remote_input(address).unwrap();
            assert_eq!(network_label(&endpoint), label);
        }
    }
}
