//! Setup plans for the iOS 27 `CoreDevice` route.

use super::{
    SetupAction, SetupButton, SetupPlan, SetupTone, mirroring_button, non_empty, try_again_button,
};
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
pub(crate) fn plan_for_coredevice_stage(
    stage: &CdStage,
    is_first_download: bool,
    retrying: bool,
) -> Option<SetupPlan> {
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
        CdStage::Failed(failure) => fill_failed(&mut plan, failure, has_mirroring, retrying),
    }
    Some(plan)
}

/// Fill `plan` for a failed `CoreDevice` session.
fn fill_failed(plan: &mut SetupPlan, failure: &CdFailure, has_mirroring: bool, retrying: bool) {
    if !matches!(failure, CdFailure::NoServices { .. }) {
        plan.actions.push(try_again_button(retrying));
    }
    match failure {
        CdFailure::DdiDownload { hosts, detail } => {
            plan.title = t("Couldn't download the support files", "无法下载支持文件").into();
            plan.detail = download_detail(hosts, detail).map(|text| (text, SetupTone::Warning));
            plan.note = Some(
                t(
                    "Check the network or proxy, then try again.",
                    "请检查网络或代理后重试。",
                )
                .into(),
            );
        }
        CdFailure::DdiHashMismatch { file, detail } => {
            plan.title = t(
                "The downloaded files failed the check",
                "下载的文件未通过校验",
            )
            .into();
            plan.detail = Some((format!("{file}: {detail}"), SetupTone::Warning));
            plan.note = Some(t("Agent Screen removed them.", "已移除这些文件。").into());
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
        }
    }
}

/// The hosts tried, then the error, for a failed support-file download.
fn download_detail(hosts: &[String], detail: &str) -> Option<String> {
    let mut text = hosts.join(", ");
    if let Some(detail) = non_empty(detail) {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&detail);
    }
    non_empty(&text)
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
        )),
        _ => None,
    }
}
