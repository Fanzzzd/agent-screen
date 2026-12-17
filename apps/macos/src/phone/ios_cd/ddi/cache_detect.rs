//! Where a DDI can come from on this Mac: the pinned cache, local Xcode's
//! image, or `AGENTSCREEN_DDI_DIR`, each checked before use; plus the
//! system proxy the download goes through.

use super::DdiOpError;
use super::download::download_pinned_ddi;
use agent_screen_model::ios_coredevice::{
    BuildVersion, CdFailure, CdStage, DDI_27B52_FILES, DDI_BUILD, DdiSource, PinnedDdiFile,
    SystemProxy, parse_scutil_proxy,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCAL_XCODE_DDI_ROOT: &str = "/Library/Developer/DeveloperDiskImages/iOS_DDI";
const SCUTIL_TIMEOUT: Duration = Duration::from_secs(3);
const SHASUM_TIMEOUT: Duration = Duration::from_secs(15);

fn is_e2e_instance() -> bool {
    agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
}

/// Root directory holding `27B52/` and `.staging-*` directories.
pub(super) fn ddi_cache_root() -> PathBuf {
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

pub(super) fn env_ddi_dir() -> Option<PathBuf> {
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
            tracing::debug!(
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
            tracing::warn!("ios_cd: scutil --proxy failed: {err}");
            return None;
        }
    };
    if !out.status.success() {
        tracing::debug!("ios_cd: scutil --proxy exited with {}", out.status);
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    parse_scutil_proxy(&text)
}

pub(super) fn remove_dir_logged(path: &Path, reason: &str) {
    match fs_err::remove_dir_all(path) {
        Ok(()) => tracing::info!("ios_cd: removed {} ({reason})", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => tracing::warn!(
            "ios_cd: failed to remove {} ({reason}): {err}",
            path.display()
        ),
    }
}

pub(super) fn remove_file_logged(path: &Path, reason: &str) {
    match fs_err::remove_file(path) {
        Ok(()) => tracing::debug!("ios_cd: removed {} ({reason})", path.display()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => tracing::warn!(
            "ios_cd: failed to remove {} ({reason}): {err}",
            path.display()
        ),
    }
}

pub(super) fn verify_pinned_file(path: &Path, expected: &PinnedDdiFile) -> Result<(), CdFailure> {
    let meta = fs_err::metadata(path).map_err(|e| CdFailure::DdiHashMismatch {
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
pub(super) fn verify_pinned_dir(dir: &Path) -> Result<(), CdFailure> {
    for pinned in &DDI_27B52_FILES {
        verify_pinned_file(&dir.join(pinned.name), pinned)?;
    }
    Ok(())
}

/// Acquire the DDI directory for `source`, re-hashing cached files before every mount (Fable §2c).
pub(super) fn acquire_ddi_dir(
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
            tracing::info!(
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
            tracing::info!(
                "ios_cd: using local Xcode DDI {build} from {}",
                dir.display()
            );
            Ok((dir.to_path_buf(), DdiSource::LocalXcode { build: *build }))
        }
        DdiSource::Cache => {
            let cache = ddi_cache_dir();
            // Fable §2c: always re-hash cached files before every mount (~40 ms).
            if let Err(hash_err) = verify_pinned_dir(&cache) {
                tracing::warn!(
                    "ios_cd: cached DDI at {} failed pre-mount SHA-384 check: {}",
                    cache.display(),
                    hash_err.summary_en()
                );
                remove_dir_logged(&cache, "pre-mount DDI hash mismatch");
                return Err(DdiOpError::Failure(hash_err));
            }
            tracing::info!(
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
