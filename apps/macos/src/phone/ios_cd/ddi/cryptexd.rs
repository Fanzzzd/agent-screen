//! Talking to the phone about its DDI: what `cryptexd` and the legacy
//! `mobile_image_mounter` have mounted, Apple's TSS ticket for a new
//! image, removing the old one, and installing through `cryptexd`.

use super::{
    DdiOpError, QUERY_TIMEOUT, device_step, map_device_err, map_tss_err, require_unlocked,
};
use agent_screen_model::ios_coredevice::{CdFailure, DDI_CRYPTEX_IDENTIFIER, InstalledDdi};
use idevice::provider::UsbmuxdProvider;
use idevice::services::cryptexd::{
    Cryptex1Assets, CryptexInstallRequest, CryptexdClient, InstalledCryptex,
};
use idevice::services::mobile_image_mounter::ImageMounter;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::tss::TSSRequest;
use idevice::{IdeviceError, IdeviceService, ReadWrite};

const LEGACY_MOUNT_PATH: &str = "/System/Developer";

/// The DDI on the phone that a new one replaces.
pub(super) enum OldDdi {
    Cryptex {
        identifier: String,
        old_version: String,
    },
    Legacy {
        old_label: String,
    },
}

/// Connect `CryptexdClient` via `RsdHandshake::connect` (which is `Send`, unlike `RsdService::connect_rsd`).
async fn connect_cryptexd(
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<CryptexdClient<Box<dyn ReadWrite>>, IdeviceError> {
    Box::pin(handshake.connect(handle)).await
}

/// `Send`-safe equivalent of `cryptexd::installed_ddi` (`RsdService::connect_rsd` omits `+ Send`).
pub(super) async fn query_installed_cryptex_ddi(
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
    device_step(
        "inspect DDI",
        QUERY_TIMEOUT,
        inspect(provider, handle, handshake),
    )
    .await
}

async fn inspect(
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
                tracing::info!(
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
                tracing::warn!(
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
            tracing::warn!(
                "ios_cd {}: ImageMounter::connect failed (continuing as unmounted): {err}",
                provider.udid
            );
            Ok(InstalledDdi::None)
        }
    }
}

async fn signing_request(
    assets: &Cryptex1Assets,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<TSSRequest, DdiOpError> {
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
    Ok(tss_req)
}

pub(super) async fn personalize(
    assets: &Cryptex1Assets,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<Vec<u8>, DdiOpError> {
    let tss_req = device_step(
        "read DDI signing identifiers",
        QUERY_TIMEOUT,
        signing_request(assets, handle, handshake),
    )
    .await?;
    let tss_resp = tokio::time::timeout(super::MOUNT_TIMEOUT, Box::pin(tss_req.send()))
        .await
        .map_err(|_| map_tss_err(IdeviceError::Timeout))?
        .map_err(map_tss_err)?
        .into_dictionary()
        .ok_or_else(|| {
            DdiOpError::Failure(CdFailure::TssRejected {
                status: "malformed".into(),
                message: "TSS response was not a dictionary".into(),
            })
        })?;
    Ok(tss_resp
        .get("Cryptex1,Ticket")
        .or_else(|| tss_resp.get("ApImg4Ticket"))
        .and_then(|v| v.as_data())
        .ok_or_else(|| {
            DdiOpError::Failure(CdFailure::TssRejected {
                status: "missing-ticket".into(),
                message: "TSS response missing Cryptex1,Ticket".into(),
            })
        })?
        .to_vec())
}

/// Uninstall the older cryptex DDI, or unmount the legacy image.
pub(super) async fn remove_old(
    udid: &str,
    old: OldDdi,
    provider: &UsbmuxdProvider,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<(), DdiOpError> {
    match old {
        OldDdi::Cryptex {
            identifier,
            old_version,
        } => {
            tracing::info!(
                "ios_cd {udid}: uninstalling older cryptex DDI {identifier} ({old_version})"
            );
            let client = Box::pin(connect_cryptexd(handle, handshake))
                .await
                .map_err(map_device_err)?;
            Box::pin(client.uninstall(&identifier, None))
                .await
                .map_err(map_device_err)?;
        }
        OldDdi::Legacy { .. } => {
            tracing::info!(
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
    Ok(())
}

fn install_request(
    assets: &Cryptex1Assets,
    im4m: Vec<u8>,
    props: idevice::xpc::Dictionary,
) -> CryptexInstallRequest {
    CryptexInstallRequest::new(
        assets.image.clone(),
        assets.trustcache.clone(),
        im4m,
        assets.info.clone(),
        assets.volumehash.clone(),
        props,
    )
}

/// Step D: upload the 17.2 MB image and install it via `cryptexd` (fast
/// with `jktcp` `mss=1440`). When `/System/Developer` is taken (`EEXIST`),
/// clear whatever holds it and try once more.
pub(super) async fn install(
    udid: &str,
    assets: &Cryptex1Assets,
    im4m: Vec<u8>,
    provider: &UsbmuxdProvider,
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<(), DdiOpError> {
    let props = assets.cryptex1_properties().map_err(map_device_err)?;
    let install_res = Box::pin(
        Box::pin(connect_cryptexd(handle, handshake))
            .await
            .map_err(map_device_err)?
            .install(install_request(assets, im4m.clone(), props.clone())),
    )
    .await;
    let Err(err) = install_res else {
        return Ok(());
    };
    let mapped = map_device_err(err);
    let is_mount_eexist = matches!(
        &mapped,
        DdiOpError::Failure(CdFailure::DdiInstall { detail, .. })
            if detail.contains("File exists") || detail.contains("posix: 17")
    );
    if !is_mount_eexist {
        return Err(mapped);
    }
    require_unlocked(udid).await?;
    tracing::warn!(
        "ios_cd {udid}: cryptexd install hit /System/Developer EEXIST; clearing conflicting mount and retrying once"
    );
    if let Ok(Some(existing)) = Box::pin(query_installed_cryptex_ddi(handle, handshake)).await
        && let Ok(client) = Box::pin(connect_cryptexd(handle, handshake)).await
        && let Err(e) = Box::pin(client.uninstall(&existing.identifier, None)).await
    {
        tracing::debug!("ios_cd {udid}: retry uninstall cryptex ignored error: {e}");
    }
    if let Ok(mut mounter) = ImageMounter::connect(provider).await
        && let Err(e) = mounter.unmount_image(LEGACY_MOUNT_PATH).await
    {
        tracing::debug!("ios_cd {udid}: retry unmount legacy DDI ignored error: {e}");
    }
    Box::pin(
        Box::pin(connect_cryptexd(handle, handshake))
            .await
            .map_err(map_device_err)?
            .install(install_request(assets, im4m, props)),
    )
    .await
    .map_err(map_device_err)
}
