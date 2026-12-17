//! The Developer Disk Image: the pinned Xcode 27 Cryptex1 DDI table, build
//! and cryptex version ordering, and the decision tree that picks where a
//! DDI comes from.

#[cfg(not(test))]
use crate::prelude::*;
use core::fmt;
use core::time::Duration;

/// Public mirror repository holding Apple's Xcode 27 Cryptex1 `DeveloperDiskImage`.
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
pub const REMOUNT_GUARD_WINDOW: Duration = Duration::from_mins(10);
/// Default allowed replacements inside [`REMOUNT_GUARD_WINDOW`] before flagging an Xcode loop.
pub const REMOUNT_GUARD_MAX_REPLACEMENTS: usize = 1;

/// RSD services that must be advertised after the `27B52` DDI mounts.
pub const REQUIRED_RSD_SERVICES: [&str; 3] = [
    "com.apple.coredevice.displayservice",
    "com.apple.coredevice.hid.universalhidservice",
    "com.apple.coredevice.hid.indigo",
];

/// Minimum Apple build version required for `CoreDevice` display & HID services.
pub const MIN_DDI_BUILD: BuildVersion = BuildVersion {
    major: 27,
    train: 'B',
    minor: 52,
    suffix: None,
};

/// Minimum `cryptexd` version (`CFBundleVersion`) required for `CoreDevice` display & HID services.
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
/// is iOS/iPadOS 27 or later and therefore fixed to the `CoreDevice` route.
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

/// Return any required `CoreDevice` RSD service names absent from `present`.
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
}
