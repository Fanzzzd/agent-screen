//! usbmuxd providers bound to one USB iPhone, cached per topology epoch and
//! refreshed when usbmuxd renumbers the device after a replug.

use super::scan::select_usb_device_for_udid;
use super::topology;
use idevice::provider::{IdeviceProvider, UsbmuxdProvider};
use idevice::usbmuxd::UsbmuxdAddr;
use idevice::{Idevice, IdeviceError, pairing_file::PairingFile};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

pub(super) fn usbmuxd_addr() -> UsbmuxdAddr {
    match UsbmuxdAddr::from_env_var() {
        Ok(addr) => addr,
        Err(err) => {
            log::warn!(
                "ios_usb: invalid USBMUXD_SOCKET_ADDRESS ({err}); falling back to default usbmuxd socket"
            );
            UsbmuxdAddr::default()
        }
    }
}

async fn query_usb_provider_at(
    addr: &UsbmuxdAddr,
    udid: &str,
    timeout: Duration,
) -> Result<Arc<UsbmuxdProvider>, String> {
    let mut mux = tokio::time::timeout(timeout, addr.connect(0))
        .await
        .map_err(|_| "usbmuxd connect timed out".to_string())?
        .map_err(|e| format!("usbmuxd connect failed: {e}"))?;
    let devices = tokio::time::timeout(timeout, mux.get_devices())
        .await
        .map_err(|_| "usbmuxd list devices timed out".to_string())?
        .map_err(|e| format!("usbmuxd list devices failed: {e}"))?;
    let dev = select_usb_device_for_udid(devices, udid)
        .ok_or_else(|| format!("iPhone {udid} is not connected over USB"))?;
    Ok(Arc::new(dev.to_provider(addr.clone(), "agent-screen")))
}

/// The cached provider for `udid` (and `true`), or a fresh one (and `false`).
async fn usb_provider_for_cached(
    udid: &str,
    timeout: Duration,
) -> Result<(Arc<UsbmuxdProvider>, UsbmuxdAddr, bool), String> {
    let addr = usbmuxd_addr();
    let epoch_before = match topology::cached_provider(udid) {
        Ok(cached) => {
            let addr = cached.addr.clone();
            return Ok((cached, addr, true));
        }
        Err(epoch) => epoch,
    };
    let fresh = query_usb_provider_at(&addr, udid, timeout).await?;
    topology::cache_provider(udid, epoch_before, Arc::clone(&fresh));
    Ok((fresh, addr, false))
}

/// Resolve a cached (per topology epoch) or fresh `UsbmuxdProvider` bound to
/// USB iPhone `udid`, picking the highest `device_id` when `usbmuxd`
/// momentarily reports a stale entry after rapid unplug/replug.
pub(crate) async fn usb_provider_for(
    udid: &str,
    timeout: Duration,
) -> Result<Arc<UsbmuxdProvider>, String> {
    let (provider, _, _) = usb_provider_for_cached(udid, timeout).await?;
    Ok(provider)
}

/// A provider for `udid` that re-resolves the device once when a connect
/// fails on a stale cached `device_id`.
pub(crate) async fn reconnecting_usb_provider(
    udid: &str,
    timeout: Duration,
) -> Result<Arc<dyn IdeviceProvider>, String> {
    let (provider, addr, from_cache) = usb_provider_for_cached(udid, timeout).await?;
    Ok(Arc::new(CachedUsbProvider {
        udid: udid.to_string(),
        addr,
        timeout,
        current: Arc::new(Mutex::new(provider)),
        from_cache,
    }))
}

#[derive(Debug)]
struct CachedUsbProvider {
    udid: String,
    addr: UsbmuxdAddr,
    timeout: Duration,
    current: Arc<Mutex<Arc<UsbmuxdProvider>>>,
    from_cache: bool,
}

impl IdeviceProvider for CachedUsbProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let udid = self.udid.clone();
        let addr = self.addr.clone();
        let timeout = self.timeout;
        let current = Arc::clone(&self.current);
        let from_cache = self.from_cache;
        Box::pin(async move {
            let initial = Arc::clone(&current.lock().unwrap_or_else(PoisonError::into_inner));
            let err = match initial.connect(port).await {
                Ok(idev) => return Ok(idev),
                Err(err) => err,
            };
            let is_conn_refused = matches!(
                err,
                IdeviceError::Usbmuxd(idevice::usbmuxd::errors::UsbmuxdError::ConnectionRefused)
            );
            if !from_cache && is_conn_refused {
                return Err(err);
            }
            let epoch_before = topology::invalidate_provider(&udid);
            let fresh = match query_usb_provider_at(&addr, &udid, timeout).await {
                Ok(fresh) => fresh,
                Err(refresh_err) => {
                    log::warn!(
                        "ios_usb {udid}: usbmuxd connect on port {port} failed ({err}); provider refresh also failed ({refresh_err})"
                    );
                    return Err(err);
                }
            };
            topology::cache_provider(&udid, epoch_before, Arc::clone(&fresh));
            let same_device = fresh.device_id == initial.device_id;
            *current.lock().unwrap_or_else(PoisonError::into_inner) = Arc::clone(&fresh);
            if is_conn_refused && same_device {
                return Err(err);
            }
            if same_device {
                log::warn!(
                    "ios_usb {udid}: usbmuxd connect on port {port} failed ({err}); retrying on device_id {}",
                    fresh.device_id
                );
            } else {
                log::info!(
                    "ios_usb {udid}: usbmuxd device_id updated {} -> {} after connect error ({err}); retrying port {port}",
                    initial.device_id,
                    fresh.device_id
                );
            }
            fresh.connect(port).await
        })
    }

    #[expect(
        clippy::unnecessary_literal_bound,
        reason = "the IdeviceProvider signature borrows from self"
    )]
    fn label(&self) -> &str {
        "agent-screen"
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let provider = Arc::clone(&self.current.lock().unwrap_or_else(PoisonError::into_inner));
        provider.get_pairing_file()
    }
}
