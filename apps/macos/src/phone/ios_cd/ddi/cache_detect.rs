//! Where a DDI can come from on this Mac: the pinned cache, local Xcode's
//! image, or `AGENTSCREEN_DDI_DIR`, each checked before use; plus the
//! system proxy the download goes through.

use super::DdiOpError;
use super::download::acquire_pinned;
use agent_screen_model::ios_coredevice::{
    BuildVersion, CdFailure, CdStage, DDI_BUILD, DdiSource, SystemProxy, parse_scutil_proxy,
};
use std::path::{Path, PathBuf};
use std::time::Duration;

const LOCAL_XCODE_DDI_ROOT: &str = "/Library/Developer/DeveloperDiskImages/iOS_DDI";
const SCUTIL_TIMEOUT: Duration = Duration::from_secs(3);

fn is_e2e_instance() -> bool {
    agent_screen_mcp::endpoint::instance().as_deref() == Some("e2e")
}

fn ddi_cache_root() -> PathBuf {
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

pub(super) fn acquire_ddi_dir(
    source: &DdiSource,
    explicit_dir: Option<&Path>,
    local_xcode_dir: Option<&Path>,
    on_stage: &(dyn Fn(CdStage) + Send + Sync),
) -> Result<(PathBuf, DdiSource), DdiOpError> {
    match source {
        DdiSource::EnvOverride => {
            let dir = explicit_dir
                .map(Path::to_path_buf)
                .or_else(env_ddi_dir)
                .filter(|dir| dir.join("BuildManifest.plist").is_file())
                .ok_or_else(|| {
                    DdiOpError::Failure(CdFailure::DdiInstall {
                        routine: "load-assets".into(),
                        detail: "The selected DDI directory is missing BuildManifest.plist".into(),
                    })
                })?;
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
        DdiSource::Cache | DdiSource::Download => {
            acquire_pinned(on_stage).map_err(DdiOpError::Failure)
        }
    }
}
