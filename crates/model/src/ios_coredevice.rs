//! Pure domain rules for iOS 27+ CoreDevice control: DDI pin table and version
//! ordering, DDI acquisition decision tree, remount loop guard, session stage
//! machine, HID coordinate transforms, and macOS `scutil --proxy` parsing.
//! Nothing here touches the OS.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::time::Duration;

// MARK: - Pinned Xcode 27 Cryptex1 DDI table (Fable §2c)

/// Public mirror repository holding Apple's Xcode 27 Cryptex1 DeveloperDiskImage.
pub const DDI_REPO: &str = "doronz88/DeveloperDiskImage";
/// Exact pinned commit verified against iOS 27.2 hardware (PR #36).
pub const DDI_COMMIT: &str = "a1020f81b6429f5ce40408cbe21c690512b613b5";
/// Directory inside `DDI_REPO` containing the flat Cryptex1 DDI files.
pub const DDI_REMOTE_DIR: &str = "PersonalizedImages/Xcode_iOS_DDI_Cryptex";
/// Apple build identifier for the pinned DDI.
pub const DDI_BUILD: &str = "27B52";
/// `InstalledCryptex.version` (`CFBundleVersion`) reported by `cryptexd` for `27B52`.
pub const DDI_CRYPTEX_VERSION: &str = "27.2.52.0";
/// `InstalledCryptex.identifier` reported by `cryptexd` for the mounted DDI.
pub const DDI_CRYPTEX_IDENTIFIER: &str = "com.apple.MobileAsset.DDI";
/// Combined byte size of all five pinned files.
pub const DDI_TOTAL_BYTES: u64 = 18_045_645;
/// Idle timeout before releasing the displayservice + HID lease when no Viewer/Peek holds it.
pub const LEASE_IDLE_TIMEOUT: Duration = Duration::from_secs(15);
/// Default sliding window for [`RemountGuard`]: 10 minutes.
pub const REMOUNT_GUARD_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Default allowed replacements inside [`REMOUNT_GUARD_WINDOW`] before flagging an Xcode loop.
pub const REMOUNT_GUARD_MAX_REPLACEMENTS: usize = 1;

/// RSD services that must be advertised after the `27B52` DDI mounts.
pub const REQUIRED_RSD_SERVICES: [&str; 3] = [
    "com.apple.coredevice.displayservice",
    "com.apple.coredevice.hid.universalhidservice",
    "com.apple.coredevice.hid.indigo",
];

/// Minimum Apple build version required for CoreDevice display & HID services.
pub const MIN_DDI_BUILD: BuildVersion = BuildVersion {
    major: 27,
    train: 'B',
    minor: 52,
    suffix: None,
};

/// Minimum `cryptexd` version (`CFBundleVersion`) required for CoreDevice display & HID services.
pub const MIN_DDI_CRYPTEX_VERSION: CryptexVersion = CryptexVersion {
    parts: [27, 2, 52, 0],
};

/// One file in the pinned `27B52` Cryptex1 DDI set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedDdiFile {
    pub name: &'static str,
    pub bytes: u64,
    pub sha384: &'static str,
}

/// Exact five-file SHA-384 pin table for `doronz88/DeveloperDiskImage` commit `a1020f81`.
pub const DDI_27B52_FILES: [PinnedDdiFile; 5] = [
    PinnedDdiFile {
        name: "BuildManifest.plist",
        bytes: 804_097,
        sha384: "565df5c2308871121c634151194c626c13c148ee0d6b2f83795386eaabc3c8efb1079e5ed636470a6fa70e605c293f18",
    },
    PinnedDdiFile {
        name: "Image.dmg",
        bytes: 17_239_040,
        sha384: "bfc0f37b6aced0dac290b870c7813eb4b2656acaa3e69238ab6af24caeb52581190dd3011f622f61a8f06a31d8ad04a7",
    },
    PinnedDdiFile {
        name: "Image.dmg.cryptex_info",
        bytes: 428,
        sha384: "852a4cf24b6d4b4bf942c31da88bca938f6e5f8b4f661096b80b4411944fa53485f3b2a1ce0f160348bbfa91d9d43b36",
    },
    PinnedDdiFile {
        name: "Image.dmg.root_hash",
        bytes: 229,
        sha384: "326e563a2afb2cdb5365f77dc6834b82bcb3982809e8dda2df1416c8887dad295a42d22e28cfbe3703609556ca361b5c",
    },
    PinnedDdiFile {
        name: "Image.dmg.trustcache",
        bytes: 1_851,
        sha384: "b6a8bbadbd2f90a09215fe6ce61e7ae37eaa4c1914098120ae714bff4095e4a9837c768c925959fbfdb82adc81c000d1",
    },
];

/// Primary and fallback mirror URLs for a pinned DDI file, paired with their host labels.
pub fn ddi_download_urls(file: &str) -> [(&'static str, String); 2] {
    [
        (
            "raw.githubusercontent.com",
            format!(
                "https://raw.githubusercontent.com/{DDI_REPO}/{DDI_COMMIT}/{DDI_REMOTE_DIR}/{file}"
            ),
        ),
        (
            "cdn.jsdelivr.net",
            format!("https://cdn.jsdelivr.net/gh/{DDI_REPO}@{DDI_COMMIT}/{DDI_REMOTE_DIR}/{file}"),
        ),
    ]
}

// MARK: - Version parsing and ordering

/// Apple build version such as `27B52` or `17F113` (optional trailing lowercase seed letter).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BuildVersion {
    pub major: u32,
    pub train: char,
    pub minor: u32,
    pub suffix: Option<char>,
}

impl BuildVersion {
    /// Parse an Apple build string like `"27B52"`, `"17F113"`, or `"27B52a"`.
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        let bytes = s.as_bytes();
        let mut i = 0;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == 0 || i >= bytes.len() {
            return None;
        }
        let major: u32 = s[..i].parse().ok()?;
        let train_byte = bytes[i];
        if !train_byte.is_ascii_uppercase() {
            return None;
        }
        let train = train_byte as char;
        i += 1;
        let minor_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == minor_start {
            return None;
        }
        let minor: u32 = s[minor_start..i].parse().ok()?;
        let suffix = match bytes.len() - i {
            0 => None,
            1 if bytes[i].is_ascii_lowercase() => Some(bytes[i] as char),
            _ => return None,
        };
        Some(Self {
            major,
            train,
            minor,
            suffix,
        })
    }

    pub const fn is_at_least_min_ddi(self) -> bool {
        if self.major != MIN_DDI_BUILD.major {
            return self.major > MIN_DDI_BUILD.major;
        }
        if self.train != MIN_DDI_BUILD.train {
            return self.train > MIN_DDI_BUILD.train;
        }
        if self.minor != MIN_DDI_BUILD.minor {
            return self.minor > MIN_DDI_BUILD.minor;
        }
        true
    }
}

impl fmt::Display for BuildVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}{}", self.major, self.train, self.minor)?;
        if let Some(ch) = self.suffix {
            write!(f, "{ch}")?;
        }
        Ok(())
    }
}

/// Dotted numeric cryptex version reported by `cryptexd`, such as `"27.2.52.0"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct CryptexVersion {
    pub parts: [u32; 4],
}

impl CryptexVersion {
    /// Parse a dotted numeric version with 2 to 4 components (missing trailing components default to 0).
    pub fn parse(raw: &str) -> Option<Self> {
        let s = raw.trim();
        if s.is_empty() {
            return None;
        }
        let mut parts = [0u32; 4];
        let mut count = 0usize;
        for seg in s.split('.') {
            if count >= 4 || seg.is_empty() || !seg.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            parts[count] = seg.parse().ok()?;
            count += 1;
        }
        if count < 2 {
            return None;
        }
        Some(Self { parts })
    }

    pub fn is_at_least_min_ddi(self) -> bool {
        self >= MIN_DDI_CRYPTEX_VERSION
    }
}

impl fmt::Display for CryptexVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}.{}.{}.{}",
            self.parts[0], self.parts[1], self.parts[2], self.parts[3]
        )
    }
}

/// Whether an `InstalledCryptex.version` string satisfies the `27.2.52.0` / `27B52` floor.
pub fn is_ddi_version_acceptable(version: &str) -> bool {
    if let Some(cv) = CryptexVersion::parse(version) {
        return cv.is_at_least_min_ddi();
    }
    if let Some(bv) = BuildVersion::parse(version) {
        return bv.is_at_least_min_ddi();
    }
    false
}

/// Whether a Lockdown `ProductVersion` (e.g. `"27.2"`, `"27.0.1"`, `"iOS 27.2"`, `"iPadOS 27.0"`)
/// is iOS/iPadOS 27 or later and therefore fixed to the CoreDevice route.
pub fn is_ios_27_or_later(product_version: &str) -> bool {
    let trimmed = product_version.trim();
    let stripped = trimmed
        .strip_prefix("iPadOS")
        .or_else(|| trimmed.strip_prefix("ipados"))
        .or_else(|| trimmed.strip_prefix("iOS"))
        .or_else(|| trimmed.strip_prefix("ios"))
        .unwrap_or(trimmed)
        .trim();
    let first = stripped.split('.').next().unwrap_or("");
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    first.parse::<u32>().is_ok_and(|major| major >= 27)
}

// MARK: - DDI acquisition decision tree

/// Where the DDI assets come from, ordered strictly by Fable §2c priority.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DdiSource {
    /// Explicit `AGENTSCREEN_DDI_DIR` override; never downloads.
    EnvOverride,
    /// Local Xcode 27+ DDI at `/Library/Developer/DeveloperDiskImages/iOS_DDI/Restore`.
    LocalXcode { build: BuildVersion },
    /// Verified on-disk cache (`~/Library/Application Support/Agent Screen/ddi/27B52/`
    /// or `AGENTSCREEN_DDI_CACHE` on `e2e`). Re-hashed before mount.
    Cache,
    /// Download from `raw.githubusercontent.com` with `cdn.jsdelivr.net` fallback.
    Download,
}

impl DdiSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::EnvOverride => "env_override",
            Self::LocalXcode { .. } => "local_xcode",
            Self::Cache => "cache",
            Self::Download => "download",
        }
    }
}

/// Availability facts collected off-device before deciding which DDI source to use.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DdiAvailability {
    /// `AGENTSCREEN_DDI_DIR` is set and points to a directory.
    pub env_override: bool,
    /// Parsed `ProductBuildVersion` of local Xcode's `iOS_DDI/version.plist`, if present
    /// and not suppressed by `AGENTSCREEN_NO_XCODE=1` on `e2e`.
    pub local_xcode_build: Option<BuildVersion>,
    /// Cache directory exists on disk (still re-hashed before mounting).
    pub cache_present: bool,
}

/// What DDI is currently mounted on the iPhone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstalledDdi {
    /// Nothing mounted in either `cryptexd` or legacy `mobile_image_mounter`.
    None,
    /// Mounted via `cryptexd` (`com.apple.MobileAsset.DDI`).
    Cryptex { identifier: String, version: String },
    /// Mounted via legacy `mobile_image_mounter` at `/System/Developer` (Xcode 26.6 `17F113`).
    LegacyImageMounter { label: Option<String> },
}

/// Pure action selected by [`decide_ddi`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DdiStep {
    /// Acceptable DDI (`>= 27.2.52.0` / `>= 27B52`) is already mounted; skip acquisition & install.
    AlreadyMounted { version: String },
    /// Uninstall an older cryptex DDI via `cryptexd`, then acquire and install.
    ReplaceCryptex {
        identifier: String,
        old_version: String,
        source: DdiSource,
    },
    /// Unmount a legacy `/System/Developer` image via `mobile_image_mounter`, then acquire and install.
    ReplaceLegacy {
        old_label: Option<String>,
        source: DdiSource,
    },
    /// No DDI is currently mounted; acquire and install directly.
    Install { source: DdiSource },
}

/// Select the highest-priority DDI source per Fable §2c:
/// 1. `AGENTSCREEN_DDI_DIR`
/// 2. Local Xcode DDI when its build is `27B52` or newer
/// 3. Pinned on-disk cache
/// 4. Mirror download
pub fn choose_ddi_source(avail: &DdiAvailability) -> DdiSource {
    if avail.env_override {
        return DdiSource::EnvOverride;
    }
    if let Some(build) = avail.local_xcode_build
        && build.is_at_least_min_ddi()
    {
        return DdiSource::LocalXcode { build };
    }
    if avail.cache_present {
        return DdiSource::Cache;
    }
    DdiSource::Download
}

/// Decide the DDI step from what is currently mounted on the phone and what is available locally.
pub fn decide_ddi(installed: &InstalledDdi, avail: &DdiAvailability) -> DdiStep {
    if let InstalledDdi::Cryptex { version, .. } = installed
        && is_ddi_version_acceptable(version)
    {
        return DdiStep::AlreadyMounted {
            version: version.clone(),
        };
    }
    let source = choose_ddi_source(avail);
    match installed {
        InstalledDdi::None => DdiStep::Install { source },
        InstalledDdi::Cryptex {
            identifier,
            version,
        } => DdiStep::ReplaceCryptex {
            identifier: identifier.clone(),
            old_version: version.clone(),
            source,
        },
        InstalledDdi::LegacyImageMounter { label } => DdiStep::ReplaceLegacy {
            old_label: label.clone(),
            source,
        },
    }
}

/// Return any required CoreDevice RSD service names absent from `present`.
pub fn missing_required_services<'a>(
    present: impl IntoIterator<Item = &'a str>,
) -> Vec<&'static str> {
    let mut found = [false; REQUIRED_RSD_SERVICES.len()];
    for name in present {
        for (idx, &req) in REQUIRED_RSD_SERVICES.iter().enumerate() {
            if name == req {
                found[idx] = true;
            }
        }
    }
    REQUIRED_RSD_SERVICES
        .iter()
        .enumerate()
        .filter_map(|(idx, &req)| (!found[idx]).then_some(req))
        .collect()
}

// MARK: - Remount loop guard (Fable §2c + Lane B3)

/// Verdict from [`RemountGuard::try_replace`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemountVerdict {
    /// Replacement is permitted (and recorded in the sliding window).
    Allowed,
    /// An older DDI returned too soon after a previous replacement for this UDID
    /// (typically Xcode 26 on this Mac restoring `17F113`); stop with `XcodeLoop`.
    XcodeLoop,
}

/// Per-UDID sliding-window guard that detects an older DDI repeatedly returning
/// after Agent Screen replaces it.
///
/// With the default limits (`max_replacements = 1`, `window = 10 min`), the
/// first replacement inside 10 minutes is allowed; a second replacement attempt
/// for the same UDID inside 10 minutes returns [`RemountVerdict::XcodeLoop`]
/// so Agent Screen never fights Xcode in a remount loop (Fable §2c, Lane B3).
#[derive(Clone, Debug)]
pub struct RemountGuard {
    window: Duration,
    max_replacements: usize,
    history: BTreeMap<String, VecDeque<Duration>>,
}

impl Default for RemountGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl RemountGuard {
    pub fn new() -> Self {
        Self::with_limits(REMOUNT_GUARD_WINDOW, REMOUNT_GUARD_MAX_REPLACEMENTS)
    }

    pub fn with_limits(window: Duration, max_replacements: usize) -> Self {
        Self {
            window,
            max_replacements,
            history: BTreeMap::new(),
        }
    }

    /// Check whether replacing an older DDI on `udid` at monotonic time `now` is allowed.
    /// Records the attempt when allowed; does not record when rejected.
    pub fn try_replace(&mut self, udid: &str, now: Duration) -> RemountVerdict {
        let entries = self.history.entry(udid.to_string()).or_default();
        while let Some(&oldest) = entries.front() {
            if now.saturating_sub(oldest) >= self.window {
                entries.pop_front();
            } else {
                break;
            }
        }
        if entries.len() >= self.max_replacements {
            return RemountVerdict::XcodeLoop;
        }
        entries.push_back(now);
        RemountVerdict::Allowed
    }

    /// Clear history for `udid` (for example after explicit user retry or disconnect reset).
    pub fn clear(&mut self, udid: &str) {
        self.history.remove(udid);
    }

    /// Count of replacements currently inside the sliding window for `udid`.
    pub fn recent_count(&self, udid: &str, now: Duration) -> usize {
        self.history
            .get(udid)
            .map(|q| {
                q.iter()
                    .filter(|&&ts| now.saturating_sub(ts) < self.window)
                    .count()
            })
            .unwrap_or(0)
    }
}

// MARK: - CoreDevice session stage and failure model (Fable §1a)

/// Named failures that each map to a dedicated setup screen in Fable §1a.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdFailure {
    /// Download failed across all mirror hosts (`ios-ddi-download`).
    DdiDownload { hosts: Vec<String>, detail: String },
    /// Downloaded or cached DDI failed size or SHA-384 verification (`ios-ddi-hash`).
    DdiHashMismatch { file: String, detail: String },
    /// Apple TSS (`gs.apple.com`) could not be reached (`ios-ddi-tss-offline`).
    TssOffline { detail: String },
    /// Apple TSS returned a non-success status (`ios-ddi-tss-rejected`).
    TssRejected { status: String, message: String },
    /// `cryptexd` refused installation (`ios-ddi-install`).
    DdiInstall { routine: String, detail: String },
    /// Xcode on this Mac restored an older DDI inside the guard window (`ios-ddi-xcode-loop`).
    XcodeLoop { old_build: String },
    /// Required CoreDevice RSD services stayed absent after a successful mount (`ios-no-services`).
    NoServices {
        ios_build: String,
        ddi_build: String,
        missing: Vec<String>,
    },
    /// USB link or usbmuxd device dropped (`ios-usb-lost`).
    UsbLost { detail: String },
}

impl CdFailure {
    /// Setup screen code from Fable §1a (also the `debugShow phone-setup-<code>` suffix).
    pub fn setup_code(&self) -> &'static str {
        match self {
            Self::DdiDownload { .. } => "ios-ddi-download",
            Self::DdiHashMismatch { .. } => "ios-ddi-hash",
            Self::TssOffline { .. } => "ios-ddi-tss-offline",
            Self::TssRejected { .. } => "ios-ddi-tss-rejected",
            Self::DdiInstall { .. } => "ios-ddi-install",
            Self::XcodeLoop { .. } => "ios-ddi-xcode-loop",
            Self::NoServices { .. } => "ios-no-services",
            Self::UsbLost { .. } => "ios-usb-lost",
        }
    }

    /// English one-line diagnostic summary for logs, agent errors, and `debugPhones`.
    pub fn summary_en(&self) -> String {
        match self {
            Self::DdiDownload { hosts, detail } => {
                format!(
                    "couldn't download DDI from [{}]: {detail}",
                    hosts.join(", ")
                )
            }
            Self::DdiHashMismatch { file, detail } => {
                format!("DDI verification failed for {file}: {detail}")
            }
            Self::TssOffline { detail } => {
                format!("couldn't reach Apple TSS to sign DDI: {detail}")
            }
            Self::TssRejected { status, message } => {
                format!("Apple TSS declined to sign DDI (status={status}): {message}")
            }
            Self::DdiInstall { routine, detail } => {
                format!("cryptexd routine `{routine}` refused DDI: {detail}")
            }
            Self::XcodeLoop { old_build } => {
                format!("older DDI ({old_build}) keeps returning; quit Xcode or update to Xcode 27")
            }
            Self::NoServices {
                ios_build,
                ddi_build,
                missing,
            } => format!(
                "CoreDevice services missing after mount (iOS {ios_build}, DDI {ddi_build}): {}",
                missing.join(", ")
            ),
            Self::UsbLost { detail } => format!("USB connection lost: {detail}"),
        }
    }
}

/// Active DDI preparation substage reported while preparing a session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DdiProgress {
    Checking,
    Downloading { pct: u8 },
    ReplacingOld { old_build: String },
    Signing,
    Installing,
    Starting,
}

/// User-visible and state-machine stage of an iOS 27+ CoreDevice session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CdStage {
    TrustNeeded { denied: bool },
    Locked,
    DeveloperModeOff,
    Checking,
    Downloading { pct: u8 },
    ReplacingOldDdi { old_build: String },
    Signing,
    Installing,
    Starting,
    Ready,
    Failed(CdFailure),
}

impl CdStage {
    /// Setup screen code for this stage, or `None` when the phone is live (`Ready`).
    pub fn setup_code(&self) -> Option<&'static str> {
        match self {
            Self::TrustNeeded { .. } => Some("ios-trust"),
            Self::Locked => Some("ios-locked"),
            Self::DeveloperModeOff => Some("ios-devmode"),
            Self::Checking
            | Self::Downloading { .. }
            | Self::ReplacingOldDdi { .. }
            | Self::Signing
            | Self::Installing
            | Self::Starting => Some("ios-ddi"),
            Self::Ready => None,
            Self::Failed(failure) => Some(failure.setup_code()),
        }
    }

    /// Short machine-readable stage tag for `debugPhones` and `debugIosCd`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::TrustNeeded { .. } => "trust",
            Self::Locked => "locked",
            Self::DeveloperModeOff => "devmode",
            Self::Checking => "checking",
            Self::Downloading { .. } => "downloading",
            Self::ReplacingOldDdi { .. } => "replacing",
            Self::Signing => "signing",
            Self::Installing => "installing",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Failed(_) => "failed",
        }
    }

    /// Normalized progress `[0.0, 1.0]` during `ios-ddi` preparation, `None` otherwise.
    pub fn progress(&self) -> Option<f32> {
        match self {
            Self::Checking => Some(0.10),
            Self::Downloading { pct } => Some(0.15 + 0.40 * ((*pct).min(100) as f32 / 100.0)),
            Self::ReplacingOldDdi { .. } => Some(0.60),
            Self::Signing => Some(0.72),
            Self::Installing => Some(0.84),
            Self::Starting => Some(0.95),
            _ => None,
        }
    }
}

/// Snapshot of pure facts fed into [`next_stage`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CdFacts {
    pub usb_connected: bool,
    pub paired: bool,
    pub trust_denied: bool,
    pub locked: bool,
    /// `None` = not checked yet, `Some(true)` = enabled, `Some(false)` = disabled.
    pub developer_mode: Option<bool>,
    /// True once an acceptable DDI (`>= 27.2.52.0` / `>= 27B52`) is mounted.
    pub ddi_mounted: bool,
    /// In-flight preparation substage, when known.
    pub ddi_progress: Option<DdiProgress>,
    /// True once `displayservice`, `universalhidservice`, and `hid.indigo` are present in RSD.
    pub services_present: bool,
    /// True once the first video frame decoded and HID settled.
    pub stream_ready: bool,
    /// Last unrecovered failure.
    pub failure: Option<CdFailure>,
}

/// Pure transition rule deciding which [`CdStage`] applies for `facts`.
pub fn next_stage(facts: &CdFacts) -> CdStage {
    if !facts.usb_connected {
        return CdStage::Failed(CdFailure::UsbLost {
            detail: "USB iPhone disconnected".into(),
        });
    }
    if facts.locked {
        return CdStage::Locked;
    }
    if !facts.paired {
        return CdStage::TrustNeeded {
            denied: facts.trust_denied,
        };
    }
    if let Some(failure) = &facts.failure {
        return CdStage::Failed(failure.clone());
    }
    if facts.developer_mode == Some(false) {
        return CdStage::DeveloperModeOff;
    }
    if facts.ddi_mounted && facts.services_present && facts.stream_ready {
        return CdStage::Ready;
    }
    if let Some(progress) = &facts.ddi_progress {
        return match progress {
            DdiProgress::Checking => CdStage::Checking,
            DdiProgress::Downloading { pct } => CdStage::Downloading {
                pct: (*pct).min(100),
            },
            DdiProgress::ReplacingOld { old_build } => CdStage::ReplacingOldDdi {
                old_build: old_build.clone(),
            },
            DdiProgress::Signing => CdStage::Signing,
            DdiProgress::Installing => CdStage::Installing,
            DdiProgress::Starting => CdStage::Starting,
        };
    }
    if facts.ddi_mounted && facts.services_present {
        return CdStage::Starting;
    }
    CdStage::Checking
}

// MARK: - HID coordinate mapping

/// Display orientation for mapping screenshot pixel coordinates into touchscreen HID space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScreenOrientation {
    #[default]
    Portrait,
    LandscapeLeft,
    LandscapeRight,
    PortraitUpsideDown,
}

/// Map a screen coordinate `pt = (x, y)` in screenshot pixels of a `size = (w, h)` frame
/// into CoreDevice `mainTouchscreen` normalized `0..=65535` unsigned 16-bit space.
///
/// Out-of-bounds, negative, and non-finite inputs clamp cleanly to `0..=65535`.
pub fn hid_point(pt: (f64, f64), size: (u32, u32), orientation: ScreenOrientation) -> (u16, u16) {
    let w = size.0.max(1) as f64;
    let h = size.1.max(1) as f64;
    let u = if pt.0.is_finite() {
        (pt.0 / w).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let v = if pt.1.is_finite() {
        (pt.1 / h).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (hx, hy) = match orientation {
        ScreenOrientation::Portrait => (u, v),
        ScreenOrientation::LandscapeLeft => (1.0 - v, u),
        ScreenOrientation::LandscapeRight => (v, 1.0 - u),
        ScreenOrientation::PortraitUpsideDown => (1.0 - u, 1.0 - v),
    };
    let to_u16 = |val: f64| -> u16 { (val.clamp(0.0, 1.0) * f64::from(u16::MAX)).round() as u16 };
    (to_u16(hx), to_u16(hy))
}

/// What one discovery pass means for a CoreDevice session, from the usbmuxd
/// `DeviceID` its open tunnel runs on (`open`) and the one discovery saw for
/// the phone now (`seen`, `None` when not attached). usbmuxd gives every new
/// attachment a new id, so a replug between two passes shows as a change.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UsbChange {
    /// The tunnel's attachment is gone: the session is no longer ready.
    Unplugged,
    /// The phone is attached on a new attachment, or again after the session
    /// lost USB: the session reconnects by itself.
    Replugged,
}

/// Decide [`UsbChange`]. `lost`: the session failed with a lost USB
/// connection and holds no tunnel. `reconnect_due`: enough time passed since
/// the last reconnect discovery started, so a phone that keeps failing is
/// not hammered on every pass.
pub fn usb_change(
    open: Option<u32>,
    seen: Option<u32>,
    lost: bool,
    reconnect_due: bool,
) -> Option<UsbChange> {
    match (open, seen) {
        (Some(_), None) => Some(UsbChange::Unplugged),
        (Some(open), Some(now)) if open != now => Some(UsbChange::Replugged),
        (None, Some(_)) if lost && reconnect_due => Some(UsbChange::Replugged),
        _ => None,
    }
}

/// Map a printable US-ANSI ASCII character (or newline/tab) to `(needs_shift, hid_usage)`
/// on USB HID Keyboard/Keypad Page `0x07`.
///
/// Returns `None` for non-ASCII / control characters so the caller routes them through the
/// CoreDevice pasteboard + Cmd+V path instead of HID keystrokes.
pub fn ascii_hid_usage(ch: char) -> Option<(bool, u8)> {
    match ch {
        'a'..='z' => Some((false, 0x04 + (ch as u8 - b'a'))),
        'A'..='Z' => Some((true, 0x04 + (ch as u8 - b'A'))),
        '1'..='9' => Some((false, 0x1E + (ch as u8 - b'1'))),
        '0' => Some((false, 0x27)),
        '\n' | '\r' => Some((false, 0x28)),
        '\t' => Some((false, 0x2B)),
        ' ' => Some((false, 0x2C)),
        '-' => Some((false, 0x2D)),
        '_' => Some((true, 0x2D)),
        '=' => Some((false, 0x2E)),
        '+' => Some((true, 0x2E)),
        '[' => Some((false, 0x2F)),
        '{' => Some((true, 0x2F)),
        ']' => Some((false, 0x30)),
        '}' => Some((true, 0x30)),
        '\\' => Some((false, 0x31)),
        '|' => Some((true, 0x31)),
        ';' => Some((false, 0x33)),
        ':' => Some((true, 0x33)),
        '\'' => Some((false, 0x34)),
        '"' => Some((true, 0x34)),
        '`' => Some((false, 0x35)),
        '~' => Some((true, 0x35)),
        ',' => Some((false, 0x36)),
        '<' => Some((true, 0x36)),
        '.' => Some((false, 0x37)),
        '>' => Some((true, 0x37)),
        '/' => Some((false, 0x38)),
        '?' => Some((true, 0x38)),
        '!' => Some((true, 0x1E)),
        '@' => Some((true, 0x1F)),
        '#' => Some((true, 0x20)),
        '$' => Some((true, 0x21)),
        '%' => Some((true, 0x22)),
        '^' => Some((true, 0x23)),
        '&' => Some((true, 0x24)),
        '*' => Some((true, 0x25)),
        '(' => Some((true, 0x26)),
        ')' => Some((true, 0x27)),
        _ => None,
    }
}

// MARK: - macOS `scutil --proxy` parsing (Fable §1e + §2c)

/// Proxy scheme to pass to `/usr/bin/curl -x`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyKind {
    /// HTTP CONNECT proxy (`http://host:port`) — used for both macOS `HTTPSProxy` and `HTTPProxy`.
    Http,
    /// SOCKS5 proxy with remote DNS resolution (`socks5h://host:port`).
    Socks5h,
}

/// System proxy extracted from `/usr/sbin/scutil --proxy`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemProxy {
    pub kind: ProxyKind,
    pub host: String,
    pub port: u16,
}

impl SystemProxy {
    /// Format as a `curl -x` proxy URL (bracketing bare IPv6 addresses).
    pub fn curl_arg(&self) -> String {
        let scheme = match self.kind {
            ProxyKind::Http => "http",
            ProxyKind::Socks5h => "socks5h",
        };
        if self.host.contains(':') && !self.host.starts_with('[') {
            format!("{scheme}://[{}]:{}", self.host, self.port)
        } else {
            format!("{scheme}://{}:{}", self.host, self.port)
        }
    }
}

/// Parse `/usr/sbin/scutil --proxy` stdout and return the best proxy for HTTPS downloads.
///
/// Priority: enabled `HTTPSProxy` -> enabled `HTTPProxy` -> enabled `SOCKSProxy`.
/// Nested blocks such as `ExceptionsList : <array> { ... }` are skipped.
pub fn parse_scutil_proxy(text: &str) -> Option<SystemProxy> {
    let mut https_enable = false;
    let mut https_host: Option<String> = None;
    let mut https_port: Option<u16> = None;

    let mut http_enable = false;
    let mut http_host: Option<String> = None;
    let mut http_port: Option<u16> = None;

    let mut socks_enable = false;
    let mut socks_host: Option<String> = None;
    let mut socks_port: Option<u16> = None;

    let mut depth = 0usize;
    for raw_line in text.lines() {
        let line = raw_line.trim();
        if line.is_empty() {
            continue;
        }
        let opens = line.bytes().filter(|&b| b == b'{').count();
        let closes = line.bytes().filter(|&b| b == b'}').count();

        // Top-level dictionary entries sit at depth == 1 (inside `<dictionary> { ... }`).
        if depth == 1
            && opens == 0
            && closes == 0
            && let Some((k, v)) = line.split_once(':')
        {
            let key = k.trim();
            let val = v.trim();
            match key {
                "HTTPSEnable" => https_enable = val == "1",
                "HTTPSProxy" if !val.is_empty() => https_host = Some(val.to_string()),
                "HTTPSPort" => https_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                "HTTPEnable" => http_enable = val == "1",
                "HTTPProxy" if !val.is_empty() => http_host = Some(val.to_string()),
                "HTTPPort" => http_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                "SOCKSEnable" => socks_enable = val == "1",
                "SOCKSProxy" if !val.is_empty() => socks_host = Some(val.to_string()),
                "SOCKSPort" => socks_port = val.parse::<u16>().ok().filter(|&p| p > 0),
                _ => {}
            }
        }

        depth = depth.saturating_add(opens).saturating_sub(closes);
    }

    if https_enable && let (Some(host), Some(port)) = (https_host, https_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Http,
            host,
            port,
        });
    }
    if http_enable && let (Some(host), Some(port)) = (http_host, http_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Http,
            host,
            port,
        });
    }
    if socks_enable && let (Some(host), Some(port)) = (socks_host, socks_port) {
        return Some(SystemProxy {
            kind: ProxyKind::Socks5h,
            host,
            port,
        });
    }
    None
}

/// Parse an Apple TSS rejection error message (`STATUS=<n>&MESSAGE=<text>`) into `(status, message)`.
pub fn parse_tss_rejection(raw: &str) -> Option<(String, String)> {
    let idx = raw.find("STATUS=")?;
    let tail = &raw[idx..];
    let trimmed = tail.trim_end_matches(')').trim();
    let mut status = None;
    let mut message = None;
    for part in trimmed.split('&') {
        if let Some(s) = part.strip_prefix("STATUS=") {
            status = Some(s.trim().to_string());
        } else if let Some(m) = part.strip_prefix("MESSAGE=") {
            message = Some(m.trim().to_string());
        }
    }
    let status = status?;
    let message = message.unwrap_or_else(|| "rejected by Apple TSS".to_string());
    Some((status, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pin_table_shape_and_total_bytes() {
        assert_eq!(DDI_27B52_FILES.len(), 5);
        let mut names = Vec::new();
        let mut total = 0u64;
        for f in &DDI_27B52_FILES {
            assert!(!f.name.is_empty());
            assert!(f.bytes > 0);
            assert_eq!(
                f.sha384.len(),
                96,
                "SHA-384 hex for {} must be 96 chars",
                f.name
            );
            assert!(
                f.sha384
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')),
                "SHA-384 hex for {} must be lowercase hex",
                f.name
            );
            names.push(f.name);
            total += f.bytes;
        }
        assert_eq!(
            names,
            vec![
                "BuildManifest.plist",
                "Image.dmg",
                "Image.dmg.cryptex_info",
                "Image.dmg.root_hash",
                "Image.dmg.trustcache",
            ]
        );
        assert_eq!(total, DDI_TOTAL_BYTES);
        assert_eq!(DDI_COMMIT.len(), 40);
    }

    #[test]
    fn download_urls_use_pinned_commit_and_both_mirrors() {
        let urls = ddi_download_urls("Image.dmg");
        assert_eq!(urls[0].0, "raw.githubusercontent.com");
        assert_eq!(
            urls[0].1,
            "https://raw.githubusercontent.com/doronz88/DeveloperDiskImage/a1020f81b6429f5ce40408cbe21c690512b613b5/PersonalizedImages/Xcode_iOS_DDI_Cryptex/Image.dmg"
        );
        assert_eq!(urls[1].0, "cdn.jsdelivr.net");
        assert_eq!(
            urls[1].1,
            "https://cdn.jsdelivr.net/gh/doronz88/DeveloperDiskImage@a1020f81b6429f5ce40408cbe21c690512b613b5/PersonalizedImages/Xcode_iOS_DDI_Cryptex/Image.dmg"
        );
    }

    #[test]
    fn build_version_parse_and_order() {
        let b27 = BuildVersion::parse("27B52").unwrap();
        assert_eq!(
            b27,
            BuildVersion {
                major: 27,
                train: 'B',
                minor: 52,
                suffix: None
            }
        );
        assert_eq!(b27.to_string(), "27B52");
        assert!(b27.is_at_least_min_ddi());

        let old = BuildVersion::parse("17F113").unwrap();
        assert!(!old.is_at_least_min_ddi());
        assert!(old < b27);

        let b27_earlier_train = BuildVersion::parse("27A999").unwrap();
        assert!(!b27_earlier_train.is_at_least_min_ddi());
        assert!(b27_earlier_train < b27);

        let b27_earlier_minor = BuildVersion::parse("27B51").unwrap();
        assert!(!b27_earlier_minor.is_at_least_min_ddi());

        let b27_seed = BuildVersion::parse("27B52a").unwrap();
        assert!(b27_seed.is_at_least_min_ddi());
        assert!(b27_seed > b27);
        assert_eq!(b27_seed.to_string(), "27B52a");

        let newer = BuildVersion::parse("27C1").unwrap();
        assert!(newer.is_at_least_min_ddi());
        assert!(newer > b27);

        assert!(BuildVersion::parse("").is_none());
        assert!(BuildVersion::parse("27").is_none());
        assert!(BuildVersion::parse("27b52").is_none());
        assert!(BuildVersion::parse("27B").is_none());
        assert!(BuildVersion::parse("27B52AB").is_none());
    }

    #[test]
    fn cryptex_version_parse_and_floor() {
        let min = CryptexVersion::parse("27.2.52.0").unwrap();
        assert_eq!(min, MIN_DDI_CRYPTEX_VERSION);
        assert!(min.is_at_least_min_ddi());
        assert_eq!(min.to_string(), "27.2.52.0");

        assert!(
            CryptexVersion::parse("27.2.52.1")
                .unwrap()
                .is_at_least_min_ddi()
        );
        assert!(
            CryptexVersion::parse("27.3.0.0")
                .unwrap()
                .is_at_least_min_ddi()
        );
        assert!(CryptexVersion::parse("28.0").unwrap().is_at_least_min_ddi());
        assert!(
            !CryptexVersion::parse("27.2.51.9")
                .unwrap()
                .is_at_least_min_ddi()
        );
        assert!(
            !CryptexVersion::parse("26.6.113.0")
                .unwrap()
                .is_at_least_min_ddi()
        );

        assert!(CryptexVersion::parse("27").is_none());
        assert!(CryptexVersion::parse("27.2.52.0.1").is_none());
        assert!(CryptexVersion::parse("27.x.0.0").is_none());

        assert!(is_ddi_version_acceptable("27.2.52.0"));
        assert!(is_ddi_version_acceptable("27B52"));
        assert!(!is_ddi_version_acceptable("17F113"));
        assert!(!is_ddi_version_acceptable("26.6.0.0"));
        assert!(!is_ddi_version_acceptable("unknown"));
    }

    #[test]
    fn ios_27_or_later_detection() {
        assert!(is_ios_27_or_later("27.0"));
        assert!(is_ios_27_or_later("27.2"));
        assert!(is_ios_27_or_later("27.2.1"));
        assert!(is_ios_27_or_later("28.0"));
        assert!(is_ios_27_or_later("iOS 27.2"));
        assert!(is_ios_27_or_later("iPadOS 27.1"));
        assert!(!is_ios_27_or_later("26.6"));
        assert!(!is_ios_27_or_later("18.5.1"));
        assert!(!is_ios_27_or_later("iOS 26.9"));
        assert!(!is_ios_27_or_later(""));
        assert!(!is_ios_27_or_later("beta"));
    }

    #[test]
    fn decide_ddi_priority_and_replacements() {
        let b27 = BuildVersion::parse("27B52").unwrap();
        let b26 = BuildVersion::parse("17F113").unwrap();

        // Already mounted >= 27.2.52.0 skips acquisition regardless of local files.
        let mounted = InstalledDdi::Cryptex {
            identifier: DDI_CRYPTEX_IDENTIFIER.into(),
            version: "27.2.52.0".into(),
        };
        assert_eq!(
            decide_ddi(&mounted, &DdiAvailability::default()),
            DdiStep::AlreadyMounted {
                version: "27.2.52.0".into()
            }
        );

        // Source priority: env > local Xcode >= 27B52 > cache > download.
        assert_eq!(
            choose_ddi_source(&DdiAvailability {
                env_override: true,
                local_xcode_build: Some(b27),
                cache_present: true,
            }),
            DdiSource::EnvOverride
        );
        assert_eq!(
            choose_ddi_source(&DdiAvailability {
                env_override: false,
                local_xcode_build: Some(b27),
                cache_present: true,
            }),
            DdiSource::LocalXcode { build: b27 }
        );
        // Local Xcode older than 27B52 is ignored, falling through to cache / download.
        assert_eq!(
            choose_ddi_source(&DdiAvailability {
                env_override: false,
                local_xcode_build: Some(b26),
                cache_present: true,
            }),
            DdiSource::Cache
        );
        assert_eq!(
            choose_ddi_source(&DdiAvailability {
                env_override: false,
                local_xcode_build: Some(b26),
                cache_present: false,
            }),
            DdiSource::Download
        );

        // Legacy Xcode 26.6 mounted via mobile_image_mounter -> ReplaceLegacy.
        let legacy = InstalledDdi::LegacyImageMounter {
            label: Some("17F113".into()),
        };
        assert_eq!(
            decide_ddi(
                &legacy,
                &DdiAvailability {
                    env_override: false,
                    local_xcode_build: None,
                    cache_present: true,
                }
            ),
            DdiStep::ReplaceLegacy {
                old_label: Some("17F113".into()),
                source: DdiSource::Cache,
            }
        );

        // Older cryptex mounted -> ReplaceCryptex.
        let old_cryptex = InstalledDdi::Cryptex {
            identifier: DDI_CRYPTEX_IDENTIFIER.into(),
            version: "27.1.10.0".into(),
        };
        assert_eq!(
            decide_ddi(&old_cryptex, &DdiAvailability::default()),
            DdiStep::ReplaceCryptex {
                identifier: DDI_CRYPTEX_IDENTIFIER.into(),
                old_version: "27.1.10.0".into(),
                source: DdiSource::Download,
            }
        );

        // Nothing mounted -> Install.
        assert_eq!(
            decide_ddi(&InstalledDdi::None, &DdiAvailability::default()),
            DdiStep::Install {
                source: DdiSource::Download,
            }
        );
    }

    #[test]
    fn remount_guard_stops_second_replacement_within_ten_minutes() {
        let mut guard = RemountGuard::new();
        let t0 = Duration::from_secs(100);
        assert_eq!(guard.try_replace("udid-a", t0), RemountVerdict::Allowed);
        assert_eq!(guard.recent_count("udid-a", t0 + Duration::from_secs(1)), 1);

        // Second replacement inside 10 minutes triggers XcodeLoop (Lane B3).
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(599)),
            RemountVerdict::XcodeLoop
        );

        // Another phone is unaffected.
        assert_eq!(
            guard.try_replace("udid-b", t0 + Duration::from_secs(10)),
            RemountVerdict::Allowed
        );

        // Once 10 minutes elapse, replacement is permitted again.
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(600)),
            RemountVerdict::Allowed
        );

        // Explicit clear resets that UDID only.
        guard.clear("udid-a");
        assert_eq!(
            guard.try_replace("udid-a", t0 + Duration::from_secs(601)),
            RemountVerdict::Allowed
        );
    }

    #[test]
    fn next_stage_transitions_and_setup_codes() {
        let mut f = CdFacts::default();
        assert_eq!(next_stage(&f).setup_code(), Some("ios-usb-lost"));

        f.usb_connected = true;
        assert_eq!(next_stage(&f), CdStage::TrustNeeded { denied: false });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-trust"));

        f.trust_denied = true;
        assert_eq!(next_stage(&f), CdStage::TrustNeeded { denied: true });

        f.locked = true;
        assert_eq!(next_stage(&f), CdStage::Locked);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-locked"));

        f.locked = false;
        f.paired = true;
        f.developer_mode = Some(false);
        assert_eq!(next_stage(&f), CdStage::DeveloperModeOff);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-devmode"));

        f.developer_mode = Some(true);
        assert_eq!(next_stage(&f), CdStage::Checking);
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi"));

        f.ddi_progress = Some(DdiProgress::Downloading { pct: 42 });
        assert_eq!(next_stage(&f), CdStage::Downloading { pct: 42 });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi"));

        f.ddi_progress = Some(DdiProgress::Signing);
        assert_eq!(next_stage(&f), CdStage::Signing);

        f.ddi_progress = None;
        f.ddi_mounted = true;
        f.services_present = true;
        assert_eq!(next_stage(&f), CdStage::Starting);

        f.stream_ready = true;
        assert_eq!(next_stage(&f), CdStage::Ready);
        assert_eq!(next_stage(&f).setup_code(), None);

        // Failure overrides preparation when unlocked & paired.
        f.failure = Some(CdFailure::TssOffline {
            detail: "connection refused".into(),
        });
        assert_eq!(next_stage(&f).setup_code(), Some("ios-ddi-tss-offline"));

        // Every CdFailure maps to its exact Fable §1a setup screen code.
        let failures = [
            (
                CdFailure::DdiDownload {
                    hosts: vec!["raw.githubusercontent.com".into()],
                    detail: "err".into(),
                },
                "ios-ddi-download",
            ),
            (
                CdFailure::DdiHashMismatch {
                    file: "Image.dmg".into(),
                    detail: "mismatch".into(),
                },
                "ios-ddi-hash",
            ),
            (
                CdFailure::TssOffline {
                    detail: "timeout".into(),
                },
                "ios-ddi-tss-offline",
            ),
            (
                CdFailure::TssRejected {
                    status: "94".into(),
                    message: "not eligible".into(),
                },
                "ios-ddi-tss-rejected",
            ),
            (
                CdFailure::DdiInstall {
                    routine: "install".into(),
                    detail: "EEXIST".into(),
                },
                "ios-ddi-install",
            ),
            (
                CdFailure::XcodeLoop {
                    old_build: "17F113".into(),
                },
                "ios-ddi-xcode-loop",
            ),
            (
                CdFailure::NoServices {
                    ios_build: "27.2".into(),
                    ddi_build: "27B52".into(),
                    missing: vec!["displayservice".into()],
                },
                "ios-no-services",
            ),
            (
                CdFailure::UsbLost {
                    detail: "unplugged".into(),
                },
                "ios-usb-lost",
            ),
        ];
        for (fail, code) in failures {
            assert_eq!(fail.setup_code(), code);
            assert!(!fail.summary_en().is_empty());
        }
    }

    #[test]
    fn hid_point_clamps_and_rotates() {
        let size = (1000, 2000);
        assert_eq!(
            hid_point((0.0, 0.0), size, ScreenOrientation::Portrait),
            (0, 0)
        );
        assert_eq!(
            hid_point((1000.0, 2000.0), size, ScreenOrientation::Portrait),
            (65535, 65535)
        );
        assert_eq!(
            hid_point((500.0, 1000.0), size, ScreenOrientation::Portrait),
            (32768, 32768)
        );
        // Out-of-bounds and NaN/Inf clamp safely.
        assert_eq!(
            hid_point((-50.0, 9999.0), size, ScreenOrientation::Portrait),
            (0, 65535)
        );
        assert_eq!(
            hid_point((f64::NAN, f64::INFINITY), size, ScreenOrientation::Portrait),
            (0, 0)
        );
        assert_eq!(
            hid_point((100.0, 200.0), (0, 0), ScreenOrientation::Portrait),
            (65535, 65535)
        );

        // Rotations map corners orthogonally.
        assert_eq!(
            hid_point((0.0, 0.0), (2000, 1000), ScreenOrientation::LandscapeLeft),
            (65535, 0)
        );
        assert_eq!(
            hid_point(
                (2000.0, 0.0),
                (2000, 1000),
                ScreenOrientation::LandscapeLeft
            ),
            (65535, 65535)
        );
        assert_eq!(
            hid_point((0.0, 0.0), (2000, 1000), ScreenOrientation::LandscapeRight),
            (0, 65535)
        );
        assert_eq!(
            hid_point(
                (0.0, 0.0),
                (1000, 2000),
                ScreenOrientation::PortraitUpsideDown
            ),
            (65535, 65535)
        );
    }

    #[test]
    fn parse_scutil_proxy_variants() {
        let real_macos = r#"<dictionary> {
  ExceptionsList : <array> {
    0 : 127.0.0.1
    1 : localhost
  }
  FTPPassive : 1
  HTTPEnable : 1
  HTTPPort : 1081
  HTTPProxy : 127.0.0.1
  HTTPSEnable : 1
  HTTPSPort : 1080
  HTTPSProxy : 127.0.0.1
  ProxyAutoConfigEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1082
  SOCKSProxy : 127.0.0.1
}"#;
        let p = parse_scutil_proxy(real_macos).unwrap();
        assert_eq!(
            p,
            SystemProxy {
                kind: ProxyKind::Http,
                host: "127.0.0.1".into(),
                port: 1080,
            }
        );
        assert_eq!(p.curl_arg(), "http://127.0.0.1:1080");

        let http_only = r#"<dictionary> {
  HTTPSEnable : 0
  HTTPSPort : 1080
  HTTPSProxy : 127.0.0.1
  HTTPEnable : 1
  HTTPPort : 7890
  HTTPProxy : 127.0.0.1
}"#;
        let p = parse_scutil_proxy(http_only).unwrap();
        assert_eq!(p.curl_arg(), "http://127.0.0.1:7890");

        let socks_only = r#"<dictionary> {
  HTTPSEnable : 0
  HTTPEnable : 0
  SOCKSEnable : 1
  SOCKSPort : 1086
  SOCKSProxy : ::1
}"#;
        let p = parse_scutil_proxy(socks_only).unwrap();
        assert_eq!(p.kind, ProxyKind::Socks5h);
        assert_eq!(p.curl_arg(), "socks5h://[::1]:1086");

        let disabled = r#"<dictionary> {
  FTPPassive : 1
  HTTPSEnable : 0
  HTTPEnable : 0
  SOCKSEnable : 0
}"#;
        assert_eq!(parse_scutil_proxy(disabled), None);
    }

    #[test]
    fn missing_required_services_checks_all_three() {
        assert_eq!(missing_required_services(["other"]).len(), 3);
        assert_eq!(
            missing_required_services([
                "com.apple.coredevice.displayservice",
                "com.apple.coredevice.hid.indigo",
            ]),
            vec!["com.apple.coredevice.hid.universalhidservice"]
        );
        assert!(missing_required_services(REQUIRED_RSD_SERVICES).is_empty());
    }

    #[test]
    fn parse_tss_rejection_extracts_status_and_message() {
        assert_eq!(
            parse_tss_rejection(
                "TSS server responded with non-success status (STATUS=94&MESSAGE=This device isn't eligible for the requested build.)"
            ),
            Some((
                "94".into(),
                "This device isn't eligible for the requested build.".into()
            ))
        );
        assert_eq!(parse_tss_rejection("connection reset"), None);
    }

    #[test]
    fn usb_change_follows_the_tunnels_attachment() {
        // Same attachment: nothing to do.
        assert_eq!(usb_change(Some(7), Some(7), false, true), None);
        // Unplugged under an open tunnel.
        assert_eq!(
            usb_change(Some(7), None, false, true),
            Some(UsbChange::Unplugged)
        );
        // Replugged between two passes: new id under the old tunnel.
        assert_eq!(
            usb_change(Some(7), Some(9), false, false),
            Some(UsbChange::Replugged)
        );
        // Back after a lost connection, once per reconnect gap.
        assert_eq!(
            usb_change(None, Some(9), true, true),
            Some(UsbChange::Replugged)
        );
        assert_eq!(usb_change(None, Some(9), true, false), None);
        // Never prepared, or unplugged with no tunnel: discovery's grace
        // and the Viewer decide, not this rule.
        assert_eq!(usb_change(None, Some(9), false, true), None);
        assert_eq!(usb_change(None, None, true, true), None);
    }

    #[test]
    fn ascii_hid_usage_maps_letters_digits_and_rejects_non_ascii() {
        assert_eq!(ascii_hid_usage('a'), Some((false, 0x04)));
        assert_eq!(ascii_hid_usage('Z'), Some((true, 0x1D)));
        assert_eq!(ascii_hid_usage('1'), Some((false, 0x1E)));
        assert_eq!(ascii_hid_usage('0'), Some((false, 0x27)));
        assert_eq!(ascii_hid_usage('@'), Some((true, 0x1F)));
        assert_eq!(ascii_hid_usage('-'), Some((false, 0x2D)));
        assert_eq!(ascii_hid_usage('\n'), Some((false, 0x28)));
        assert_eq!(ascii_hid_usage('深'), None);
        assert_eq!(ascii_hid_usage('\0'), None);
    }
}
