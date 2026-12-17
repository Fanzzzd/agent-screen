//! The userspace tunnel to one phone: `CoreDeviceProxy` + `jktcp`
//! (`mss = 1440`) with a completed RSD handshake.

use super::super::ddi::DdiOpError;
use super::super::pair;
use agent_screen_model::ios_coredevice::CdFailure;
use idevice::provider::{RsdProvider, UsbmuxdProvider};
use idevice::services::core_device_proxy::CoreDeviceProxy;
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use idevice::{IdeviceError, IdeviceService};

/// Phase 1 Fact #1 (NON-NEGOTIABLE): upstream `idevice` defaults MSS to `mtu - 60 = 15940`,
/// which causes 17.2 MB `cryptexd` uploads to time out silently. `1440` completes in 630 ms.
pub(crate) const TUNNEL_MSS: usize = 1440;

/// An open `CoreDeviceProxy` + `jktcp` (`mss = 1440`) userspace tunnel with completed RSD handshake.
pub(crate) struct TunnelConn {
    pub provider: UsbmuxdProvider,
    pub host_ip: String,
    pub peer_ip: String,
    #[expect(dead_code, reason = "kept from the RSD handshake for diagnostics")]
    pub rsd_port: u16,
    pub handle: AdapterHandle,
    pub handshake: RsdHandshake,
}

impl TunnelConn {
    pub(crate) async fn close(mut self) {
        if let Err(err) = self.handle.close().await {
            tracing::debug!(
                "ios_cd {}: tunnel close returned error: {err}",
                self.provider.udid
            );
        }
    }
}

/// Open a fresh `CoreDeviceProxy` + `jktcp` (`mss = 1440`) tunnel and run `RsdHandshake`.
pub(crate) async fn open_tunnel(udid: &str) -> Result<TunnelConn, DdiOpError> {
    let provider = pair::provider_for_udid(udid).await.map_err(|e| match e {
        IdeviceError::DeviceNotFound => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("USB iPhone {udid} not found in usbmuxd"),
        }),
        other => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("usbmuxd lookup failed: {other}"),
        }),
    })?;

    let proxy = CoreDeviceProxy::connect(&provider)
        .await
        .map_err(map_tunnel_err)?;
    let info = proxy.tunnel_info().clone();
    let mut adapter = proxy.create_software_tunnel().map_err(|e| {
        DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("create_software_tunnel failed: {e}"),
        })
    })?;
    // Phase 1 Fact #1: MUST clamp MSS to 1440 on EVERY userspace tunnel.
    adapter.set_mss(TUNNEL_MSS);

    let mut handle = adapter.to_async_handle();
    let rsd_stream = handle
        .connect_to_service_port(info.server_rsd_port)
        .await
        .map_err(map_tunnel_err)?;
    let handshake = Box::pin(RsdHandshake::new(rsd_stream))
        .await
        .map_err(map_tunnel_err)?;

    Ok(TunnelConn {
        provider,
        host_ip: info.client_address,
        peer_ip: info.server_address,
        rsd_port: info.server_rsd_port,
        handle,
        handshake,
    })
}

fn map_tunnel_err(err: IdeviceError) -> DdiOpError {
    match err {
        IdeviceError::DeviceLocked | IdeviceError::PasswordProtected => DdiOpError::Locked,
        IdeviceError::DeveloperModeNotEnabled => DdiOpError::DeveloperModeOff,
        other => DdiOpError::Failure(CdFailure::UsbLost {
            detail: format!("CoreDevice tunnel failed: {other}"),
        }),
    }
}
