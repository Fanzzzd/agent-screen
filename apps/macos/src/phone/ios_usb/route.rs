use super::{
    ResolvedPort, Tunnel, WdaState, capture::STATUS_TIMEOUT, parse_local_port,
    resolve_or_spawn_tunnel, spawn_verified_tunnel, state, wda_get_for,
};
use std::sync::Mutex;
use std::time::Duration;

/// Resolve the session route, starting a verified per-UDID tunnel if necessary.
pub(super) fn resolve_wda_port(udid: &str) -> Option<ResolvedPort> {
    let env_port = std::env::var("AGENTSCREEN_WDA_URL")
        .ok()
        .and_then(|url| parse_local_port(&url));
    resolve_with(
        state(),
        udid,
        env_port,
        |route, timeout| wda_get_for(udid, route, "/status", timeout).is_ok(),
        || spawn_verified_tunnel(state(), udid, false),
    )
}

fn resolve_with(
    state: &Mutex<WdaState>,
    udid: &str,
    env_port: Option<u16>,
    status: impl FnOnce(ResolvedPort, Duration) -> bool,
    spawn: impl FnOnce() -> Option<Tunnel>,
) -> Option<ResolvedPort> {
    resolve_or_spawn_tunnel(
        state,
        udid,
        false,
        env_port,
        true,
        |route| status(route, STATUS_TIMEOUT),
        spawn,
    )
}

#[cfg(test)]
mod tests {
    use super::super::{DEFAULT_WDA_PORT, http_request_for};
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn usb_attach_selects_a_slow_default_route_without_iproxy() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut lines = BufReader::new(&stream).lines();
            assert_eq!(lines.next().unwrap().unwrap(), "GET /status HTTP/1.1");
            while !lines.next().unwrap().unwrap().is_empty() {}
            std::thread::sleep(Duration::from_millis(800));
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}")
                .unwrap();
        });
        let mut state = WdaState::default();
        state.publish_connected_udids(1, ["A".into()].into());
        let state = Mutex::new(state);
        let selected = resolve_with(
            &state,
            "A",
            None,
            |route, timeout| {
                assert_eq!(route.port, DEFAULT_WDA_PORT);
                // Keep the real shared-port checks but leave the user's 8100 alone.
                http_request_for(
                    &state,
                    "A",
                    ResolvedPort { port, ..route },
                    "GET",
                    "/status",
                    None,
                    timeout,
                )
                .is_ok()
            },
            || None,
        );
        assert_eq!(selected.map(|r| r.port), Some(DEFAULT_WDA_PORT));
        server.join().unwrap();
    }
}
