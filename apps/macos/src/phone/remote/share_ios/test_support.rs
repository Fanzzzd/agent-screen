//! Stand-in `IdeviceProvider`s for the share-ios tests.

use idevice::pairing_file::PairingFile;
use idevice::provider::IdeviceProvider;
use idevice::{Idevice, IdeviceError};
use std::future::Future;
use std::net::SocketAddr;
use std::pin::Pin;
use std::time::Duration;
use tokio::net::TcpStream;

#[derive(Debug)]
pub(super) struct FailingProvider;

impl IdeviceProvider for FailingProvider {
    fn connect(
        &self,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::DeviceNotFound) })
    }

    fn label(&self) -> &'static str {
        "failing-mock"
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::DeviceNotFound) })
    }
}

#[derive(Debug)]
pub(super) struct LoopbackMockProvider {
    pub(super) target: SocketAddr,
    pub(super) delay: Duration,
}

impl IdeviceProvider for LoopbackMockProvider {
    fn connect(
        &self,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Idevice, IdeviceError>> + Send>> {
        let target = self.target;
        let delay = self.delay;
        Box::pin(async move {
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            let stream = TcpStream::connect(target).await?;
            Ok(Idevice::new(Box::new(stream), "loopback-mock"))
        })
    }

    fn label(&self) -> &'static str {
        "loopback-mock"
    }

    fn get_pairing_file(
        &self,
    ) -> Pin<Box<dyn Future<Output = Result<PairingFile, IdeviceError>> + Send>> {
        Box::pin(async { Err(IdeviceError::NoEstablishedConnection) })
    }
}
