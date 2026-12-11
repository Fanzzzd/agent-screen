//! SHA-384-verified `27B52` Cryptex1 DDI acquisition, legacy `mobile_image_mounter`
//! unmount, Apple TSS signing, and `cryptexd::install` mount (Fable §2c + Phase 1).

use agent_screen_model::ios_coredevice::{
    BuildVersion, CdFailure, CdStage, DDI_27B52_FILES, DDI_BUILD, DDI_CRYPTEX_IDENTIFIER,
    DDI_TOTAL_BYTES, DdiAvailability, DdiSource, DdiStep, InstalledDdi, PinnedDdiFile,
    RemountGuard, RemountVerdict, SystemProxy, ddi_download_urls, decide_ddi,
    is_ddi_version_acceptable, parse_scutil_proxy, parse_tss_rejection,
};
use idevice::provider::UsbmuxdProvider;
use idevice::services::cryptexd::{
    self, Cryptex1Assets, CryptexdClient, CryptexdError, InstalledCryptex,
};
use idevice::services::mobile_image_mounter::ImageMounter;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::tss::TSSRequest;
use idevice::{IdeviceError, IdeviceService, ReadWrite};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

const LOCAL_XCODE_DDI_ROOT: &str = "/Library/Developer/DeveloperDiskImages/iOS_DDI";
const LEGACY_MOUNT_PATH: &str = "/System/Developer";
const SCUTIL_TIMEOUT: Duration = Duration::from_secs(3);
const SHASUM_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_SMALL_TIMEOUT: Duration = Duration::from_secs(30);
const DOWNLOAD_DMG_TIMEOUT: Duration = Duration::from_secs(120);

/// Error returned by DDI inspection / mounting operations, preserving recoverable
/// device states (`Locked`, `DeveloperModeOff`) separately from terminal `CdFailure`s.
#[derive(Clone, Debug)]
pub(crate) enum DdiOpError {
    Locked,
    DeveloperModeOff,
    Failure(CdFailure),
}

impl DdiOpError {
    pub(crate) fn into_message(self) -> String {
        match self {
            Self::Locked => "iPhone is locked; unlock it and try again".into(),
            Self::DeveloperModeOff => "Developer Mode is turned off on this iPhone".into(),
            Self::Failure(f) => f.summary_en(),
        }
    }
}

/// Summary of a completed `ensure_ddi_mounted` run.
#[derive(Clone, Debug)]
pub(crate) struct MountReport {
    pub before: InstalledDdi,
    pub installed_version: String,
    pub source: Option<DdiSource>,
    pub ddi_dir: Option<PathBuf>,
    pub replaced_old: bool,
    /// True whenever a new DDI was installed during this call (caller MUST open a fresh tunnel!).
    pub installed_fresh: bool,
    pub install_ms: u128,
}

fn process_origin() -> Instant {
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    *ORIGIN.get_or_init(Instant::now)
}

fn monotonic_now() -> Duration {
    process_origin().elapsed()
}

fn remount_guard() -> &'static Mutex<RemountGuard> {
    static GUARD: OnceLock<Mutex<RemountGuard>> = OnceLock::new();
    GUARD.get_or_init(|| Mutex::new(RemountGuard::new()))
}

/// Clear the remount-loop history for `udid` (e.g. on explicit user retry or test reset).
pub(crate) fn clear_remount_guard(udid: &str) {
    remount_guard()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear(udid);
}

fn is_e2e_instance() -> bool {
    agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
}

/// Root directory holding `27B52/` and `.staging-*` directories.
pub(crate) fn ddi_cache_root() -> PathBuf {
    if is_e2e_instance()
        && let Some(custom) = std::env::var_os("AGENTSCREEN_DDI_CACHE").filter(|s| !s.is_empty())
    {
        return PathBuf::from(custom);
    }
    agent_screen_mcp::endpoint::state_dir().join("ddi")
}

/// Pinned `27B52` cache directory (`<cache_root>/27B52`).
pub(crate) fn ddi_cache_dir() -> PathBuf {
    ddi_cache_root().join(DDI_BUILD)
}

fn env_ddi_dir() -> Option<PathBuf> {
    std::env::var_os("AGENTSCREEN_DDI_DIR")
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

fn suppress_local_xcode() -> bool {
    is_e2e_instance() && std::env::var("AGENTSCREEN_NO_XCODE").ok().as_deref() == Some("1")
}

/// Read local Xcode's `/Library/Developer/DeveloperDiskImages/iOS_DDI/version.plist`
/// `ProductBuildVersion` when `Restore/BuildManifest.plist` exists and local Xcode
/// is not suppressed by `AGENTSCREEN_NO_XCODE=1` on `e2e`.
pub(crate) fn detect_local_xcode_ddi() -> Option<(BuildVersion, PathBuf)> {
    if suppress_local_xcode() {
        return None;
    }
    let root = Path::new(LOCAL_XCODE_DDI_ROOT);
    let restore = root.join("Restore");
    if !restore.join("BuildManifest.plist").is_file() {
        return None;
    }
    let version_plist = root.join("version.plist");
    let dict = match plist::from_file::<_, plist::Dictionary>(&version_plist) {
        Ok(d) => d,
        Err(err) => {
            log::debug!(
                "ios_cd: could not read local Xcode DDI {}: {err}",
                version_plist.display()
            );
            return None;
        }
    };
    let raw_build = dict.get("ProductBuildVersion")?.as_string()?;
    let build = BuildVersion::parse(raw_build)?;
    Some((build, restore))
}

/// Probe macOS system proxy via `/usr/sbin/scutil --proxy` and parse with pure model rules.
pub(crate) fn detect_system_proxy() -> Option<SystemProxy> {
    let out = match crate::phone::run_cmd_with_timeout(
        Path::new("/usr/sbin/scutil"),
        &["--proxy"],
        SCUTIL_TIMEOUT,
    ) {
        Ok(o) => o,
        Err(err) => {
            log::warn!("ios_cd: scutil --proxy failed: {err}");
            return None;
        }
    };
    if !out.status.success() {
        log::debug!("ios_cd: scutil --proxy exited with {}", out.status);
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_scutil_proxy(&text)
}

fn remove_dir_logged(path: &Path, reason: &str) {
    match std::fs::remove_dir_all(path) {
        Ok(()) => log::info!("ios_cd: removed {} ({reason})", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => log::warn!(
            "ios_cd: failed to remove {} ({reason}): {err}",
            path.display()
        ),
    }
}

fn remove_file_logged(path: &Path, reason: &str) {
    match std::fs::remove_file(path) {
        Ok(()) => log::debug!("ios_cd: removed {} ({reason})", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => log::warn!(
            "ios_cd: failed to remove {} ({reason}): {err}",
            path.display()
        ),
    }
}

fn verify_pinned_file(path: &Path, expected: &PinnedDdiFile) -> Result<(), CdFailure> {
    let meta = std::fs::metadata(path).map_err(|e| CdFailure::DdiHashMismatch {
        file: expected.name.to_string(),
        detail: format!("cannot stat {}: {e}", path.display()),
    })?;
    if meta.len() != expected.bytes {
        return Err(CdFailure::DdiHashMismatch {
            file: expected.name.to_string(),
            detail: format!(
                "size mismatch: expected {} bytes, got {}",
                expected.bytes,
                meta.len()
            ),
        });
    }
    let out = crate::phone::run_cmd_with_timeout(
        Path::new("/usr/bin/shasum"),
        &["-a", "384", &path.to_string_lossy()],
        SHASUM_TIMEOUT,
    )
    .map_err(|e| CdFailure::DdiHashMismatch {
        file: expected.name.to_string(),
        detail: format!("shasum invocation failed: {e}"),
    })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(CdFailure::DdiHashMismatch {
            file: expected.name.to_string(),
            detail: format!("shasum exited {}: {stderr}", out.status),
        });
    }
    let got = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if got != expected.sha384 {
        return Err(CdFailure::DdiHashMismatch {
            file: expected.name.to_string(),
            detail: format!("SHA-384 mismatch (got {got})"),
        });
    }
    Ok(())
}

/// Verify all five pinned `27B52` files in `dir` by byte size and `/usr/bin/shasum -a 384`.
pub(crate) fn verify_pinned_dir(dir: &Path) -> Result<(), CdFailure> {
    for pinned in &DDI_27B52_FILES {
        verify_pinned_file(&dir.join(pinned.name), pinned)?;
    }
    Ok(())
}

fn download_pinned_ddi(on_stage: &(dyn Fn(CdStage) + Send + Sync)) -> Result<PathBuf, CdFailure> {
    static DOWNLOAD_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    static DOWNLOAD_SEQ: AtomicU64 = AtomicU64::new(1);

    let _guard = DOWNLOAD_LOCK
        .get_or_init(|| Mutex::new(()))
        .lock()
        .unwrap_or_else(|e| e.into_inner());

    let cache_root = ddi_cache_root();
    let dest = ddi_cache_dir();

    // Another caller may have completed the download while we waited on the lock.
    if dest.is_dir() {
        match verify_pinned_dir(&dest) {
            Ok(()) => return Ok(dest),
            Err(err) => {
                log::warn!(
                    "ios_cd: cached DDI failed check before download: {}",
                    err.summary_en()
                );
                remove_dir_logged(&dest, "corrupt DDI cache before download");
            }
        }
    }

    std::fs::create_dir_all(&cache_root).map_err(|e| CdFailure::DdiDownload {
        hosts: Vec::new(),
        detail: format!("failed to create cache dir {}: {e}", cache_root.display()),
    })?;

    let proxy = detect_system_proxy();
    if let Some(ref p) = proxy {
        log::info!(
            "ios_cd: using macOS system proxy {} for DDI download",
            p.curl_arg()
        );
    }

    let pid = std::process::id();
    let seq = DOWNLOAD_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging = cache_root.join(format!(".staging-{pid}-{seq}"));
    remove_dir_logged(&staging, "stale DDI staging dir");
    std::fs::create_dir_all(&staging).map_err(|e| CdFailure::DdiDownload {
        hosts: Vec::new(),
        detail: format!("failed to create staging dir {}: {e}", staging.display()),
    })?;

    let mut downloaded_bytes: u64 = 0;
    on_stage(CdStage::Downloading { pct: 0 });

    for pinned in &DDI_27B52_FILES {
        let target_path = staging.join(pinned.name);
        let urls = ddi_download_urls(pinned.name);
        let timeout = if pinned.bytes > 1_000_000 {
            DOWNLOAD_DMG_TIMEOUT
        } else {
            DOWNLOAD_SMALL_TIMEOUT
        };

        let mut tried_hosts = Vec::new();
        let mut last_err = String::new();
        let mut fetched = false;

        for (host, url) in &urls {
            tried_hosts.push((*host).to_string());
            log::info!(
                "ios_cd: downloading {} ({} bytes) from {host}",
                pinned.name,
                pinned.bytes
            );
            remove_file_logged(&target_path, "partial DDI file before retry");

            let mut args: Vec<String> = vec![
                "--http1.1".into(),
                "--connect-timeout".into(),
                "15".into(),
                "--retry".into(),
                "1".into(),
                "-fsSL".into(),
            ];
            if let Some(ref p) = proxy {
                args.push("-x".into());
                args.push(p.curl_arg());
            }
            args.push("-o".into());
            args.push(target_path.to_string_lossy().into_owned());
            args.push(url.clone());

            match crate::phone::run_cmd_with_timeout(Path::new("/usr/bin/curl"), &args, timeout) {
                Ok(out) if out.status.success() => {
                    fetched = true;
                    break;
                }
                Ok(out) => {
                    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
                    last_err = if stderr.is_empty() {
                        format!("{host}: curl exited with {}", out.status)
                    } else {
                        format!("{host}: {stderr}")
                    };
                    log::warn!(
                        "ios_cd: download of {} from {host} failed: {last_err}",
                        pinned.name
                    );
                }
                Err(err) => {
                    last_err = format!("{host}: {err}");
                    log::warn!(
                        "ios_cd: curl invocation for {} from {host} failed: {err}",
                        pinned.name
                    );
                }
            }
        }

        if !fetched {
            remove_dir_logged(&staging, "failed DDI download staging");
            return Err(CdFailure::DdiDownload {
                hosts: tried_hosts,
                detail: last_err,
            });
        }

        if let Err(hash_err) = verify_pinned_file(&target_path, pinned) {
            log::warn!(
                "ios_cd: downloaded {} failed verification: {}",
                pinned.name,
                hash_err.summary_en()
            );
            remove_dir_logged(&staging, "DDI hash mismatch staging");
            return Err(hash_err);
        }

        downloaded_bytes = downloaded_bytes.saturating_add(pinned.bytes);
        let pct = ((downloaded_bytes.saturating_mul(100)) / DDI_TOTAL_BYTES).min(100) as u8;
        on_stage(CdStage::Downloading { pct });
    }

    // Final full-directory verification before atomic rename into cache.
    if let Err(hash_err) = verify_pinned_dir(&staging) {
        remove_dir_logged(&staging, "final staging check failed");
        return Err(hash_err);
    }

    if dest.exists() {
        remove_dir_logged(&dest, "replacing existing DDI cache dir");
    }
    std::fs::rename(&staging, &dest).map_err(|e| {
        remove_dir_logged(&staging, "rename staging to cache failed");
        CdFailure::DdiDownload {
            hosts: Vec::new(),
            detail: format!(
                "failed to move staged DDI {} -> {}: {e}",
                staging.display(),
                dest.display()
            ),
        }
    })?;
    log::info!(
        "ios_cd: verified and cached pinned DDI {DDI_BUILD} at {}",
        dest.display()
    );
    Ok(dest)
}

/// Connect `CryptexdClient` via `RsdHandshake::connect` (which is `Send`, unlike `RsdService::connect_rsd`).
async fn connect_cryptexd(
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<CryptexdClient<Box<dyn ReadWrite>>, IdeviceError> {
    Box::pin(handshake.connect(handle)).await
}

/// `Send`-safe equivalent of `cryptexd::installed_ddi` (`RsdService::connect_rsd` omits `+ Send`).
async fn query_installed_cryptex_ddi(
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<Option<InstalledCryptex>, IdeviceError> {
    let client = Box::pin(connect_cryptexd(handle, handshake)).await?;
    Ok(Box::pin(client.copy_installed())
        .await?
        .into_iter()
        .find(|c| c.identifier == DDI_CRYPTEX_IDENTIFIER))
}

/// Inspect both `cryptexd` AND legacy `mobile_image_mounter` on the phone (Phase 1 Fact #2).
pub(crate) async fn inspect_installed_ddi(
    provider: &UsbmuxdProvider,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<InstalledDdi, DdiOpError> {
    match Box::pin(query_installed_cryptex_ddi(handle, handshake)).await {
        Ok(Some(c)) => {
            return Ok(InstalledDdi::Cryptex {
                identifier: c.identifier,
                version: c.version,
            });
        }
        Ok(None) => {}
        Err(err) => return Err(map_device_err(err)),
    }

    // Phase 1 Fact #2: Xcode 26.6 mounts 17F113 via `mobile_image_mounter` (NOT `cryptexd`),
    // so `cryptexd::installed_ddi()` returns `None` while `/System/Developer` exists (`EEXIST`).
    match ImageMounter::connect(provider).await {
        Ok(mut mounter) => match mounter.copy_devices().await {
            Ok(devs) if !devs.is_empty() => {
                log::info!(
                    "ios_cd {}: legacy mobile_image_mounter reports {} mounted image(s)",
                    provider.udid,
                    devs.len()
                );
                Ok(InstalledDdi::LegacyImageMounter {
                    label: Some("legacy".into()),
                })
            }
            Ok(_) => Ok(InstalledDdi::None),
            Err(IdeviceError::DeviceLocked | IdeviceError::PasswordProtected) => {
                Err(DdiOpError::Locked)
            }
            Err(err) => {
                log::warn!(
                    "ios_cd {}: ImageMounter::copy_devices failed (continuing as unmounted): {err}",
                    provider.udid
                );
                Ok(InstalledDdi::None)
            }
        },
        Err(IdeviceError::DeviceLocked | IdeviceError::PasswordProtected) => {
            Err(DdiOpError::Locked)
        }
        Err(err) => {
            log::warn!(
                "ios_cd {}: ImageMounter::connect failed (continuing as unmounted): {err}",
                provider.udid
            );
            Ok(InstalledDdi::None)
        }
    }
}

fn map_device_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => DdiOpError::Locked,
        IdeviceError::DeveloperModeNotEnabled => DdiOpError::DeveloperModeOff,
        IdeviceError::Cryptexd(CryptexdError::RoutineFailed { routine, detail }) => {
            DdiOpError::Failure(CdFailure::DdiInstall { routine, detail })
        }
        IdeviceError::Socket(e) => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("device socket I/O failed: {e}"),
        }),
        IdeviceError::DeviceNotFound => DdiOpError::Failure(CdFailure::UsbLost {
            detail: "USB iPhone disconnected".into(),
        }),
        IdeviceError::Usbmuxd(e) => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("usbmuxd error: {e}"),
        }),
        other => DdiOpError::Failure(CdFailure::DdiInstall {
            routine: "cryptexd".into(),
            detail: other.to_string(),
        }),
    }
}

fn map_tss_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::Http(msg) => DdiOpError::Failure(CdFailure::TssOffline { detail: msg }),
        IdeviceError::Socket(e) => DdiOpError::Failure(CdFailure::TssOffline {
            detail: format!("network error contacting gs.apple.com: {e}"),
        }),
        IdeviceError::Timeout => DdiOpError::Failure(CdFailure::TssOffline {
            detail: "timed out contacting gs.apple.com".into(),
        }),
        IdeviceError::UnexpectedResponse(msg) => {
            if let Some((status, message)) = parse_tss_rejection(&msg) {
                DdiOpError::Failure(CdFailure::TssRejected { status, message })
            } else {
                DdiOpError::Failure(CdFailure::TssRejected {
                    status: "unknown".into(),
                    message: msg,
                })
            }
        }
        other => DdiOpError::Failure(CdFailure::TssOffline {
            detail: other.to_string(),
        }),
    }
}

/// Acquire the DDI directory for `source`, re-hashing cached files before every mount (Fable §2c).
fn acquire_ddi_dir(
    source: &DdiSource,
    explicit_dir: Option<&Path>,
    local_xcode_dir: Option<&Path>,
    on_stage: &(dyn Fn(CdStage) + Send + Sync),
) -> Result<(PathBuf, DdiSource), DdiOpError> {
    if let Some(dir) = explicit_dir {
        if !dir.join("BuildManifest.plist").is_file() {
            return Err(DdiOpError::Failure(CdFailure::DdiInstall {
                routine: "load-assets".into(),
                detail: format!(
                    "DDI directory {} missing BuildManifest.plist",
                    dir.display()
                ),
            }));
        }
        return Ok((dir.to_path_buf(), DdiSource::EnvOverride));
    }

    match source {
        DdiSource::EnvOverride => {
            let dir = env_ddi_dir().ok_or_else(|| {
                DdiOpError::Failure(CdFailure::DdiInstall {
                    routine: "load-assets".into(),
                    detail: "AGENTSCREEN_DDI_DIR unset".into(),
                })
            })?;
            if !dir.join("BuildManifest.plist").is_file() {
                return Err(DdiOpError::Failure(CdFailure::DdiInstall {
                    routine: "load-assets".into(),
                    detail: format!(
                        "AGENTSCREEN_DDI_DIR {} missing BuildManifest.plist",
                        dir.display()
                    ),
                }));
            }
            log::info!(
                "ios_cd: using DDI from AGENTSCREEN_DDI_DIR {}",
                dir.display()
            );
            Ok((dir, DdiSource::EnvOverride))
        }
        DdiSource::LocalXcode { build } => {
            let dir = local_xcode_dir.ok_or_else(|| {
                DdiOpError::Failure(CdFailure::DdiInstall {
                    routine: "load-assets".into(),
                    detail: "local Xcode DDI disappeared".into(),
                })
            })?;
            log::info!(
                "ios_cd: using local Xcode DDI {build} from {}",
                dir.display()
            );
            Ok((dir.to_path_buf(), DdiSource::LocalXcode { build: *build }))
        }
        DdiSource::Cache => {
            let cache = ddi_cache_dir();
            // Fable §2c: always re-hash cached files before every mount (~40 ms).
            if let Err(hash_err) = verify_pinned_dir(&cache) {
                log::warn!(
                    "ios_cd: cached DDI at {} failed pre-mount SHA-384 check: {}",
                    cache.display(),
                    hash_err.summary_en()
                );
                remove_dir_logged(&cache, "pre-mount DDI hash mismatch");
                return Err(DdiOpError::Failure(hash_err));
            }
            log::info!(
                "ios_cd: verified cached DDI {DDI_BUILD} at {}",
                cache.display()
            );
            Ok((cache, DdiSource::Cache))
        }
        DdiSource::Download => {
            let dir = download_pinned_ddi(on_stage).map_err(DdiOpError::Failure)?;
            Ok((dir, DdiSource::Download))
        }
    }
}

/// Ensure an acceptable `>= 27.2.52.0` (`27B52`) Cryptex1 DDI is mounted on the iPhone.
///
/// Caller MUST close the tunnel and open a fresh `CoreDeviceProxy` + `jktcp(mss=1440)` +
/// `RsdHandshake` whenever `report.installed_fresh == true` (Phase 1 Fact #3).
pub(crate) async fn ensure_ddi_mounted(
    udid: &str,
    provider: &UsbmuxdProvider,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
    explicit_ddi_dir: Option<&Path>,
    force: bool,
    on_stage: Arc<dyn Fn(CdStage) + Send + Sync>,
) -> Result<MountReport, DdiOpError> {
    let t0 = Instant::now();
    on_stage(CdStage::Checking);

    let before = Box::pin(inspect_installed_ddi(provider, handle, handshake)).await?;

    let local_xcode = detect_local_xcode_ddi();
    let avail = DdiAvailability {
        env_override: explicit_ddi_dir.is_some() || env_ddi_dir().is_some(),
        local_xcode_build: local_xcode.as_ref().map(|(b, _)| *b),
        cache_present: ddi_cache_dir().is_dir(),
    };

    let step = if force {
        match &before {
            InstalledDdi::Cryptex {
                identifier,
                version,
            } => DdiStep::ReplaceCryptex {
                identifier: identifier.clone(),
                old_version: version.clone(),
                source: agent_screen_model::ios_coredevice::choose_ddi_source(&avail),
            },
            InstalledDdi::LegacyImageMounter { label } => DdiStep::ReplaceLegacy {
                old_label: label.clone(),
                source: agent_screen_model::ios_coredevice::choose_ddi_source(&avail),
            },
            InstalledDdi::None => DdiStep::Install {
                source: agent_screen_model::ios_coredevice::choose_ddi_source(&avail),
            },
        }
    } else {
        decide_ddi(&before, &avail)
    };

    enum ReplaceAction {
        Cryptex {
            identifier: String,
            old_version: String,
        },
        Legacy {
            old_label: String,
        },
    }

    let (source, replace_action) = match step {
        DdiStep::AlreadyMounted { version } => {
            log::info!("ios_cd {udid}: DDI {version} already mounted; skipping install");
            return Ok(MountReport {
                before,
                installed_version: version,
                source: None,
                ddi_dir: None,
                replaced_old: false,
                installed_fresh: false,
                install_ms: t0.elapsed().as_millis(),
            });
        }
        DdiStep::ReplaceCryptex {
            identifier,
            old_version,
            source,
        } => {
            if !force {
                let verdict = remount_guard()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_replace(udid, monotonic_now());
                if verdict == RemountVerdict::XcodeLoop {
                    log::warn!(
                        "ios_cd {udid}: older cryptex DDI ({old_version}) returned within 10 min -> XcodeLoop"
                    );
                    return Err(DdiOpError::Failure(CdFailure::XcodeLoop {
                        old_build: old_version,
                    }));
                }
            }
            (
                source,
                Some(ReplaceAction::Cryptex {
                    identifier,
                    old_version,
                }),
            )
        }
        DdiStep::ReplaceLegacy { old_label, source } => {
            let label_str = old_label.unwrap_or_else(|| "legacy".into());
            if !force {
                let verdict = remount_guard()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .try_replace(udid, monotonic_now());
                if verdict == RemountVerdict::XcodeLoop {
                    log::warn!(
                        "ios_cd {udid}: legacy mobile_image_mounter DDI ({label_str}) returned within 10 min -> XcodeLoop"
                    );
                    return Err(DdiOpError::Failure(CdFailure::XcodeLoop {
                        old_build: label_str,
                    }));
                }
            }
            (
                source,
                Some(ReplaceAction::Legacy {
                    old_label: label_str,
                }),
            )
        }
        DdiStep::Install { source } => (source, None),
    };

    // Acquire DDI files and sign with Apple TSS BEFORE uninstalling any existing DDI:
    // 1. If download or TSS fails, the phone keeps whatever DDI it already had.
    // 2. Keeping /System/Developer occupied until the exact moment of install closes the
    //    multi-second race window where Xcode / CoreDeviceService auto-mounts a legacy DDI.
    let local_dir_owned = local_xcode.map(|(_, p)| p);
    let explicit_owned = explicit_ddi_dir.map(Path::to_path_buf);
    let on_stage_bg = on_stage.clone();
    let (ddi_dir, actual_source) = tokio::task::spawn_blocking(move || {
        acquire_ddi_dir(
            &source,
            explicit_owned.as_deref(),
            local_dir_owned.as_deref(),
            on_stage_bg.as_ref(),
        )
    })
    .await
    .map_err(|e| {
        DdiOpError::Failure(CdFailure::DdiDownload {
            hosts: Vec::new(),
            detail: format!("DDI acquisition task panicked: {e}"),
        })
    })??;

    let assets = Cryptex1Assets::load(&ddi_dir).await.map_err(|e| {
        DdiOpError::Failure(CdFailure::DdiInstall {
            routine: "load-assets".into(),
            detail: format!(
                "failed to load Cryptex1Assets from {}: {e}",
                ddi_dir.display()
            ),
        })
    })?;

    // Step A + B + C: Read chip identifiers, nonce, and fetch Apple TSS signature.
    on_stage(CdStage::Signing);
    let chip_instance = Box::pin(
        Box::pin(connect_cryptexd(handle, handshake))
            .await
            .map_err(map_device_err)?
            .read_personalization_identifiers(),
    )
    .await
    .map_err(map_device_err)?;

    let nonce_domain = assets.nonce_domain().map_err(map_device_err)?;
    let nonce = Box::pin(
        Box::pin(connect_cryptexd(handle, handshake))
            .await
            .map_err(map_device_err)?
            .cryptex_nonce(nonce_domain),
    )
    .await
    .map_err(map_device_err)?;

    let mut tss_req = TSSRequest::new();
    tss_req
        .add_cryptex1_tags(&assets.build_identity, &chip_instance, &nonce)
        .map_err(map_device_err)?;
    let tss_resp = Box::pin(tss_req.send())
        .await
        .map_err(map_tss_err)?
        .into_dictionary()
        .ok_or_else(|| {
            DdiOpError::Failure(CdFailure::TssRejected {
                status: "malformed".into(),
                message: "TSS response was not a dictionary".into(),
            })
        })?;
    let im4m = tss_resp
        .get("Cryptex1,Ticket")
        .or_else(|| tss_resp.get("ApImg4Ticket"))
        .and_then(|v| v.as_data())
        .ok_or_else(|| {
            DdiOpError::Failure(CdFailure::TssRejected {
                status: "missing-ticket".into(),
                message: "TSS response missing Cryptex1,Ticket".into(),
            })
        })?
        .to_vec();

    let replaced_old = replace_action.is_some();
    if let Some(action) = replace_action {
        match action {
            ReplaceAction::Cryptex {
                identifier,
                old_version,
            } => {
                on_stage(CdStage::ReplacingOldDdi {
                    old_build: old_version.clone(),
                });
                log::info!(
                    "ios_cd {udid}: uninstalling older cryptex DDI {identifier} ({old_version})"
                );
                let client = Box::pin(connect_cryptexd(handle, handshake))
                    .await
                    .map_err(map_device_err)?;
                Box::pin(client.uninstall(&identifier, None))
                    .await
                    .map_err(map_device_err)?;
            }
            ReplaceAction::Legacy { old_label } => {
                on_stage(CdStage::ReplacingOldDdi {
                    old_build: old_label,
                });
                log::info!(
                    "ios_cd {udid}: unmounting legacy mobile_image_mounter image at {LEGACY_MOUNT_PATH}"
                );
                let mut mounter = ImageMounter::connect(provider)
                    .await
                    .map_err(map_device_err)?;
                mounter
                    .unmount_image(LEGACY_MOUNT_PATH)
                    .await
                    .map_err(map_device_err)?;
            }
        }
    }

    // Step D: Upload 17.2 MB image + install via cryptexd (fast with jktcp mss=1440!).
    on_stage(CdStage::Installing);
    let cryptex1_props = assets.cryptex1_properties().map_err(map_device_err)?;
    let install_req = cryptexd::CryptexInstallRequest::new(
        assets.image.clone(),
        assets.trustcache.clone(),
        im4m.clone(),
        assets.info.clone(),
        assets.volumehash.clone(),
        cryptex1_props.clone(),
    );
    let install_res = Box::pin(
        Box::pin(connect_cryptexd(handle, handshake))
            .await
            .map_err(map_device_err)?
            .install(install_req),
    )
    .await;
    if let Err(err) = install_res {
        let mapped = map_device_err(err);
        let is_mount_eexist = matches!(
            &mapped,
            DdiOpError::Failure(CdFailure::DdiInstall { detail, .. })
                if detail.contains("File exists") || detail.contains("posix: 17")
        );
        if is_mount_eexist {
            log::warn!(
                "ios_cd {udid}: cryptexd install hit /System/Developer EEXIST; clearing conflicting mount and retrying once"
            );
            if let Ok(Some(existing)) =
                Box::pin(query_installed_cryptex_ddi(handle, handshake)).await
                && let Ok(client) = Box::pin(connect_cryptexd(handle, handshake)).await
                && let Err(e) = Box::pin(client.uninstall(&existing.identifier, None)).await
            {
                log::debug!("ios_cd {udid}: retry uninstall cryptex ignored error: {e}");
            }
            if let Ok(mut mounter) = ImageMounter::connect(provider).await
                && let Err(e) = mounter.unmount_image(LEGACY_MOUNT_PATH).await
            {
                log::debug!("ios_cd {udid}: retry unmount legacy DDI ignored error: {e}");
            }
            let retry_req = cryptexd::CryptexInstallRequest::new(
                assets.image,
                assets.trustcache,
                im4m,
                assets.info,
                assets.volumehash,
                cryptex1_props,
            );
            Box::pin(
                Box::pin(connect_cryptexd(handle, handshake))
                    .await
                    .map_err(map_device_err)?
                    .install(retry_req),
            )
            .await
            .map_err(map_device_err)?;
        } else {
            return Err(mapped);
        }
    }

    let installed = Box::pin(query_installed_cryptex_ddi(handle, handshake))
        .await
        .map_err(map_device_err)?
        .ok_or_else(|| {
            DdiOpError::Failure(CdFailure::DdiInstall {
                routine: "copy-installed".into(),
                detail: "cryptexd reported no mounted DDI after install".into(),
            })
        })?;

    if !is_ddi_version_acceptable(&installed.version) {
        log::warn!(
            "ios_cd {udid}: mounted DDI version {} is below 27.2.52.0",
            installed.version
        );
    }

    let install_ms = t0.elapsed().as_millis();
    log::info!(
        "ios_cd {udid}: installed DDI {} ({}) from {} in {} ms",
        installed.identifier,
        installed.version,
        actual_source.as_str(),
        install_ms
    );

    Ok(MountReport {
        before,
        installed_version: installed.version,
        source: Some(actual_source),
        ddi_dir: Some(ddi_dir),
        replaced_old,
        installed_fresh: true,
        install_ms,
    })
}
