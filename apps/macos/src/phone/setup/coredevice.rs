//! Setup plans for the iOS 27 `CoreDevice` route.

use super::{SetupAction, SetupButton, SetupPlan, mirroring_button, retry_button};
use crate::i18n::t;
use crate::phone::ios_mirroring;
use agent_screen_model::ios_coredevice::{CdFailure, CdStage};

pub(crate) fn usb_needs_27_plan(os_version: Option<&str>, has_mirroring: bool) -> SetupPlan {
    let ipad = os_version.is_some_and(|v| v.starts_with("iPadOS"));
    let mut plan = SetupPlan::new(
        "ios-usb-needs-27",
        if ipad {
            t(
                "USB control requires iPadOS 27 or later",
                "USB 控制需要 iPadOS 27 或更高版本",
            )
        } else {
            t(
                "USB control requires iOS 27 or later",
                "USB 控制需要 iOS 27 或更高版本",
            )
        },
    );
    if let Some(v) = os_version {
        plan.steps
            .push(tf!("This device runs {v}.", "此设备运行的是 {v}。").into());
    }
    if !ipad {
        plan.steps.push(
            t(
                "If your iPhone supports iPhone Mirroring, open it on this Mac.",
                "如果 iPhone 支持“iPhone 镜像”，请在这台 Mac 上打开它。",
            )
            .into(),
        );
        if has_mirroring {
            plan.actions.push(mirroring_button(
                t("Use iPhone Mirroring", "使用“iPhone 镜像”"),
                true,
            ));
        }
    }
    plan
}

/// The setup screen for a `CoreDevice` session `stage`, or `None` once the
/// phone is live (`Ready`).
pub(crate) fn plan_for_coredevice_stage(stage: &CdStage, retrying: bool) -> Option<SetupPlan> {
    let code = stage.setup_code()?;
    let has_mirroring = ios_mirroring::is_installed();
    let mut plan = SetupPlan::new(code, "");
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
                label: t("Show Trust Prompt Again", "重新显示信任提示").into(),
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
                t(
                    "On your iPhone, open Settings > Privacy & Security > Developer Mode.",
                    "前往“设置” > “隐私与安全性” > “开发者模式”。",
                )
                .into(),
                t(
                    "Turn it on, restart, then confirm on your iPhone.",
                    "打开开关并重启，再在 iPhone 上确认。",
                )
                .into(),
            ];
            plan.note = Some(
                t(
                    "If the switch is missing, use the button below.",
                    "如果找不到开关，请点下方按钮。",
                )
                .into(),
            );
            plan.actions.push(SetupButton {
                id: "setup-ios-reveal-devmode",
                label: t(
                    "Show Developer Mode on iPhone",
                    "在 iPhone 上显示开发者模式",
                )
                .into(),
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
                    "Preparing Apple developer support files… {pct}%",
                    "正在准备 Apple 开发者支持文件… {pct}%"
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
            plan.status = Some(status);
            plan.progress = stage.progress();
            if matches!(stage, CdStage::Downloading { .. }) {
                plan.note = Some(
                    t(
                        "Agent Screen downloads only missing or damaged files and checks them before use.",
                        "仅下载缺失或损坏的文件，校验后自动使用。",
                    )
                    .into(),
                );
            }
        }
        CdStage::Failed(failure) => fill_failed(&mut plan, failure, has_mirroring, retrying),
    }
    Some(plan)
}

/// Fill `plan` for a failed `CoreDevice` session.
fn fill_failed(plan: &mut SetupPlan, failure: &CdFailure, has_mirroring: bool, retrying: bool) {
    if !matches!(failure, CdFailure::NoServices { .. }) {
        plan.actions
            .push(retry_button("setup-reconnect", retrying, true));
    }
    plan.detail = Some(failure.summary_en());
    match failure {
        CdFailure::DdiDownload { .. } => {
            plan.title = t("Couldn't download the support files", "无法下载支持文件").into();
            plan.note = Some(
                t(
                    "Check the network or proxy, then try again.",
                    "请检查网络或代理后重试。",
                )
                .into(),
            );
        }
        CdFailure::DdiHashMismatch { .. } => {
            plan.title = t(
                "The downloaded files failed the check",
                "下载的文件未通过校验",
            )
            .into();
            plan.note = Some(t("Agent Screen removed them.", "已移除这些文件。").into());
        }
        CdFailure::TssOffline { .. } => {
            plan.title = t(
                "Couldn't reach Apple to sign the files",
                "无法连接 Apple 完成签名",
            )
            .into();
            plan.note = Some(
                t(
                    "This step needs internet after each iPhone restart.",
                    "iPhone 每次重启后，此步骤需要联网。",
                )
                .into(),
            );
        }
        CdFailure::TssRejected { .. } => {
            plan.title = t(
                "Apple declined to sign for this iPhone",
                "Apple 拒绝为这台 iPhone 签名",
            )
            .into();
            plan.note = Some(
                t(
                    "Update Agent Screen, or use iPhone Mirroring.",
                    "请更新 Agent Screen，或改用“iPhone 镜像”。",
                )
                .into(),
            );
            if has_mirroring {
                plan.actions.push(mirroring_button(
                    t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                    false,
                ));
            }
        }
        CdFailure::DdiCache { .. } => {
            plan.title = t(
                "Can't access support files on this Mac",
                "无法读写这台 Mac 上的支持文件",
            )
            .into();
            plan.note = Some(
                t(
                    "Check disk space and file permissions, then try again.",
                    "请检查磁盘空间和文件权限后重试。",
                )
                .into(),
            );
        }
        CdFailure::DdiInstall { .. } => {
            plan.title = t(
                "iPhone refused the support files",
                "iPhone 拒绝安装支持文件",
            )
            .into();
        }
        CdFailure::XcodeLoop { .. } => {
            plan.title = t(
                "Xcode on this Mac keeps restoring older support files",
                "这台 Mac 上的 Xcode 不断恢复旧版支持文件",
            )
            .into();
            plan.note = Some(
                t(
                    "Quit Xcode or update to Xcode 27, then try again.",
                    "请退出 Xcode 或升级到 Xcode 27 后重试。",
                )
                .into(),
            );
        }
        CdFailure::NoServices { .. } => {
            plan.title = t(
                "This iOS version doesn't offer USB screen control",
                "此 iOS 版本不提供 USB 画面控制",
            )
            .into();
            plan.note = Some(t("Update Agent Screen.", "请更新 Agent Screen。").into());
            if has_mirroring {
                plan.actions.push(mirroring_button(
                    t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                    true,
                ));
            }
        }
        CdFailure::UsbLost { .. } => {
            plan.title = t("Lost the USB connection", "USB 连接已断开").into();
            plan.note = Some(t("Reconnect the cable.", "请重新连接数据线。").into());
        }
    }
}

/// Realistic sample plan for `debugShow phone-setup-<code>`; `None` for an
/// unknown code.
pub(crate) fn preview_plan(code: &str) -> Option<SetupPlan> {
    let failed = |failure: CdFailure| plan_for_coredevice_stage(&CdStage::Failed(failure), false);
    match code {
        "ios-trust" => plan_for_coredevice_stage(&CdStage::TrustNeeded { denied: false }, false),
        "ios-locked" => plan_for_coredevice_stage(&CdStage::Locked, false),
        "ios-devmode" => plan_for_coredevice_stage(&CdStage::DeveloperModeOff, false),
        "ios-ddi" => plan_for_coredevice_stage(&CdStage::Downloading { pct: 42 }, false),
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
        "ios-ddi-cache" => failed(CdFailure::DdiCache {
            detail: "No space left on device".into(),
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
        )),
        _ => None,
    }
}
