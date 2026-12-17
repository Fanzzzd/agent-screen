//! A USB iPhone provider that finds the phone again after it is unplugged and replugged.

use agent_screen_model::wda::normalize_udid;
use idevice::pairing_file::PairingFile;
use idevice::provider::IdeviceProvider;
use idevice::usbmuxd::{Connection, UsbmuxdAddr};
use idevice::{Idevice, IdeviceError};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;

type ProviderFuture =
    Pin<Box<dyn Future<Output = Result<Arc<dyn IdeviceProvider>, IdeviceError>> + Send>>;
type ResolveProviderFn = Arc<dyn Fn() -> ProviderFuture + Send + Sync>;

struct CachedProvider {
    epoch: u64,
    provider: Arc<dyn IdeviceProvider>,
}

/// Wraps a USB `UsbmuxdProvider` keyed by normalized UDID: tries the cached
/// provider first, and on connect error re-queries `usbmuxd` once (updating
/// the cached provider) so unplug/replug recovers seamlessly when usbmuxd
/// assigns a new numeric `DeviceID`.
pub(super) struct ReconnectingUsbProvider {
    label: String,
    cached: Arc<RwLock<CachedProvider>>,
    resolve: ResolveProviderFn,
    connect_timeout: Duration,
}

impl ReconnectingUsbProvider {
    pub(super) fn new(
        label: impl Into<String>,
        initial: Arc<dyn IdeviceProvider>,
        connect_timeout: Duration,
        resolve: ResolveProviderFn,
    ) -> Self {
        Self {
            label: label.into(),
            cached: Arc::new(RwLock::new(CachedProvider {
                epoch: 0,
                provider: initial,
            })),
            resolve,
            connect_timeout,
        }
    }
}

impl std::fmt::Debug for ReconnectingUsbProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReconnectingUsbProvider")
            .field("label", &self.label)
            .field("connect_timeout", &self.connect_timeout)
            .finish_non_exhaustive()
    }
}

async fn connect_with_timeout(
    provider: &dyn IdeviceProvider,
    port: u16,
    timeout: Duration,
) -> Result<Idevice, IdeviceError> {
    tokio::time::timeout(timeout, provider.connect(port))
        .await
        .map_err(|_| {
            IdeviceError::Socket(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "connect to device:{port} timed out after {}ms",
                    timeout.as_millis()
                ),
            ))
        })?
}

impl IdeviceProvider for ReconnectingUsbProvider {
    fn connect(
        &self,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let cached = self.cached.clone();
        let resolve = self.resolve.clone();
        let timeout = self.connect_timeout;
        Box::pin(async move {
            let (epoch, first) = {
                let g = cached.read().await;
                (g.epoch, g.provider.clone())
            };
            match connect_with_timeout(first.as_ref(), port, timeout).await {
                Ok(idev) => Ok(idev),
                Err(first_err) => {
                    // If another task already refreshed the cached provider
                    // while our first connect failed, reuse it before hitting
                    // usbmuxd again.
                    let already_refreshed = {
                        let g = cached.read().await;
                        (g.epoch != epoch).then(|| g.provider.clone())
                    };
                    if let Some(updated) = already_refreshed {
                        return connect_with_timeout(updated.as_ref(), port, timeout).await;
                    }
                    tracing::warn!(
                        "share-ios: device:{port} connect failed ({first_err}); re-querying usbmuxd"
                    );
                    let fresh = match tokio::time::timeout(timeout, resolve()).await {
                        Ok(Ok(p)) => p,
                        Ok(Err(err)) => {
                            tracing::warn!("share-ios: usbmuxd re-lookup failed: {err}");
                            return Err(first_err);
                        }
                        Err(_) => {
                            tracing::warn!("share-ios: usbmuxd re-lookup timed out");
                            return Err(first_err);
                        }
                    };
                    {
                        let mut g = cached.write().await;
                        if g.epoch == epoch {
                            g.epoch = g.epoch.wrapping_add(1);
                            g.provider = fresh.clone();
                        }
                    }
                    connect_with_timeout(fresh.as_ref(), port, timeout).await
                }
            }
        })
    }

    fn label(&self) -> &str {
        &self.label
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        let cached = self.cached.clone();
        let resolve = self.resolve.clone();
        let timeout = self.connect_timeout;
        Box::pin(async move {
            let (epoch, first) = {
                let g = cached.read().await;
                (g.epoch, g.provider.clone())
            };
            let first_err = match tokio::time::timeout(timeout, first.get_pairing_file()).await {
                Ok(Ok(pf)) => return Ok(pf),
                Ok(Err(e)) => e,
                Err(_) => IdeviceError::Socket(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "get_pairing_file timed out",
                )),
            };
            let already_refreshed = {
                let g = cached.read().await;
                (g.epoch != epoch).then(|| g.provider.clone())
            };
            if let Some(updated) = already_refreshed {
                return updated.get_pairing_file().await;
            }
            tracing::warn!("share-ios: get_pairing_file failed ({first_err}); re-querying usbmuxd");
            let fresh = match tokio::time::timeout(timeout, resolve()).await {
                Ok(Ok(p)) => p,
                Ok(Err(err)) => {
                    tracing::warn!("share-ios: usbmuxd re-lookup for pairing file failed: {err}");
                    return Err(first_err);
                }
                Err(_) => {
                    tracing::warn!("share-ios: usbmuxd re-lookup for pairing file timed out");
                    return Err(first_err);
                }
            };
            {
                let mut g = cached.write().await;
                if g.epoch == epoch {
                    g.epoch = g.epoch.wrapping_add(1);
                    g.provider = fresh.clone();
                }
            }
            fresh.get_pairing_file().await
        })
    }
}

pub(super) async fn resolve_usb_provider_by_udid(
    addr: UsbmuxdAddr,
    norm_udid: String,
) -> Result<Arc<dyn IdeviceProvider>, IdeviceError> {
    let mut mux = addr.connect(0).await?;
    let devices = mux.get_devices().await?;
    let dev = devices
        .into_iter()
        .filter(|d| d.connection_type == Connection::Usb && normalize_udid(&d.udid) == norm_udid)
        .max_by_key(|d| d.device_id)
        .ok_or(IdeviceError::DeviceNotFound)?;
    Ok(Arc::new(dev.to_provider(addr, "agent-screen-share")))
}

#[cfg(test)]
mod tests {
    use super::super::test_support::{FailingProvider, LoopbackMockProvider};
    use super::*;
    use crate::phone::runtime;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    #[test]
    fn reconnecting_usb_provider_requeries_once_and_caches_new_device() {
        runtime::rt().block_on(async {
            let echo_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let echo_addr = echo_listener.local_addr().unwrap();
            let accept_task = tokio::spawn(async move {
                for _ in 0..2 {
                    let (mut sock, _) = echo_listener.accept().await.unwrap();
                    sock.write_all(b"ok").await.ok();
                }
            });

            let resolve_calls = Arc::new(AtomicUsize::new(0));
            let calls_clone = resolve_calls.clone();
            let provider = ReconnectingUsbProvider::new(
                "test-replug",
                Arc::new(FailingProvider),
                Duration::from_secs(2),
                Arc::new(move || {
                    calls_clone.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async move {
                        Ok(Arc::new(LoopbackMockProvider {
                            target: echo_addr,
                            delay: Duration::ZERO,
                        }) as Arc<dyn IdeviceProvider>)
                    })
                }),
            );

            // First connect fails on stale FailingProvider -> resolves once -> connects.
            let idev1 = provider.connect(8100).await.unwrap();
            assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);
            let mut s1 = idev1.get_socket().unwrap();
            let mut buf = [0u8; 2];
            s1.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ok");

            // Second connect reuses cached refreshed provider with no extra lookup.
            let idev2 = provider.connect(8100).await.unwrap();
            assert_eq!(resolve_calls.load(Ordering::SeqCst), 1);
            let mut s2 = idev2.get_socket().unwrap();
            s2.read_exact(&mut buf).await.unwrap();
            assert_eq!(&buf, b"ok");

            accept_task.await.unwrap();
        });
    }
}
