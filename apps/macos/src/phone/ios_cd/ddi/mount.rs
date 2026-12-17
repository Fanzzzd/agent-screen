//! The mount decision and its run: what the phone has, what to do about
//! it (keep, replace or install), the remount-loop guard, and the steps in
//! the order that keeps the phone's old DDI until the new one is signed.

use super::super::clock::monotonic_now;
use super::cache_detect::{acquire_ddi_dir, ddi_cache_dir, detect_local_xcode_ddi, env_ddi_dir};
use super::cryptexd::{
    OldDdi, inspect_installed_ddi, install, personalize, query_installed_cryptex_ddi, remove_old,
};
use super::{
    DdiOpError, MOUNT_TIMEOUT, MountReport, QUERY_TIMEOUT, device_step, map_device_err,
    require_unlocked,
};
use agent_screen_model::ios_coredevice::{
    CdFailure, CdStage, DdiAvailability, DdiSource, DdiStep, InstalledDdi, RemountGuard,
    RemountVerdict, choose_ddi_source, decide_ddi, is_ddi_version_acceptable,
};
use idevice::provider::UsbmuxdProvider;
use idevice::services::cryptexd::Cryptex1Assets;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

fn remount_guard() -> &'static Mutex<RemountGuard> {
    static GUARD: OnceLock<Mutex<RemountGuard>> = OnceLock::new();
    GUARD.get_or_init(|| Mutex::new(RemountGuard::new()))
}

/// Clear the remount-loop history for `udid` (e.g. on explicit user retry or test reset).
pub(crate) fn clear_remount_guard(udid: &str) {
    remount_guard().lock().clear(udid);
}

/// An older DDI came back within 10 min of the last replacement: Xcode
/// keeps mounting its own, and replacing it again would loop.
fn check_remount_loop(udid: &str, kind: &str, old_build: &str) -> Result<(), DdiOpError> {
    let verdict = remount_guard().lock().try_replace(udid, monotonic_now());
    if verdict == RemountVerdict::XcodeLoop {
        tracing::warn!("ios_cd {udid}: {kind} ({old_build}) returned within 10 min -> XcodeLoop");
        return Err(DdiOpError::Failure(CdFailure::XcodeLoop {
            old_build: old_build.to_string(),
        }));
    }
    Ok(())
}

/// The step to take for what the phone has; `force` replaces even an
/// acceptable DDI.
fn plan_step(before: &InstalledDdi, avail: &DdiAvailability, force: bool) -> DdiStep {
    if !force {
        return decide_ddi(before, avail);
    }
    let source = choose_ddi_source(avail);
    match before {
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
        InstalledDdi::None => DdiStep::Install { source },
    }
}

async fn load_assets(
    source: DdiSource,
    explicit: Option<PathBuf>,
    local: Option<PathBuf>,
    on_stage: Arc<dyn Fn(CdStage) + Send + Sync>,
) -> Result<(PathBuf, DdiSource, Cryptex1Assets), DdiOpError> {
    let (dir, source) = tokio::task::spawn_blocking(move || {
        acquire_ddi_dir(
            &source,
            explicit.as_deref(),
            local.as_deref(),
            on_stage.as_ref(),
        )
    })
    .await
    .map_err(|e| {
        DdiOpError::Failure(CdFailure::DdiDownload {
            hosts: Vec::new(),
            detail: format!("DDI acquisition task panicked: {e}"),
        })
    })??;
    let assets = Cryptex1Assets::load(&dir).await.map_err(|e| {
        DdiOpError::Failure(CdFailure::DdiInstall {
            routine: "load-assets".into(),
            detail: format!("failed to load Cryptex1Assets from {}: {e}", dir.display()),
        })
    })?;
    Ok((dir, source, assets))
}

/// After a fresh install, the caller must reopen the tunnel to discover the new services.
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

    let (source, old) = match plan_step(&before, &avail, force) {
        DdiStep::AlreadyMounted { version } => {
            tracing::info!("ios_cd {udid}: DDI {version} already mounted; skipping install");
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
            let old = OldDdi::Cryptex {
                identifier,
                old_version,
            };
            (source, Some(old))
        }
        DdiStep::ReplaceLegacy { old_label, source } => {
            let old_label = old_label.unwrap_or_else(|| "legacy".into());
            (source, Some(OldDdi::Legacy { old_label }))
        }
        DdiStep::Install { source } => (source, None),
    };

    // CoreDeviceService can reclaim /System/Developer while the replacement downloads.
    let (ddi_dir, actual_source, assets) = load_assets(
        source,
        explicit_ddi_dir.map(Path::to_path_buf),
        local_xcode.map(|(_, p)| p),
        on_stage.clone(),
    )
    .await?;

    on_stage(CdStage::Signing);
    let im4m = Box::pin(personalize(&assets, handle, handshake)).await?;

    let replaced_old = old.is_some();
    if let Some(old) = old {
        require_unlocked(udid).await?;
        let (kind, old_build) = match &old {
            OldDdi::Cryptex { old_version, .. } => ("older cryptex DDI", old_version),
            OldDdi::Legacy { old_label } => ("legacy mobile_image_mounter DDI", old_label),
        };
        if !force {
            check_remount_loop(udid, kind, old_build)?;
        }
        on_stage(CdStage::ReplacingOldDdi {
            old_build: old_build.clone(),
        });
        device_step(
            "remove DDI",
            MOUNT_TIMEOUT,
            remove_old(udid, old, provider, handle, handshake),
        )
        .await?;
    }

    on_stage(CdStage::Installing);
    device_step(
        "install DDI",
        MOUNT_TIMEOUT,
        install(udid, &assets, im4m, provider, handle, handshake),
    )
    .await?;

    let installed = device_step("copy-installed", QUERY_TIMEOUT, async {
        query_installed_cryptex_ddi(handle, handshake)
            .await
            .map_err(map_device_err)
    })
    .await?
    .ok_or_else(|| {
        DdiOpError::Failure(CdFailure::DdiInstall {
            routine: "copy-installed".into(),
            detail: "cryptexd reported no mounted DDI after install".into(),
        })
    })?;

    if !is_ddi_version_acceptable(&installed.version) {
        tracing::warn!(
            "ios_cd {udid}: mounted DDI version {} is below 27.2.52.0",
            installed.version
        );
    }

    let install_ms = t0.elapsed().as_millis();
    tracing::info!(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn force_replaces_an_acceptable_cryptex() {
        let before = InstalledDdi::Cryptex {
            identifier: "id".into(),
            version: "27.2.52.0".into(),
        };
        let avail = DdiAvailability {
            env_override: false,
            local_xcode_build: None,
            cache_present: true,
        };
        assert!(matches!(
            plan_step(&before, &avail, true),
            DdiStep::ReplaceCryptex { .. }
        ));
        assert!(matches!(
            plan_step(&InstalledDdi::None, &avail, true),
            DdiStep::Install {
                source: DdiSource::Cache
            }
        ));
    }
}
