//! Setup plans for Android phones over USB or a remote ADB endpoint.

use super::{SetupAction, SetupButton, SetupPlan, remote_actions};
use crate::i18n::t;
use crate::phone::remote;
use agent_screen_model::phone::{AndroidSetupKind, PhoneInfo, PhoneRoute, classify_android_setup};

pub(crate) fn plan_for_android(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let is_remote_endpoint =
        info.route == PhoneRoute::AdbEndpoint || remote::endpoint_for_phone_id(&info.id).is_some();
    if is_remote_endpoint {
        let target_addr = remote::endpoint_for_phone_id(&info.id)
            .map(|ep| ep.addr_string())
            .unwrap_or_else(|| info.serial.clone());
        return Some(remote_plan(info, target_addr, retrying));
    }

    let (code, title, steps) = match classify_android_setup(info.status_note.as_deref()) {
        AndroidSetupKind::Unauthorized => (
            "android-unauthorized",
            t(
                "Allow USB debugging on this Android phone",
                "请在这台 Android 手机上允许 USB 调试",
            ),
            vec![
                t(
                    "Unlock the phone and check the USB debugging dialog",
                    "解锁手机，查看屏幕上的“允许 USB 调试”弹窗",
                )
                .into(),
                t(
                    "Tick Always allow from this computer and tap Allow",
                    "勾选“一律允许使用这台计算机进行调试”并点“允许”",
                )
                .into(),
            ],
        ),
        AndroidSetupKind::Offline => (
            "android-offline",
            t(
                "This Android phone is offline",
                "这台 Android 手机处于离线状态",
            ),
            vec![
                t(
                    "Click Restart ADB below, or reconnect the USB cable",
                    "点击下方“重启 ADB”，或重新插拔 USB 数据线",
                )
                .into(),
                t(
                    "Keep the phone unlocked and allow USB debugging",
                    "保持手机解锁并允许 USB 调试",
                )
                .into(),
            ],
        ),
        AndroidSetupKind::Other => (
            "android-not-ready",
            t(
                "This Android phone isn’t ready yet",
                "这台 Android 手机尚未就绪",
            ),
            vec![
                t(
                    "Unlock the phone and allow USB debugging for this Mac",
                    "解锁手机，并允许这台 Mac 进行 USB 调试",
                )
                .into(),
                t(
                    "If it stays offline, click Restart ADB below",
                    "如果仍然离线，请点击下方“重启 ADB”",
                )
                .into(),
            ],
        ),
    };
    Some(SetupPlan {
        code,
        title: title.into(),
        steps,
        note: None,
        detail: None,
        status: None,
        progress: None,
        actions: vec![
            SetupButton {
                id: "setup-restart-adb",
                label: t("Restart ADB", "重启 ADB").into(),
                action: SetupAction::RestartAdb,
                primary: true,
                busy: false,
            },
            SetupButton {
                id: "setup-scan-again",
                label: t("Reconnect", "重新连接").into(),
                action: SetupAction::Retry,
                primary: false,
                busy: retrying,
            },
        ],
    })
}

/// `android-remote-unreachable`: a remote ADB endpoint didn't answer.
fn remote_plan(info: &PhoneInfo, target_addr: String, retrying: bool) -> SetupPlan {
    let mut plan = SetupPlan::new(
        "android-remote-unreachable",
        t(
            "Remote Android isn’t reachable yet",
            "暂时连不上这台远程 Android",
        ),
    );
    plan.steps = vec![
        t(
            "Check that Tailscale or EraMesh is connected and the port forward is active",
            "确认 Tailscale 或 EraMesh 已连接且端口转发正常",
        )
        .into(),
        t(
            "Ensure wireless ADB (for example adb tcpip 5555) is listening on the phone",
            "确认手机已开启无线 ADB（例如 adb tcpip 5555）",
        )
        .into(),
    ];
    if retrying {
        plan.status = Some(tf!("Checking {target_addr}…", "正在检测 {target_addr}…"));
    } else {
        plan.detail = Some(match info.status_note.as_deref().map(str::trim) {
            Some(note) if note.contains(&target_addr) => note.to_string(),
            Some(note) if !note.is_empty() => format!("{target_addr}\n{note}"),
            _ => target_addr,
        });
    }
    plan.actions = remote_actions(retrying);
    plan
}
