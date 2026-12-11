//! Data-driven setup screen plans rendered by `ui/viewer.rs` (ADR 0037).
//!
//! All user-facing copy lives here via `t("EN", "ZH")` / `tf!(…)` while
//! `ui/viewer.rs` renders any [`SetupPlan`] without backend-specific logic.

use super::{ios_mirroring, remote, wda};
use crate::i18n::{Lang, lang, t};
use agent_screen_model::ios_coredevice::{CdFailure, CdStage};
use agent_screen_model::phone::{AndroidSetupKind, PhoneInfo, PhoneRoute, classify_android_setup};
use agent_screen_model::remote_phone::{format_host_port, parse_remote_ios_serial};
use agent_screen_model::wda::WdaPhase;
use gpui::SharedString;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SetupTone {
    Neutral,
    Secondary,
    Warning,
    #[expect(
        dead_code,
        reason = "the Viewer paints it, but no setup plan uses it yet"
    )]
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
    #[expect(
        dead_code,
        reason = "the Viewer handles it, but no setup plan offers it yet"
    )]
    OpenCameraSettings,
    AskTrust,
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
                Some(usb_needs_27_plan(
                    info.os_version.as_deref(),
                    has_mirroring,
                    retrying,
                ))
            }
        }
    }
}

/// `ios-usb-needs-27`: an iOS 17-26 iPhone on the WDA route with no Xcode on
/// this Mac. USB control needs iOS 27 (or Xcode), so mirroring leads and there
/// is deliberately no Start USB Control button (ADR 0037).
fn usb_needs_27_plan(os_version: Option<&str>, has_mirroring: bool, retrying: bool) -> SetupPlan {
    let v = os_version
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("iOS 17–26");
    let mut actions = Vec::new();
    if has_mirroring {
        actions.push(mirroring_button(
            t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
            true,
        ));
    }
    actions.push(SetupButton {
        id: "setup-reconnect",
        label: reconnect_label(retrying),
        action: SetupAction::Retry,
        primary: false,
        busy: retrying,
    });
    SetupPlan {
        code: "ios-usb-needs-27",
        title: t("USB control needs iOS 27", "USB 控制需要 iOS 27").into(),
        steps: vec![
            tf!("This iPhone runs {v}.", "这台 iPhone 运行 {v}。").into(),
            t(
                "Use iPhone Mirroring to control it now.",
                "现在可用“iPhone 镜像”控制。",
            )
            .into(),
        ],
        note: Some(
            t(
                "With Xcode installed, Agent Screen can also start USB control on this iOS.",
                "安装 Xcode 后，Agent Screen 也可在此版本启动 USB 控制。",
            )
            .into(),
        ),
        detail: None,
        progress: None,
        actions,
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

fn try_again_label(retrying: bool) -> SharedString {
    if retrying {
        t("Checking…", "正在检测…").into()
    } else {
        t("Try Again", "重试").into()
    }
}

fn mirroring_button(label: &str, primary: bool) -> SetupButton {
    SetupButton {
        id: "setup-open-mirroring",
        label: label.to_string().into(),
        action: SetupAction::OpenMirroring,
        primary,
        busy: false,
    }
}

fn try_again_button(retrying: bool) -> SetupButton {
    SetupButton {
        id: "setup-reconnect",
        label: try_again_label(retrying),
        action: SetupAction::Retry,
        primary: true,
        busy: retrying,
    }
}

fn non_empty(text: &str) -> Option<String> {
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

/// The setup screen for a CoreDevice session `stage`, or `None` once the
/// phone is live (`Ready`). Copy follows ADR 0037 §1a.
pub(crate) fn plan_for_coredevice_stage(
    stage: &CdStage,
    is_first_download: bool,
    retrying: bool,
) -> Option<SetupPlan> {
    let code = stage.setup_code()?;
    let has_mirroring = ios_mirroring::is_installed();
    let mut plan = SetupPlan {
        code,
        title: SharedString::default(),
        steps: Vec::new(),
        note: None,
        detail: None,
        progress: None,
        actions: Vec::new(),
    };
    match stage {
        CdStage::Ready => return None,
        CdStage::TrustNeeded { .. } => {
            plan.title = t("Trust this Mac on your iPhone", "在 iPhone 上信任这台 Mac").into();
            plan.steps = vec![
                t("Unlock your iPhone", "解锁 iPhone").into(),
                t(
                    "Tap Trust, then enter your passcode",
                    "轻点“信任”，然后输入密码",
                )
                .into(),
            ];
            plan.actions.push(SetupButton {
                id: "setup-ios-ask-trust",
                label: t("Ask Again", "重新询问").into(),
                action: SetupAction::AskTrust,
                primary: true,
                busy: false,
            });
        }
        CdStage::Locked => {
            plan.title = t("Unlock your iPhone", "请解锁 iPhone").into();
            plan.note = Some(
                t(
                    "Agent Screen connects as soon as it is unlocked.",
                    "解锁后自动连接。",
                )
                .into(),
            );
        }
        CdStage::DeveloperModeOff => {
            plan.title = t("Turn on Developer Mode", "打开开发者模式").into();
            plan.steps = vec![
                t("Click Show Switch on iPhone", "点击“在 iPhone 上显示开关”").into(),
                t(
                    "On iPhone: Settings > Privacy & Security > Developer Mode",
                    "在 iPhone 上：设置 > 隐私与安全性 > 开发者模式",
                )
                .into(),
                t(
                    "Tap Restart, then Turn On, and enter your passcode",
                    "轻点“重新启动”，重启后轻点“打开”并输入密码",
                )
                .into(),
            ];
            plan.note = Some(
                t(
                    "Apple requires Developer Mode for USB control. You can turn it off in Settings at any time.",
                    "Apple 要求打开开发者模式才能通过 USB 控制，可随时在设置中关闭。",
                )
                .into(),
            );
            plan.actions.push(SetupButton {
                id: "setup-ios-reveal-devmode",
                label: t("Show Switch on iPhone", "在 iPhone 上显示开关").into(),
                action: SetupAction::RevealDeveloperMode,
                primary: true,
                busy: false,
            });
            if has_mirroring {
                plan.actions.push(mirroring_button(
                    t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                    false,
                ));
            }
        }
        CdStage::Checking
        | CdStage::Downloading { .. }
        | CdStage::ReplacingOldDdi { .. }
        | CdStage::Signing
        | CdStage::Installing
        | CdStage::Starting => {
            plan.title = t("Preparing USB control", "正在准备 USB 控制").into();
            let status = match stage {
                CdStage::Downloading { pct } => tf!(
                    "Downloading Apple developer support files (18 MB)… {pct}%",
                    "正在下载 Apple 开发者支持文件（18 MB）… {pct}%"
                ),
                CdStage::Signing => {
                    t("Requesting Apple's signature…", "正在向 Apple 请求签名…").to_string()
                }
                CdStage::ReplacingOldDdi { old_build } => tf!(
                    "Replacing older support files ({old_build})…",
                    "正在替换旧版支持文件（{old_build}）…"
                ),
                CdStage::Installing => t("Installing on iPhone…", "正在安装到 iPhone…").to_string(),
                CdStage::Starting => {
                    t("Starting screen and input…", "正在启动画面与输入…").to_string()
                }
                _ => t("Checking iPhone…", "正在检查 iPhone…").to_string(),
            };
            plan.detail = Some((status, SetupTone::Neutral));
            plan.progress = stage.progress();
            if is_first_download || matches!(stage, CdStage::Downloading { .. }) {
                plan.note = Some(
                    t(
                        "One-time download from github.com/doronz88/DeveloperDiskImage, checked before use.",
                        "仅首次下载，来源 github.com/doronz88/DeveloperDiskImage，使用前校验。",
                    )
                    .into(),
                );
            }
        }
        CdStage::Failed(failure) => match failure {
            CdFailure::DdiDownload { hosts, detail } => {
                plan.title = t("Couldn't download the support files", "无法下载支持文件").into();
                let mut text = hosts.join(", ");
                if let Some(detail) = non_empty(detail) {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(&detail);
                }
                plan.detail = non_empty(&text).map(|text| (text, SetupTone::Warning));
                plan.note = Some(
                    t(
                        "Check the network or proxy, then try again.",
                        "请检查网络或代理后重试。",
                    )
                    .into(),
                );
                plan.actions.push(try_again_button(retrying));
            }
            CdFailure::DdiHashMismatch { file, detail } => {
                plan.title = t(
                    "The downloaded files failed the check",
                    "下载的文件未通过校验",
                )
                .into();
                plan.detail = Some((format!("{file}: {detail}"), SetupTone::Warning));
                plan.note = Some(t("Agent Screen removed them.", "已移除这些文件。").into());
                plan.actions.push(try_again_button(retrying));
            }
            CdFailure::TssOffline { detail } => {
                plan.title = t(
                    "Couldn't reach Apple to sign the files",
                    "无法连接 Apple 完成签名",
                )
                .into();
                plan.detail = non_empty(detail).map(|text| (text, SetupTone::Warning));
                plan.note = Some(
                    t(
                        "This step needs internet after each iPhone restart.",
                        "iPhone 每次重启后，此步骤需要联网。",
                    )
                    .into(),
                );
                plan.actions.push(try_again_button(retrying));
            }
            CdFailure::TssRejected { status, message } => {
                plan.title = t(
                    "Apple declined to sign for this iPhone",
                    "Apple 拒绝为这台 iPhone 签名",
                )
                .into();
                plan.detail = Some((format!("status={status}: {message}"), SetupTone::Warning));
                plan.note = Some(
                    t(
                        "Update Agent Screen, or use iPhone Mirroring.",
                        "请更新 Agent Screen，或改用“iPhone 镜像”。",
                    )
                    .into(),
                );
                plan.actions.push(try_again_button(retrying));
                if has_mirroring {
                    plan.actions.push(mirroring_button(
                        t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                        false,
                    ));
                }
            }
            CdFailure::DdiInstall { routine, detail } => {
                plan.title = t(
                    "iPhone refused the support files",
                    "iPhone 拒绝安装支持文件",
                )
                .into();
                plan.detail = Some((format!("{routine}: {detail}"), SetupTone::Warning));
                plan.actions.push(try_again_button(retrying));
            }
            CdFailure::XcodeLoop { old_build } => {
                plan.title = t(
                    "Xcode on this Mac keeps restoring older support files",
                    "这台 Mac 上的 Xcode 不断恢复旧版支持文件",
                )
                .into();
                plan.detail = non_empty(old_build).map(|text| (text, SetupTone::Warning));
                plan.note = Some(
                    t(
                        "Quit Xcode or update to Xcode 27, then try again.",
                        "请退出 Xcode 或升级到 Xcode 27 后重试。",
                    )
                    .into(),
                );
                plan.actions.push(try_again_button(retrying));
            }
            CdFailure::NoServices {
                ios_build,
                ddi_build,
                missing,
            } => {
                plan.title = t(
                    "This iOS version doesn't offer USB screen control",
                    "此 iOS 版本不提供 USB 画面控制",
                )
                .into();
                plan.detail = Some((
                    format!(
                        "iOS {ios_build}\nDDI {ddi_build}\nmissing: {}",
                        missing.join(", ")
                    ),
                    SetupTone::Warning,
                ));
                plan.note = Some(t("Update Agent Screen.", "请更新 Agent Screen。").into());
                if has_mirroring {
                    plan.actions.push(mirroring_button(
                        t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                        true,
                    ));
                }
            }
            CdFailure::UsbLost { detail } => {
                plan.title = t("Lost the USB connection", "USB 连接已断开").into();
                plan.detail = non_empty(detail).map(|text| (text, SetupTone::Secondary));
                plan.note = Some(t("Reconnect the cable.", "请重新连接数据线。").into());
                plan.actions.push(try_again_button(retrying));
            }
        },
    }
    Some(plan)
}

/// Realistic sample plan for `debugShow phone-setup-<code>`; `None` for an
/// unknown code.
pub(crate) fn preview_plan(code: &str) -> Option<SetupPlan> {
    let failed =
        |failure: CdFailure| plan_for_coredevice_stage(&CdStage::Failed(failure), false, false);
    match code {
        "ios-trust" => {
            plan_for_coredevice_stage(&CdStage::TrustNeeded { denied: false }, false, false)
        }
        "ios-locked" => plan_for_coredevice_stage(&CdStage::Locked, false, false),
        "ios-devmode" => plan_for_coredevice_stage(&CdStage::DeveloperModeOff, false, false),
        "ios-ddi" => plan_for_coredevice_stage(&CdStage::Downloading { pct: 42 }, true, false),
        "ios-ddi-download" => failed(CdFailure::DdiDownload {
            hosts: vec![
                "raw.githubusercontent.com".into(),
                "cdn.jsdelivr.net".into(),
            ],
            detail: "curl: (28) Connection timed out after 30001 milliseconds".into(),
        }),
        "ios-ddi-hash" => failed(CdFailure::DdiHashMismatch {
            file: "Image.dmg".into(),
            detail: "SHA-384 mismatch".into(),
        }),
        "ios-ddi-tss-offline" => failed(CdFailure::TssOffline {
            detail: "gs.apple.com: could not resolve host".into(),
        }),
        "ios-ddi-tss-rejected" => failed(CdFailure::TssRejected {
            status: "94".into(),
            message: "This device isn't eligible for the requested build.".into(),
        }),
        "ios-ddi-install" => failed(CdFailure::DdiInstall {
            routine: "InstallCryptex".into(),
            detail: "MobileStorageMounter error 0xE8000003".into(),
        }),
        "ios-ddi-xcode-loop" => failed(CdFailure::XcodeLoop {
            old_build: "17F113".into(),
        }),
        "ios-no-services" => failed(CdFailure::NoServices {
            ios_build: "27A5280h".into(),
            ddi_build: "27B52".into(),
            missing: vec!["com.apple.coredevice.displayservice".into()],
        }),
        "ios-usb-lost" => failed(CdFailure::UsbLost {
            detail: "USB iPhone disconnected".into(),
        }),
        "ios-usb-needs-27" => Some(usb_needs_27_plan(
            Some("iOS 18.4"),
            ios_mirroring::is_installed(),
            false,
        )),
        _ => None,
    }
}

/// Legacy placeholder for `IosUsbPending` / `IosCoreDevice` phones whose live
/// session has no stage yet; kept until the driver calls
/// [`plan_for_coredevice_stage`] directly.
pub(crate) fn plan_for_coredevice_stub(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let stage = match info.route {
        PhoneRoute::IosUsbPending => CdStage::TrustNeeded { denied: false },
        _ => CdStage::Checking,
    };
    plan_for_coredevice_stage(&stage, false, retrying)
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
