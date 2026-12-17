//! Relaying TCP clients to a port on the iPhone, a bounded number at a time.

use idevice::provider::IdeviceProvider;
use std::sync::Arc;
use std::time::Duration;
use tokio::io::copy_bidirectional;
use tokio::net::TcpListener;
use tokio::sync::Semaphore;

#[cfg(target_os = "macos")]
fn configure_tcp_keepalive(stream: &tokio::net::TcpStream) {
    use std::os::fd::AsRawFd;
    let fd = stream.as_raw_fd();
    let enable: libc::c_int = 1;
    let idle_secs: libc::c_int = 30;
    let interval_secs: libc::c_int = 10;
    let count: libc::c_int = 3;
    #[expect(clippy::cast_possible_truncation, reason = "size_of::<c_int>() is 4")]
    let len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `fd` is an open TCP socket owned by `stream`, and each option
    // value is a stack `c_int` of length `size_of::<libc::c_int>()`.
    unsafe {
        for (name, level, opt, val) in [
            ("SO_KEEPALIVE", libc::SOL_SOCKET, libc::SO_KEEPALIVE, enable),
            (
                "TCP_KEEPALIVE",
                libc::IPPROTO_TCP,
                libc::TCP_KEEPALIVE,
                idle_secs,
            ),
            (
                "TCP_KEEPINTVL",
                libc::IPPROTO_TCP,
                libc::TCP_KEEPINTVL,
                interval_secs,
            ),
            ("TCP_KEEPCNT", libc::IPPROTO_TCP, libc::TCP_KEEPCNT, count),
        ] {
            if libc::setsockopt(fd, level, opt, (&raw const val).cast(), len) != 0 {
                tracing::warn!(
                    "share-ios: setsockopt({name}) failed: {}",
                    std::io::Error::last_os_error()
                );
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn configure_tcp_keepalive(_stream: &tokio::net::TcpStream) {}

pub(super) async fn forward_loop(
    listener: TcpListener,
    provider: Arc<dyn IdeviceProvider>,
    device_port: u16,
    permits: Arc<Semaphore>,
    connect_timeout: Duration,
) {
    let mut accept_backoff = Duration::from_millis(50);
    loop {
        match listener.accept().await {
            Ok((mut client, peer_addr)) => {
                accept_backoff = Duration::from_millis(50);
                let Ok(permit) = permits.clone().try_acquire_owned() else {
                    tracing::warn!("share-ios: connection limit reached; dropping {peer_addr}");
                    continue;
                };
                if let Err(err) = client.set_nodelay(true) {
                    tracing::warn!(
                        "share-ios: failed to enable TCP_NODELAY for {peer_addr}: {err}"
                    );
                }
                configure_tcp_keepalive(&client);
                let provider = provider.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    let idev = match tokio::time::timeout(
                        connect_timeout,
                        provider.connect(device_port),
                    )
                    .await
                    {
                        Ok(Ok(idev)) => idev,
                        Ok(Err(err)) => {
                            tracing::warn!(
                                "share-ios: device:{device_port} connect failed for {peer_addr}: {err}"
                            );
                            return;
                        }
                        Err(_) => {
                            tracing::warn!(
                                "share-ios: device:{device_port} connect timed out after {}ms for {peer_addr}",
                                connect_timeout.as_millis()
                            );
                            return;
                        }
                    };
                    let Some(mut sock) = idev.get_socket() else {
                        tracing::warn!(
                            "share-ios: device:{device_port} returned no socket for {peer_addr}"
                        );
                        return;
                    };
                    if let Err(err) = copy_bidirectional(&mut client, sock.as_mut()).await {
                        tracing::debug!(
                            "share-ios: relay closed for {peer_addr} -> device:{device_port}: {err}"
                        );
                    }
                });
            }
            Err(err) => {
                tracing::warn!(
                    "share-ios: accept error on device:{device_port} listener: {err}; backing off {}ms",
                    accept_backoff.as_millis()
                );
                tokio::time::sleep(accept_backoff).await;
                accept_backoff = (accept_backoff * 2).min(Duration::from_secs(1));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::test_support::LoopbackMockProvider;
    use super::*;
    use crate::phone::runtime;
    use agent_screen_model::remote_phone::DEFAULT_WDA_PORT;
    use std::time::Instant;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;
    #[test]
    fn forward_loop_enforces_semaphore_cap_connect_timeout_and_cancellation() {
        runtime::rt().block_on(async {
            // 1. Echo relay + Semaphore(1) enforcement.
            let backend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let backend_addr = backend.local_addr().unwrap();
            let backend_task = tokio::spawn(async move {
                while let Ok((mut s, _)) = backend.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 64];
                        loop {
                            match s.read(&mut buf).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => {
                                    if s.write_all(&buf[..n]).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                    });
                }
            });

            let frontend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let frontend_addr = frontend.local_addr().unwrap();
            let provider: Arc<dyn IdeviceProvider> = Arc::new(LoopbackMockProvider {
                target: backend_addr,
                delay: Duration::ZERO,
            });
            let permits = Arc::new(Semaphore::new(1));
            let fwd_task = tokio::spawn(forward_loop(
                frontend,
                provider,
                DEFAULT_WDA_PORT,
                permits.clone(),
                Duration::from_secs(2),
            ));

            // Client 1 occupies the single permit.
            let mut c1 = TcpStream::connect(frontend_addr).await.unwrap();
            c1.write_all(b"ping").await.unwrap();
            let mut resp = [0u8; 4];
            c1.read_exact(&mut resp).await.unwrap();
            assert_eq!(&resp, b"ping");

            // Client 2 arrives while permit is held -> dropped cleanly (EOF/reset).
            let mut c2 = TcpStream::connect(frontend_addr).await.unwrap();
            let mut tmp = [0u8; 8];
            let res = tokio::time::timeout(Duration::from_secs(1), c2.read(&mut tmp))
                .await
                .unwrap();
            assert!(
                matches!(res, Ok(0) | Err(_)),
                "second client should be rejected at semaphore cap, got {res:?}"
            );

            // Dropping client 1 releases the permit so client 3 succeeds.
            drop(c1);
            let wait_deadline = Instant::now() + Duration::from_secs(1);
            while permits.available_permits() == 0 && Instant::now() < wait_deadline {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert_eq!(permits.available_permits(), 1);
            let mut c3 = TcpStream::connect(frontend_addr).await.unwrap();
            c3.write_all(b"pong").await.unwrap();
            c3.read_exact(&mut resp).await.unwrap();
            assert_eq!(&resp, b"pong");

            fwd_task.abort();
            backend_task.abort();

            // 2. Connect timeout drops hung provider quickly.
            let slow_frontend = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let slow_addr = slow_frontend.local_addr().unwrap();
            let slow_provider: Arc<dyn IdeviceProvider> = Arc::new(LoopbackMockProvider {
                target: backend_addr,
                delay: Duration::from_secs(5),
            });
            let slow_task = tokio::spawn(forward_loop(
                slow_frontend,
                slow_provider,
                DEFAULT_WDA_PORT,
                Arc::new(Semaphore::new(4)),
                Duration::from_millis(80),
            ));
            let mut slow_client = TcpStream::connect(slow_addr).await.unwrap();
            let started = Instant::now();
            let res = tokio::time::timeout(Duration::from_secs(2), slow_client.read(&mut tmp))
                .await
                .unwrap();
            assert!(matches!(res, Ok(0) | Err(_)));
            assert!(started.elapsed() < Duration::from_secs(1));
            slow_task.abort();
        });
    }
}
