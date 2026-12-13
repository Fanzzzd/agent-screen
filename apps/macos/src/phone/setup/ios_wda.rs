//! Setup plans for the WebDriverAgent routes, USB and remote.

use super::{
    SetupAction, SetupButton, SetupPlan, SetupTone, mirroring_button, reconnect_button,
    remote_actions, remote_detail,
};
use crate::i18n::{Lang, lang, t};
use crate::phone::{ios_mirroring, wda};
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};
use agent_screen_model::remote_phone::{format_host_port, parse_remote_ios_serial};
use agent_screen_model::wda::{WdaFailure, WdaPhase};

pub(crate) fn plan_for_ios_wda(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    if info.route == PhoneRoute::IosWdaEndpoint {
        return Some(remote_plan(info, retrying));
    }
    let has_mirroring = ios_mirroring::is_installed();
    let has_xcode = wda::cached_environment().has_xcode;
    Some(match wda::phase(&info.serial) {
        phase @ (WdaPhase::Downloading | WdaPhase::Building | WdaPhase::Starting) => {
            busy_plan(&phase, has_mirroring)
        }
        WdaPhase::Failed(failure) => failed_plan(&failure, has_xcode, has_mirroring, retrying),
        WdaPhase::Idle | WdaPhase::Running if has_xcode => idle_plan(has_mirroring, retrying),
        WdaPhase::Idle | WdaPhase::Running => {
            usb_needs_27_plan(info.os_version.as_deref(), has_mirroring, retrying)
        }
    })
}

/// `ios-remote-unreachable`: a WDA endpoint over the network didn't answer.
fn remote_plan(info: &PhoneInfo, retrying: bool) -> SetupPlan {
    let target_addr = parse_remote_ios_serial(&info.serial)
        .map(|target| format_host_port(&target.host, target.http_port))
        .unwrap_or_else(|| info.serial.clone());
    let mut plan = SetupPlan::new(
        "ios-remote-unreachable",
        t(
            "Remote iPhone isn’t reachable yet",
            "暂时连不上这台远程 iPhone",
        ),
    );
    plan.steps = vec![
        t(
            "Check that Tailscale or EraMesh is connected on both devices",
            "确认两端设备的 Tailscale 或 EraMesh 已连接",
        )
        .into(),
        t(
            "Ensure WebDriverAgent or AgentScreen share-ios is running on the remote side",
            "确认远端正在运行 WebDriverAgent 或 AgentScreen share-ios",
        )
        .into(),
    ];
    plan.detail = Some(remote_detail(
        target_addr,
        info.status_note.as_deref(),
        retrying,
    ));
    plan.actions = remote_actions(retrying);
    plan
}

/// `ios-wda-busy`: WDA is downloading, building or starting.
fn busy_plan(phase: &WdaPhase, has_mirroring: bool) -> SetupPlan {
    let status = match phase {
        WdaPhase::Downloading => t(
            "Downloading WebDriverAgent source…",
            "正在下载 WebDriverAgent 源码…",
        ),
        WdaPhase::Building => t(
            "Building and signing WebDriverAgent with Xcode (first time takes ~1 min)…",
            "正在通过 Xcode 编译并签名 WebDriverAgent（首次约需 1 分钟）…",
        ),
        _ => t(
            "Starting WebDriverAgent on your iPhone…",
            "正在 iPhone 上启动 WebDriverAgent…",
        ),
    };
    let mut plan = SetupPlan::new(
        "ios-wda-busy",
        t("Setting up USB control…", "正在配置 USB 控制…"),
    );
    plan.detail = Some((status.to_string(), SetupTone::Neutral));
    if has_mirroring {
        plan.actions.push(mirroring_button(
            t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
            false,
        ));
    }
    plan
}

/// `ios-wda-failed`: the last WDA start failed.
fn failed_plan(
    failure: &WdaFailure,
    has_xcode: bool,
    has_mirroring: bool,
    retrying: bool,
) -> SetupPlan {
    let msg = match lang() {
        Lang::ZhHans => failure.summary_zh(),
        Lang::En => failure.summary_en(),
    };
    let mut plan = SetupPlan::new(
        "ios-wda-failed",
        t("USB control needs a quick step", "USB 控制需要完成一步"),
    );
    plan.detail = Some((msg, SetupTone::Warning));
    plan.actions = vec![
        SetupButton {
            id: "setup-start-wda",
            label: t("Retry USB Control", "重试 USB 控制").into(),
            action: SetupAction::StartWda,
            primary: has_xcode || !has_mirroring,
            busy: false,
        },
        reconnect_button(retrying),
    ];
    if has_mirroring {
        plan.actions.push(mirroring_button(
            t("Open iPhone Mirroring", "打开“iPhone 镜像”"),
            !has_xcode,
        ));
    }
    plan
}

/// `ios-wda-setup`: Xcode is here, so one click starts USB control.
fn idle_plan(has_mirroring: bool, retrying: bool) -> SetupPlan {
    let mut plan = SetupPlan::new(
        "ios-wda-setup",
        t(
            "Ready for USB control on this iPhone",
            "这台 iPhone 可一键启动 USB 控制",
        ),
    );
    plan.steps = vec![
        t(
            "Unlock your iPhone and tap Trust This Computer",
            "解锁 iPhone 并点击“信任此电脑”",
        )
        .into(),
        t(
            "Turn on Developer Mode in Settings -> Privacy & Security",
            "在“设置 -> 隐私与安全性”中打开“开发者模式”",
        )
        .into(),
        t("Click Start USB Control below", "点击下方“启动 USB 控制”").into(),
    ];
    plan.actions = vec![
        SetupButton {
            id: "setup-start-wda",
            label: t("Start USB Control", "启动 USB 控制").into(),
            action: SetupAction::StartWda,
            primary: true,
            busy: false,
        },
        reconnect_button(retrying),
    ];
    if has_mirroring {
        plan.actions.push(mirroring_button(
            t(
                "Open iPhone Mirroring (No Setup)",
                "打开“iPhone 镜像”（免配置）",
            ),
            false,
        ));
    }
    plan
}

/// `ios-usb-needs-27`: an iOS 17-26 iPhone on the WDA route with no Xcode on
/// this Mac. USB control needs iOS 27 (or Xcode), so mirroring leads and there
/// is deliberately no Start USB Control button (ADR 0037).
pub(super) fn usb_needs_27_plan(
    os_version: Option<&str>,
    has_mirroring: bool,
    retrying: bool,
) -> SetupPlan {
    let v = os_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("iOS 17–26");
    let mut plan = SetupPlan::new(
        "ios-usb-needs-27",
        t("USB control needs iOS 27", "USB 控制需要 iOS 27"),
    );
    plan.steps = vec![
        tf!("This iPhone runs {v}.", "这台 iPhone 运行 {v}。").into(),
        t(
            "Use iPhone Mirroring to control it now.",
            "现在可用“iPhone 镜像”控制。",
        )
        .into(),
    ];
    plan.note = Some(
        t(
            "With Xcode installed, Agent Screen can also start USB control on this iOS.",
            "安装 Xcode 后，Agent Screen 也可在此版本启动 USB 控制。",
        )
        .into(),
    );
    if has_mirroring {
        plan.actions.push(mirroring_button(
            t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
            true,
        ));
    }
    plan.actions.push(reconnect_button(retrying));
    plan
}
