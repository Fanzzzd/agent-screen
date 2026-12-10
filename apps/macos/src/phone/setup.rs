//! Data-driven setup screen plans rendered by `ui/viewer.rs` (ADR 0037).
//!
//! All user-facing copy lives here via `t("EN", "ZH")` / `tf!(…)` while
//! `ui/viewer.rs` renders any [`SetupPlan`] without backend-specific logic.

use super::{ios_mirroring, remote, wda};
use crate::i18n::{Lang, lang, t};
use agent_screen_model::phone::{AndroidSetupKind, PhoneInfo, PhoneRoute, classify_android_setup};
use agent_screen_model::remote_phone::{format_host_port, parse_remote_ios_serial};
use agent_screen_model::wda::WdaPhase;
use gpui::SharedString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupTone {
    Neutral,
    Secondary,
    Warning,
    #[allow(dead_code)]
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupAction {
    Retry,
    OpenMirroring,
    StartWda,
    RestartAdb,
    RemoveEndpoint,
    RetryEndpoint,
    #[allow(dead_code)]
    OpenCameraSettings,
    #[allow(dead_code)]
    AskTrust,
    #[allow(dead_code)]
    RevealDeveloperMode,
}

#[derive(Clone, Debug)]
pub(crate) struct SetupButton {
    pub id: &'static str,
    pub label: SharedString,
    pub action: SetupAction,
    pub primary: bool,
    pub busy: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct SetupPlan {
    /// Stable screen identifier (also the `debugShow` `phone-setup-<code>` suffix).
    #[allow(dead_code)]
    pub code: &'static str,
    pub title: SharedString,
    pub steps: Vec<SharedString>,
    pub note: Option<SharedString>,
    /// Raw technical error detail (never translated).
    pub detail: Option<(String, SetupTone)>,
    pub progress: Option<f32>,
    pub actions: Vec<SetupButton>,
}

fn retry_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Retry Connection", "重试连接").into()
    }
}

fn reconnect_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Reconnect", "重新连接").into()
    }
}

fn remote_detail(
    target_addr: String,
    status_note: Option<&str>,
    retrying: bool,
) -> (String, SetupTone) {
    if retrying {
        return (
            tf!("Checking {target_addr}…", "正在检测 {target_addr}…"),
            SetupTone::Neutral,
        );
    }
    if let Some(note) = status_note.map(str::trim).filter(|s| !s.is_empty()) {
        let text = if note.contains(&target_addr) {
            note.to_string()
        } else {
            format!("{target_addr}\n{note}")
        };
        (text, SetupTone::Warning)
    } else {
        (target_addr, SetupTone::Secondary)
    }
}

pub(crate) fn plan_for_ios_wda(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    if info.route == PhoneRoute::IosWdaEndpoint {
        let target_addr = parse_remote_ios_serial(&info.serial)
            .map(|target| format_host_port(&target.host, target.http_port))
            .unwrap_or_else(|| info.serial.clone());
        return Some(SetupPlan {
            code: "ios-remote-unreachable",
            title: t(
                "Remote iPhone isn’t reachable yet",
                "暂时连不上这台远程 iPhone",
            )
            .into(),
            steps: vec![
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
            ],
            note: None,
            detail: Some(remote_detail(
                target_addr,
                info.status_note.as_deref(),
                retrying,
            )),
            progress: None,
            actions: vec![
                SetupButton {
                    id: "setup-retry-remote",
                    label: retry_label(retrying),
                    action: SetupAction::RetryEndpoint,
                    primary: true,
                    busy: retrying,
                },
                SetupButton {
                    id: "setup-remove-remote",
                    label: t("Remove", "移除").into(),
                    action: SetupAction::RemoveEndpoint,
                    primary: false,
                    busy: false,
                },
            ],
        });
    }

    let phase = wda::phase(&info.serial);
    let env = wda::cached_environment();
    let has_mirroring = ios_mirroring::is_installed();
    let reconnect = reconnect_label(retrying);

    match phase {
        WdaPhase::Downloading | WdaPhase::Building | WdaPhase::Starting => {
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
            let mut actions = Vec::new();
            if has_mirroring {
                actions.push(SetupButton {
                    id: "setup-open-mirroring",
                    label: t("Use iPhone Mirroring", "改用“iPhone 镜像”").into(),
                    action: SetupAction::OpenMirroring,
                    primary: false,
                    busy: false,
                });
            }
            Some(SetupPlan {
                code: "ios-wda-busy",
                title: t("Setting up USB control…", "正在配置 USB 控制…").into(),
                steps: Vec::new(),
                note: None,
                detail: Some((status.to_string(), SetupTone::Neutral)),
                progress: None,
                actions,
            })
        }
        WdaPhase::Failed(failure) => {
            let msg = match lang() {
                Lang::ZhHans => failure.summary_zh(),
                Lang::En => failure.summary_en(),
            };
            let mut actions = vec![
                SetupButton {
                    id: "setup-start-wda",
                    label: t("Retry USB Control", "重试 USB 控制").into(),
                    action: SetupAction::StartWda,
                    primary: env.has_xcode || !has_mirroring,
                    busy: false,
                },
                SetupButton {
                    id: "setup-reconnect",
                    label: reconnect,
                    action: SetupAction::Retry,
                    primary: false,
                    busy: retrying,
                },
            ];
            if has_mirroring {
                actions.push(SetupButton {
                    id: "setup-open-mirroring",
                    label: t("Open iPhone Mirroring", "打开“iPhone 镜像”").into(),
                    action: SetupAction::OpenMirroring,
                    primary: !env.has_xcode,
                    busy: false,
                });
            }
            Some(SetupPlan {
                code: "ios-wda-failed",
                title: t("USB control needs a quick step", "USB 控制需要完成一步").into(),
                steps: Vec::new(),
                note: None,
                detail: Some((msg, SetupTone::Warning)),
                progress: None,
                actions,
            })
        }
        WdaPhase::Idle | WdaPhase::Running => {
            let mut actions = vec![
                SetupButton {
                    id: "setup-start-wda",
                    label: t("Start USB Control", "启动 USB 控制").into(),
                    action: SetupAction::StartWda,
                    primary: env.has_xcode || !has_mirroring,
                    busy: false,
                },
                SetupButton {
                    id: "setup-reconnect",
                    label: reconnect,
                    action: SetupAction::Retry,
                    primary: false,
                    busy: retrying,
                },
            ];
            if has_mirroring {
                actions.push(SetupButton {
                    id: "setup-open-mirroring",
                    label: t(
                        "Open iPhone Mirroring (No Setup)",
                        "打开“iPhone 镜像”（免配置）",
                    )
                    .into(),
                    action: SetupAction::OpenMirroring,
                    primary: !env.has_xcode,
                    busy: false,
                });
            }
            if env.has_xcode {
                Some(SetupPlan {
                    code: "ios-wda-setup",
                    title: t(
                        "Ready for USB control on this iPhone",
                        "这台 iPhone 可一键启动 USB 控制",
                    )
                    .into(),
                    steps: vec![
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
                    ],
                    note: None,
                    detail: None,
                    progress: None,
                    actions,
                })
            } else {
                Some(SetupPlan {
                    code: "ios-wda-no-xcode",
                    title: t(
                        "Start USB Control or open iPhone Mirroring",
                        "启动 USB 控制或打开“iPhone 镜像”",
                    )
                    .into(),
                    steps: vec![
                        t(
                            "Click Open iPhone Mirroring below (no setup needed)",
                            "点击下方“打开 iPhone 镜像”（无需额外配置）",
                        )
                        .into(),
                        t(
                            "Or click Start USB Control if WebDriverAgent is already installed on this iPhone",
                            "如果这台 iPhone 已安装 WebDriverAgent，也可直接点“启动 USB 控制”",
                        )
                        .into(),
                    ],
                    note: Some(
                        t(
                            "First-time USB WebDriverAgent signing requires Xcode from the App Store.",
                            "首次签名安装 WebDriverAgent 需要从 App Store 安装 Xcode。",
                        )
                        .into(),
                    ),
                    detail: None,
                    progress: None,
                    actions,
                })
            }
        }
    }
}

pub(crate) fn plan_for_mirroring(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let mut actions = Vec::new();
    if ios_mirroring::is_installed() {
        actions.push(SetupButton {
            id: "setup-open-mirroring",
            label: t("Open iPhone Mirroring", "打开“iPhone 镜像”").into(),
            action: SetupAction::OpenMirroring,
            primary: true,
            busy: false,
        });
    }
    actions.push(SetupButton {
        id: "setup-reconnect",
        label: reconnect_label(retrying),
        action: SetupAction::Retry,
        primary: false,
        busy: retrying,
    });
    Some(SetupPlan {
        code: "ios-mirroring-closed",
        title: t("iPhone Mirroring isn’t open", "“iPhone 镜像”未打开").into(),
        steps: vec![
            t(
                "Click Open iPhone Mirroring below",
                "点击下方“打开 iPhone 镜像”",
            )
            .into(),
            t(
                "Unlock it once with your Mac password or Touch ID",
                "用 Mac 密码或触控 ID 解锁一次",
            )
            .into(),
        ],
        note: None,
        detail: None,
        progress: None,
        actions,
    })
}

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
        return Some(SetupPlan {
            code: "android-remote-unreachable",
            title: t(
                "Remote Android isn’t reachable yet",
                "暂时连不上这台远程 Android",
            )
            .into(),
            steps: vec![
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
            ],
            note: None,
            detail: Some(remote_detail(
                target_addr,
                info.status_note.as_deref(),
                retrying,
            )),
            progress: None,
            actions: vec![
                SetupButton {
                    id: "setup-retry-remote",
                    label: retry_label(retrying),
                    action: SetupAction::RetryEndpoint,
                    primary: true,
                    busy: retrying,
                },
                SetupButton {
                    id: "setup-remove-remote",
                    label: t("Remove", "移除").into(),
                    action: SetupAction::RemoveEndpoint,
                    primary: false,
                    busy: false,
                },
            ],
        });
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

pub(crate) fn plan_for_simulator(info: &PhoneInfo, _retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    Some(SetupPlan {
        code: "ios-simulator-stopped",
        title: t("This simulator isn’t running", "这个模拟器未运行").into(),
        steps: vec![t("Boot it in Xcode’s Simulator", "在 Xcode 的模拟器中启动它").into()],
        note: None,
        detail: None,
        progress: None,
        actions: Vec::new(),
    })
}

/// Placeholder setup plans for `IosUsbPending` / `IosCoreDevice` until Phase 3a/3b
/// connects the live CoreDevice session and full 12-screen flow.
pub(crate) fn plan_for_coredevice_stub(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let reconnect = SetupButton {
        id: "setup-reconnect",
        label: reconnect_label(retrying),
        action: SetupAction::Retry,
        primary: true,
        busy: retrying,
    };
    match info.route {
        PhoneRoute::IosUsbPending => Some(SetupPlan {
            code: "ios-trust",
            title: t("Trust this Mac on your iPhone", "在 iPhone 上信任这台 Mac").into(),
            steps: vec![
                t("Unlock your iPhone", "解锁 iPhone").into(),
                t(
                    "Tap Trust, then enter your passcode",
                    "轻点“信任”，然后输入密码",
                )
                .into(),
            ],
            note: None,
            detail: info
                .status_note
                .clone()
                .filter(|s| !s.trim().is_empty())
                .map(|s| (s, SetupTone::Warning)),
            progress: None,
            actions: vec![reconnect],
        }),
        _ => Some(SetupPlan {
            code: "ios-ddi",
            title: t("Preparing USB control", "正在准备 USB 控制").into(),
            steps: vec![t("Checking iPhone…", "正在检查 iPhone…").into()],
            note: None,
            detail: info
                .status_note
                .clone()
                .filter(|s| !s.trim().is_empty())
                .map(|s| (s, SetupTone::Neutral)),
            progress: None,
            actions: vec![reconnect],
        }),
    }
}

/// Build a setup plan for a synthetic phone simulating `simulated_route`.
pub(crate) fn plan_for_route(
    simulated_route: PhoneRoute,
    info: &PhoneInfo,
    retrying: bool,
) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let mut routed = info.clone();
    routed.route = simulated_route;
    match simulated_route {
        PhoneRoute::Adb | PhoneRoute::AdbEndpoint => plan_for_android(&routed, retrying),
        PhoneRoute::IosWda | PhoneRoute::IosWdaEndpoint => plan_for_ios_wda(&routed, retrying),
        PhoneRoute::IphoneMirroring => plan_for_mirroring(&routed, retrying),
        PhoneRoute::IosSimulator => plan_for_simulator(&routed, retrying),
        PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending => {
            plan_for_coredevice_stub(&routed, retrying)
        }
        PhoneRoute::Synthetic => None,
    }
}
