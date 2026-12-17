//! Pure rules for `WebDriverAgent` (WDA) signing-identity discovery, bundle ID
//! derivation, `.xctestrun` selection, `devicectl` USB device parsing, and
//! structured `xcodebuild` / `idevice` failure classification. Zero OS calls.

#[cfg(not(test))]
use crate::prelude::*;
mod tunnel;

use alloc::collections::BTreeSet;
use serde_json::Value;
pub use tunnel::{
    MJPEG_PEEK_DIM, MJPEG_VIEWER_DIM, MjpegAction, TunnelRecord, allow_shared_wda_port,
    is_leftover_tunnel, mjpeg_action, mjpeg_max_dim, parse_tunnel_ledger, wda_type_timeout,
};

/// One Apple code-signing identity from `security find-identity -v -p codesigning`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SigningIdentity {
    pub sha1: String,
    pub name: String,
    pub team_id: String,
    pub is_apple_development: bool,
}

/// Parse `security find-identity -v -p codesigning` output for iOS development
/// signing identities (`Apple Development: ... (TEAM)` or legacy
/// `iPhone Developer: ... (TEAM)`), preferring `Apple Development` and
/// deduplicating by team ID.
pub fn parse_signing_identities(output: &str) -> Vec<SigningIdentity> {
    let mut identities = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        let Some(first_quote) = trimmed.find('"') else {
            continue;
        };
        let Some(last_quote) = trimmed.rfind('"') else {
            continue;
        };
        if last_quote <= first_quote {
            continue;
        }
        let name = &trimmed[first_quote + 1..last_quote];
        let is_apple_dev = name.starts_with("Apple Development:");
        let is_iphone_dev = name.starts_with("iPhone Developer:");
        if !is_apple_dev && !is_iphone_dev {
            continue;
        }
        let Some(team_id) = extract_team_id(name) else {
            continue;
        };
        let sha1 = trimmed[..first_quote]
            .split_whitespace()
            .last()
            .unwrap_or("")
            .to_string();
        if sha1.len() != 40 || !sha1.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        identities.push(SigningIdentity {
            sha1,
            name: name.to_string(),
            team_id,
            is_apple_development: is_apple_dev,
        });
    }
    identities.sort_by_key(|id| !id.is_apple_development);
    let mut deduped: Vec<SigningIdentity> = Vec::new();
    for id in identities {
        if !deduped.iter().any(|d| d.team_id == id.team_id) {
            deduped.push(id);
        }
    }
    deduped
}

fn extract_team_id(identity_name: &str) -> Option<String> {
    let open = identity_name.rfind('(')?;
    let close = identity_name.rfind(')')?;
    if close <= open + 1 {
        return None;
    }
    let team = identity_name[open + 1..close].trim();
    if (8..=12).contains(&team.len()) && team.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Some(team.to_string())
    } else {
        None
    }
}

/// Deterministic unique bundle identifier for WDA signed by `team_id`, avoiding
/// bundle-ID collisions with Facebook's default `com.facebook.WebDriverAgentRunner`.
pub fn wda_bundle_id(team_id: &str) -> String {
    let clean: String = team_id
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    if clean.is_empty() {
        "app.agentscreen.WebDriverAgentRunner".to_string()
    } else {
        format!("app.agentscreen.wda.{clean}.WebDriverAgentRunner")
    }
}

/// Pick the best physical-device `WebDriverAgent` `.xctestrun` filename from a
/// directory listing (ignoring `iphonesimulator` builds and unrelated schemes,
/// and preferring the highest versioned `iphoneos` runner).
pub fn select_xctestrun<'a>(filenames: &'a [&'a str]) -> Option<&'a str> {
    let mut candidates: Vec<&str> = filenames
        .iter()
        .copied()
        .filter(|name| {
            let lower = name.to_ascii_lowercase();
            lower.ends_with(".xctestrun")
                && !lower.contains("iphonesimulator")
                && lower.contains("webdriveragent")
        })
        .collect();
    candidates.sort_by(|a, b| {
        xctestrun_sdk_version(a)
            .cmp(&xctestrun_sdk_version(b))
            .then_with(|| a.cmp(b))
    });
    candidates.pop()
}

fn xctestrun_sdk_version(name: &str) -> Vec<u32> {
    let lower = name.to_ascii_lowercase();
    let Some(idx) = lower.find("iphoneos") else {
        return Vec::new();
    };
    let rest = &lower[idx + "iphoneos".len()..];
    let ver_str: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    ver_str
        .split('.')
        .filter(|s| !s.is_empty())
        .filter_map(|part| part.parse::<u32>().ok())
        .collect()
}

/// Structured failure cause parsed from `xcodebuild` / WDA setup output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WdaFailure {
    NoXcode,
    NoSigningTeam,
    Locked,
    UntrustedCert,
    DeveloperModeOff,
    ProfileExpired,
    NoProvisioningProfile,
    DeviceNotPaired,
    DeviceOffline,
    DdiNotMounted,
    DownloadFailed(String),
    CommandFailed(String),
}

impl WdaFailure {
    /// True when Agent Screen should automatically rebuild & re-sign WDA
    /// (for example when a free Apple ID's 7-day provisioning profile expired).
    pub fn should_auto_rebuild(&self) -> bool {
        matches!(self, Self::ProfileExpired)
    }

    pub fn summary_en(&self) -> String {
        match self {
            Self::NoXcode => {
                "Xcode is not installed. Use iPhone Mirroring (no setup), or install Xcode from the App Store for USB control.".into()
            }
            Self::NoSigningTeam => {
                "No Apple Development signing identity found. Open Xcode -> Settings -> Accounts, sign in with your Apple ID, then retry.".into()
            }
            Self::Locked => "Unlock your iPhone and keep the screen awake, then retry.".into(),
            Self::UntrustedCert => {
                "On your iPhone, open Settings -> General -> VPN & Device Management, trust the Developer App certificate, then retry.".into()
            }
            Self::DeveloperModeOff => {
                "On your iPhone, turn on Settings -> Privacy & Security -> Developer Mode, restart the iPhone, then retry.".into()
            }
            Self::ProfileExpired => {
                "The 7-day developer signing profile expired. Re-signing WebDriverAgent...".into()
            }
            Self::NoProvisioningProfile => {
                "Xcode could not create a signing profile automatically. Open Xcode -> Settings -> Accounts to sign in and register this iPhone, then retry.".into()
            }
            Self::DeviceNotPaired => {
                "Unlock your iPhone and tap Trust This Computer, then retry.".into()
            }
            Self::DeviceOffline => {
                "iPhone disconnected during setup. Check the USB cable and retry.".into()
            }
            Self::DdiNotMounted => {
                "Developer Disk Image is not mounted on this iPhone (common after a reboot). Connect to Xcode once, or keep the iPhone unlocked and retry.".into()
            }
            Self::DownloadFailed(detail) => format!("Could not download WebDriverAgent: {detail}"),
            Self::CommandFailed(detail) => format!("WebDriverAgent setup failed: {detail}"),
        }
    }

    pub fn summary_zh(&self) -> String {
        match self {
            Self::NoXcode => {
                "未安装 Xcode。可直接使用“iPhone 镜像”（免配置），或从 App Store 安装 Xcode 以启用 USB 控制。".into()
            }
            Self::NoSigningTeam => {
                "未找到 Apple Development 签名证书。请打开 Xcode -> 设置 -> 账户登录 Apple ID 后重试。".into()
            }
            Self::Locked => "请先解锁 iPhone 并保持亮屏，然后重试。".into(),
            Self::UntrustedCert => {
                "请在 iPhone 上打开“设置 -> 通用 -> VPN 与设备管理”，信任开发者 App 证书后重试。".into()
            }
            Self::DeveloperModeOff => {
                "请在 iPhone 上打开“设置 -> 隐私与安全性 -> 开发者模式”，重启手机后重试。".into()
            }
            Self::ProfileExpired => "7 天免费开发者签名已过期，正在自动重新签名 WebDriverAgent…".into(),
            Self::NoProvisioningProfile => {
                "Xcode 无法自动生成签名描述文件。请打开 Xcode -> 设置 -> 账户登录 Apple ID 并连接此 iPhone 注册后重试。".into()
            }
            Self::DeviceNotPaired => "请解锁 iPhone 并点击“信任此电脑”，然后重试。".into(),
            Self::DeviceOffline => "配置过程中 iPhone 已断开，请检查 USB 数据线后重试。".into(),
            Self::DdiNotMounted => {
                "此 iPhone 尚未挂载 Developer Disk Image（手机重启后常见）。请先连接 Xcode 自动挂载，或保持 iPhone 解锁后重试。".into()
            }
            Self::DownloadFailed(detail) => format!("下载 WebDriverAgent 失败：{detail}"),
            Self::CommandFailed(detail) => format!("WebDriverAgent 启动失败：{detail}"),
        }
    }
}

/// Live progress phase of Agent Screen's built-in WDA runner for one UDID.
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub enum WdaPhase {
    #[default]
    Idle,
    Downloading,
    Building,
    Starting,
    Running,
    Failed(WdaFailure),
}

impl WdaPhase {
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Downloading | Self::Building | Self::Starting)
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Downloading => "downloading",
            Self::Building => "building",
            Self::Starting => "starting",
            Self::Running => "running",
            Self::Failed(_) => "failed",
        }
    }
}

/// Classify raw `xcodebuild` stdout/stderr into a user-actionable [`WdaFailure`].
pub fn classify_xcodebuild_error(output: &str) -> WdaFailure {
    let lower = output.to_ascii_lowercase();
    if lower.contains("not been explicitly trusted")
        || lower.contains("code signature has not been trusted")
        || lower.contains("verify the developer app certificate")
        || lower.contains("untrusted developer")
    {
        return WdaFailure::UntrustedCert;
    }
    if lower.contains("developer mode disabled")
        || lower.contains("enable developer mode")
        || lower.contains("developer mode is not enabled")
    {
        return WdaFailure::DeveloperModeOff;
    }
    if lower.contains("profile has expired")
        || (lower.contains("provisioning profile") && lower.contains("expired"))
        || lower.contains("code signature version is no longer supported")
        || lower.contains("no longer valid")
    {
        return WdaFailure::ProfileExpired;
    }
    if lower.contains("device is locked")
        || lower.contains("device locked")
        || lower.contains("cannot be started while locked")
        || lower.contains("unlock the device")
        || lower.contains("unlock your iphone")
        || lower.contains("passcode protected")
    {
        return WdaFailure::Locked;
    }
    if lower.contains("not paired")
        || lower.contains("trust this computer")
        || lower.contains("invalid hostid")
        || lower.contains("device does not have pairing file")
    {
        return WdaFailure::DeviceNotPaired;
    }
    if lower.contains("image not mounted")
        || lower.contains("service not found")
        || lower.contains("developer disk image")
    {
        return WdaFailure::DdiNotMounted;
    }
    if lower.contains("no accounts with app store connect")
        || lower.contains("no profiles for")
        || lower.contains("failed to create provisioning profile")
        || lower.contains("requires a provisioning profile")
        || lower.contains("signing for \"webdriveragentrunner\" requires a development team")
        || lower.contains("no signing certificate")
    {
        return WdaFailure::NoProvisioningProfile;
    }
    if lower.contains("unable to find a destination matching")
        || lower.contains("device is not connected")
        || lower.contains("no device with udid")
        || lower.contains("device not found")
        || lower.contains("is not connected over usb")
    {
        return WdaFailure::DeviceOffline;
    }
    let last_err = output
        .lines()
        .rev()
        .map(str::trim)
        .find(|line| {
            !line.is_empty()
                && (line.contains("error:")
                    || line.contains("Error:")
                    || line.contains("FAILED")
                    || line.contains("xcodebuild:"))
        })
        .or_else(|| output.lines().rev().map(str::trim).find(|l| !l.is_empty()))
        .unwrap_or("WebDriverAgent exited with an error");
    let clipped: String = last_err.chars().take(180).collect();
    WdaFailure::CommandFailed(clipped)
}

/// Normalize modern 24-hex Apple UDIDs (`0000813000125586187A8D3A`) into the
/// dashed form (`00008130-00125586187A8D3A`) used by `devicectl` and Xcode.
/// Older 40-hex UDIDs and already-dashed strings pass through unchanged.
pub fn normalize_udid(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.len() == 24 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        format!("{}-{}", &trimmed[..8], &trimmed[8..])
    } else {
        trimmed.to_string()
    }
}

/// Pick the best installed `WebDriverAgent` runner bundle ID from a list of
/// `(bundle_id, executable_name)` pairs reported by `installation_proxy`.
///
/// Prefers Agent Screen's own signed bundle (`app.agentscreen.wda.*`), then
/// Appium/Facebook's default (`com.facebook.WebDriverAgentRunner*`), then any
/// other `*WebDriverAgentRunner*` bundle whose executable ends with `-Runner`.
pub fn select_installed_wda_bundle<'a>(apps: &'a [(&'a str, &'a str)]) -> Option<&'a str> {
    let mut candidates: Vec<(u8, &'a str)> = apps
        .iter()
        .filter_map(|&(bundle_id, executable)| {
            if !executable.ends_with("-Runner") {
                return None;
            }
            let lower = bundle_id.to_ascii_lowercase();
            if !lower.contains("webdriveragent") {
                return None;
            }
            let rank = if lower.starts_with("app.agentscreen.wda.") {
                0
            } else if lower.starts_with("com.facebook.webdriveragentrunner") {
                1
            } else {
                2
            };
            Some((rank, bundle_id))
        })
        .collect();
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(b.1)));
    candidates.first().map(|(_, id)| *id)
}

/// One physically wired iPhone/iPad parsed from `xcrun devicectl list devices --json-output`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DevicectlDevice {
    pub udid: String,
    pub name: String,
    pub os_version: Option<String>,
    pub pairing_note: Option<String>,
}

/// Parse `xcrun devicectl list devices --json-output` JSON, accepting ONLY
/// physically wired (`transportType == "wired"`) iPhones and iPads and
/// rejecting stale `localNetwork` or disconnected entries. Unpaired wired
/// devices are flagged with `pairing_note`.
///
/// Returns an `Err` when the JSON is malformed or missing `/result/devices` so
/// callers can log diagnostics rather than silently treating corrupt output as
/// zero attached phones.
pub fn try_parse_devicectl_devices(json_text: &str) -> Result<Vec<DevicectlDevice>, String> {
    let parsed = serde_json::from_str::<Value>(json_text)
        .map_err(|err| format!("invalid devicectl JSON: {err}"))?;
    let devices = parsed
        .pointer("/result/devices")
        .and_then(Value::as_array)
        .ok_or_else(|| "devicectl JSON missing /result/devices array".to_string())?;
    let mut result = Vec::new();
    let mut seen = BTreeSet::new();
    for dev in devices {
        let transport = dev
            .pointer("/connectionProperties/transportType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if transport != "wired" {
            continue;
        }
        let platform = dev
            .pointer("/hardwareProperties/platform")
            .and_then(Value::as_str)
            .unwrap_or("");
        let device_type = dev
            .pointer("/hardwareProperties/deviceType")
            .and_then(Value::as_str)
            .unwrap_or("");
        if platform != "iOS" || !matches!(device_type, "iPhone" | "iPad") {
            continue;
        }
        let Some(raw_udid) = dev
            .pointer("/hardwareProperties/udid")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };
        let udid = normalize_udid(raw_udid);
        if !seen.insert(udid.clone()) {
            continue;
        }
        let pairing = dev
            .pointer("/connectionProperties/pairingState")
            .and_then(Value::as_str)
            .unwrap_or("");
        let pairing_note = if pairing != "paired" {
            Some("Unlock your iPhone and tap Trust This Computer to connect.".to_string())
        } else {
            None
        };
        let name = dev
            .pointer("/deviceProperties/name")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(device_type)
            .to_string();
        let os = if device_type == "iPad" {
            "iPadOS"
        } else {
            "iOS"
        };
        let os_version = dev
            .pointer("/deviceProperties/osVersionNumber")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(|v| format!("{os} {v}"));
        result.push(DevicectlDevice {
            udid,
            name,
            os_version,
            pairing_note,
        });
    }
    Ok(result)
}

/// Convenience wrapper around [`try_parse_devicectl_devices`] returning an empty
/// list on malformed input.
pub fn parse_devicectl_devices(json_text: &str) -> Vec<DevicectlDevice> {
    try_parse_devicectl_devices(json_text).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_24_hex_udid_and_preserves_dashed_and_40_hex() {
        assert_eq!(
            normalize_udid("0000813000125586187A8D3A"),
            "00008130-00125586187A8D3A"
        );
        assert_eq!(
            normalize_udid("00008130-00125586187A8D3A"),
            "00008130-00125586187A8D3A"
        );
        assert_eq!(
            normalize_udid("0123456789abcdef0123456789abcdef01234567"),
            "0123456789abcdef0123456789abcdef01234567"
        );
    }

    #[test]
    fn selects_best_installed_wda_runner_bundle() {
        let apps = [
            ("com.example.App", "App"),
            (
                "com.custom.WebDriverAgentRunner.xctrunner",
                "WebDriverAgentRunner-Runner",
            ),
            (
                "com.facebook.WebDriverAgentRunner.xctrunner",
                "WebDriverAgentRunner-Runner",
            ),
            (
                "app.agentscreen.wda.team123.WebDriverAgentRunner.xctrunner",
                "WebDriverAgentRunner-Runner",
            ),
        ];
        assert_eq!(
            select_installed_wda_bundle(&apps),
            Some("app.agentscreen.wda.team123.WebDriverAgentRunner.xctrunner")
        );
        assert_eq!(
            select_installed_wda_bundle(&apps[..3]),
            Some("com.facebook.WebDriverAgentRunner.xctrunner")
        );
        assert_eq!(select_installed_wda_bundle(&apps[..1]), None);
    }

    #[test]
    fn parses_and_prioritizes_apple_development_identities() {
        let out = r#"
  1) AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA "Developer ID Application: Example Co (DEVID12345)"
  2) BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBB "iPhone Developer: User (59AW6PWR73)"
  3) CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC "Apple Development: user@example.com (59AW6PWR73)"
  4) DDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDDD "Apple Development: second@example.com (SECOND9999)"
     4 valid identities found
"#;
        let ids = parse_signing_identities(out);
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].team_id, "59AW6PWR73");
        assert!(ids[0].is_apple_development);
        assert_eq!(ids[0].sha1, "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC");
        assert_eq!(ids[1].team_id, "SECOND9999");
    }

    #[test]
    fn bundle_id_scopes_to_team() {
        assert_eq!(
            wda_bundle_id("59AW6PWR73"),
            "app.agentscreen.wda.59aw6pwr73.WebDriverAgentRunner"
        );
    }

    #[test]
    fn selects_iphoneos_xctestrun_and_skips_simulator() {
        let files = [
            "WebDriverAgentRunner_iphonesimulator26.5-arm64.xctestrun",
            "WebDriverAgentRunner_iphoneos18.4-arm64.xctestrun",
            "WebDriverAgentRunner_iphoneos26.5-arm64.xctestrun",
        ];
        assert_eq!(
            select_xctestrun(&files),
            Some("WebDriverAgentRunner_iphoneos26.5-arm64.xctestrun")
        );
    }

    #[test]
    fn classifies_common_xcodebuild_failures() {
        assert_eq!(
            classify_xcodebuild_error(
                "The application could not be verified because the developer certificate has not been explicitly trusted."
            ),
            WdaFailure::UntrustedCert
        );
        assert_eq!(
            classify_xcodebuild_error("Failed: Developer Mode disabled on device"),
            WdaFailure::DeveloperModeOff
        );
        assert_eq!(
            classify_xcodebuild_error("Provisioning profile has expired and is no longer valid"),
            WdaFailure::ProfileExpired
        );
        assert!(WdaFailure::ProfileExpired.should_auto_rebuild());
        assert_eq!(
            classify_xcodebuild_error("Unable to launch because device is locked"),
            WdaFailure::Locked
        );
        assert_eq!(
            classify_xcodebuild_error(
                "error: Signing for \"WebDriverAgentRunner\" requires a development team."
            ),
            WdaFailure::NoProvisioningProfile
        );
    }

    #[test]
    fn selects_xctestrun_by_numeric_sdk_version() {
        let files_18 = [
            "WebDriverAgentRunner_iphoneos18.4-arm64.xctestrun",
            "WebDriverAgentRunner_iphoneos18.10-arm64.xctestrun",
        ];
        assert_eq!(
            select_xctestrun(&files_18),
            Some("WebDriverAgentRunner_iphoneos18.10-arm64.xctestrun")
        );

        let files_major = [
            "WebDriverAgentRunner_iphoneos9.0-arm64.xctestrun",
            "WebDriverAgentRunner_iphoneos26.5-arm64.xctestrun",
        ];
        assert_eq!(
            select_xctestrun(&files_major),
            Some("WebDriverAgentRunner_iphoneos26.5-arm64.xctestrun")
        );
    }

    #[test]
    fn classifies_idevice_error_messages() {
        assert_eq!(
            classify_xcodebuild_error("idevice XCTest launch failed: device locked"),
            WdaFailure::Locked
        );
        assert_eq!(
            classify_xcodebuild_error(
                "installation_proxy failed: device does not have pairing file"
            ),
            WdaFailure::DeviceNotPaired
        );
        assert_eq!(
            classify_xcodebuild_error("idevice XCTest launch failed: image not mounted"),
            WdaFailure::DdiNotMounted
        );
        assert_eq!(
            classify_xcodebuild_error("idevice XCTest launch failed: service not found"),
            WdaFailure::DdiNotMounted
        );
    }

    #[test]
    fn parse_devicectl_accepts_only_wired_devices_and_flags_unpaired() {
        let payload = r#"{
            "result": {
                "devices": [
                    {
                        "connectionProperties": {
                            "transportType": "localNetwork",
                            "pairingState": "paired",
                            "tunnelState": "disconnected"
                        },
                        "hardwareProperties": {
                            "platform": "iOS",
                            "deviceType": "iPhone",
                            "udid": "00008130-AAAA000000000001"
                        },
                        "deviceProperties": {
                            "name": "Ghost Wi-Fi iPhone",
                            "osVersionNumber": "18.3"
                        }
                    },
                    {
                        "connectionProperties": {
                            "transportType": "localNetwork",
                            "pairingState": "paired",
                            "tunnelState": "connected"
                        },
                        "hardwareProperties": {
                            "platform": "iOS",
                            "deviceType": "iPhone",
                            "udid": "00008130-AAAA000000000002"
                        },
                        "deviceProperties": {
                            "name": "Connected Wi-Fi iPhone",
                            "osVersionNumber": "18.3"
                        }
                    },
                    {
                        "connectionProperties": {
                            "pairingState": "paired",
                            "tunnelState": "disconnected"
                        },
                        "hardwareProperties": {
                            "platform": "iOS",
                            "deviceType": "iPhone",
                            "udid": "00008130-AAAA000000000003"
                        },
                        "deviceProperties": {
                            "name": "Disconnected Historic iPhone"
                        }
                    },
                    {
                        "connectionProperties": {
                            "transportType": "wired",
                            "pairingState": "paired",
                            "tunnelState": "connected"
                        },
                        "hardwareProperties": {
                            "platform": "iOS",
                            "deviceType": "iPhone",
                            "udid": "0000813000125586187A8D3A"
                        },
                        "deviceProperties": {
                            "name": "USB iPhone",
                            "osVersionNumber": "18.4"
                        }
                    },
                    {
                        "connectionProperties": {
                            "transportType": "wired",
                            "pairingState": "unpaired",
                            "tunnelState": "unavailable"
                        },
                        "hardwareProperties": {
                            "platform": "iOS",
                            "deviceType": "iPad",
                            "udid": "00008130-BBBB000000000004"
                        },
                        "deviceProperties": {
                            "name": "Untrusted iPad",
                            "osVersionNumber": "18.2"
                        }
                    },
                    {
                        "connectionProperties": {
                            "transportType": "wired",
                            "pairingState": "paired",
                            "tunnelState": "connected"
                        },
                        "hardwareProperties": {
                            "platform": "watchOS",
                            "deviceType": "appleWatch",
                            "udid": "00008130-CCCC000000000005"
                        },
                        "deviceProperties": {
                            "name": "Apple Watch"
                        }
                    }
                ]
            }
        }"#;
        let parsed = parse_devicectl_devices(payload);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].udid, "00008130-00125586187A8D3A");
        assert_eq!(parsed[0].name, "USB iPhone");
        assert_eq!(parsed[0].os_version.as_deref(), Some("iOS 18.4"));
        assert_eq!(parsed[0].pairing_note, None);

        assert_eq!(parsed[1].udid, "00008130-BBBB000000000004");
        assert_eq!(parsed[1].name, "Untrusted iPad");
        assert_eq!(parsed[1].os_version.as_deref(), Some("iPadOS 18.2"));
        assert!(parsed[1].pairing_note.is_some());
    }

    #[test]
    fn try_parse_devicectl_reports_malformed_json_and_missing_devices_array() {
        let bad_json = try_parse_devicectl_devices("{not-json").unwrap_err();
        assert!(bad_json.contains("invalid devicectl JSON"), "{bad_json}");

        let missing = try_parse_devicectl_devices(r#"{"result":{}}"#).unwrap_err();
        assert!(missing.contains("/result/devices"), "{missing}");
    }

    #[test]
    fn select_xctestrun_rejects_unrelated_schemes_and_classifies_unlock_prompt() {
        let unrelated = ["SomeOtherApp_iphoneos18.4-arm64.xctestrun"];
        assert_eq!(select_xctestrun(&unrelated), None);
        assert_eq!(
            classify_xcodebuild_error(
                "installation_proxy failed (Unlock your iPhone to connect over USB.): locked"
            ),
            WdaFailure::Locked
        );
    }
}
