//! TCP to a remote phone, through EraMesh's SOCKS5 proxy when EraMesh runs in System Proxy mode.

use super::endpoints::current_mesh;
use agent_screen_model::remote_phone::{
    MeshNetwork, classify_host_network, classify_socks5_reply, encode_socks5_connect_request,
    eramesh_socks5_proxy_for as select_eramesh_socks5_proxy,
};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// Return the local EraMesh SOCKS5 proxy address to dial `host` through when
/// EraMesh runs in System Proxy mode without an active kernel TUN route.
/// Refreshes the mesh snapshot lazily once if cold (for example during
/// background phone discovery before Add Device has been opened).
pub(crate) fn eramesh_socks5_proxy_for(host: &str) -> Option<String> {
    if classify_host_network(host) != MeshNetwork::EraMesh {
        return None;
    }
    let mesh = current_mesh();
    select_eramesh_socks5_proxy(host, &mesh).map(ToOwned::to_owned)
}

/// Dial `(host, port)` over RFC 1928 SOCKS5 no-auth `CONNECT` through `proxy_addr`.
pub(crate) async fn connect_via_socks5(
    proxy_addr: &str,
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let req = encode_socks5_connect_request(host, port)?;
    let proxy = proxy_addr.to_string();
    let host_owned = host.to_string();
    tokio::time::timeout(timeout, async move {
        let mut stream = TcpStream::connect(&proxy)
            .await
            .map_err(|e| format!("EraMesh local proxy {proxy} is unreachable: {e}"))?;
        if let Err(err) = stream.set_nodelay(true) {
            tracing::warn!("remote: failed to enable TCP_NODELAY on SOCKS5 proxy {proxy}: {err}");
        }
        // SOCKS5 greeting: VER=5, NMETHODS=1, NO AUTHENTICATION (0x00).
        stream
            .write_all(&[0x05, 0x01, 0x00])
            .await
            .map_err(|e| format!("EraMesh proxy handshake write failed: {e}"))?;
        let mut method_rep = [0u8; 2];
        stream
            .read_exact(&mut method_rep)
            .await
            .map_err(|e| format!("EraMesh proxy handshake read failed: {e}"))?;
        if method_rep[0] != 0x05 || method_rep[1] != 0x00 {
            return Err(format!(
                "EraMesh proxy {proxy} rejected SOCKS5 no-auth (reply {:02x} {:02x})",
                method_rep[0], method_rep[1]
            ));
        }
        stream
            .write_all(&req)
            .await
            .map_err(|e| format!("EraMesh proxy connect request failed: {e}"))?;
        let mut hdr = [0u8; 4];
        stream
            .read_exact(&mut hdr)
            .await
            .map_err(|e| format!("EraMesh proxy connect reply failed: {e}"))?;
        if hdr[0] != 0x05 {
            return Err(format!(
                "EraMesh proxy {proxy} returned invalid SOCKS5 version {:#04x}",
                hdr[0]
            ));
        }
        // Drain BND.ADDR + BND.PORT before checking REP so framing is exact.
        let addr_len = match hdr[3] {
            0x01 => 4usize,
            0x04 => 16usize,
            0x03 => {
                let mut len = [0u8; 1];
                stream
                    .read_exact(&mut len)
                    .await
                    .map_err(|e| format!("EraMesh proxy reply domain len failed: {e}"))?;
                len[0] as usize
            }
            other => {
                return Err(format!(
                    "EraMesh proxy returned unsupported address type {other:#04x}"
                ));
            }
        };
        let mut tail = vec![0u8; addr_len + 2];
        stream
            .read_exact(&mut tail)
            .await
            .map_err(|e| format!("EraMesh proxy reply address read failed: {e}"))?;
        if hdr[1] != 0x00 {
            return Err(classify_socks5_reply(hdr[1], &host_owned, port));
        }
        Ok(stream)
    })
    .await
    .map_err(|_| format!("Timed out connecting to {host}:{port} via EraMesh proxy {proxy_addr}."))?
}

/// Dial `(host, port)` directly, or automatically via EraMesh's local SOCKS5
/// proxy when EraMesh is in System Proxy mode without a kernel TUN route.
pub(crate) async fn connect_tcp_maybe_proxy(
    host: &str,
    port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    if let Some(proxy_addr) = eramesh_socks5_proxy_for(host) {
        return connect_via_socks5(&proxy_addr, host, port, timeout).await;
    }
    let stream = tokio::time::timeout(timeout, TcpStream::connect((host, port)))
        .await
        .map_err(|_| format!("Timed out connecting to {host}:{port}."))?
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::ConnectionRefused => format!(
                "Reached {host}, but port {port} refused (start WebDriverAgent or AgentScreen share-ios on the remote side)."
            ),
            std::io::ErrorKind::HostUnreachable | std::io::ErrorKind::NetworkUnreachable => {
                format!("Host {host} is unreachable (check Tailscale or EraMesh connection).")
            }
            _ => format!("TCP connect to {host}:{port} failed: {err}"),
        })?;
    if let Err(err) = stream.set_nodelay(true) {
        tracing::warn!("remote: failed to enable TCP_NODELAY on {host}:{port}: {err}");
    }
    Ok(stream)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::phone::runtime;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    #[test]
    fn connect_via_socks5_handles_success_host_unreachable_and_refused() {
        runtime::rt().block_on(async {
            async fn spawn_mock_socks5(reply_code: u8) -> (String, tokio::task::JoinHandle<()>) {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let addr = listener.local_addr().unwrap().to_string();
                let task = tokio::spawn(async move {
                    let (mut sock, _) = listener.accept().await.unwrap();
                    let mut greet = [0u8; 3];
                    sock.read_exact(&mut greet).await.unwrap();
                    assert_eq!(greet, [0x05, 0x01, 0x00]);
                    sock.write_all(&[0x05, 0x00]).await.unwrap();
                    let mut req_hdr = [0u8; 4];
                    sock.read_exact(&mut req_hdr).await.unwrap();
                    assert_eq!(&req_hdr[..3], &[0x05, 0x01, 0x00]);
                    let extra = match req_hdr[3] {
                        0x01 => 4 + 2,
                        0x04 => 16 + 2,
                        0x03 => {
                            let mut n = [0u8; 1];
                            sock.read_exact(&mut n).await.unwrap();
                            n[0] as usize + 2
                        }
                        _ => panic!("unexpected atyp"),
                    };
                    let mut rest = vec![0u8; extra];
                    sock.read_exact(&mut rest).await.unwrap();
                    sock.write_all(&[0x05, reply_code, 0x00, 0x01, 0, 0, 0, 0, 0, 0])
                        .await
                        .unwrap();
                    if reply_code == 0x00 {
                        let mut buf = [0u8; 4];
                        if sock.read_exact(&mut buf).await.is_ok() {
                            sock.write_all(&buf).await.ok();
                        }
                    }
                });
                (addr, task)
            }

            let (ok_proxy, ok_task) = spawn_mock_socks5(0x00).await;
            let mut stream =
                connect_via_socks5(&ok_proxy, "iphone.mesh", 8100, Duration::from_secs(2))
                    .await
                    .unwrap();
            stream.write_all(b"ping").await.unwrap();
            let mut echo = [0u8; 4];
            stream.read_exact(&mut echo).await.unwrap();
            assert_eq!(&echo, b"ping");
            ok_task.await.ok();

            let (unreach_proxy, unreach_task) = spawn_mock_socks5(0x04).await;
            let err4 = connect_via_socks5(
                &unreach_proxy,
                "10.223.179.181",
                8100,
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(err4.contains("Mesh LAN"), "unexpected 0x04 error: {err4}");
            unreach_task.await.ok();

            let (refused_proxy, refused_task) = spawn_mock_socks5(0x05).await;
            let err5 = connect_via_socks5(
                &refused_proxy,
                "10.223.136.171",
                8100,
                Duration::from_secs(2),
            )
            .await
            .unwrap_err();
            assert!(
                err5.contains("port 8100 refused"),
                "unexpected 0x05 error: {err5}"
            );
            refused_task.await.ok();
        });
    }
}
