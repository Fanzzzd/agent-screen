use super::*;
use crate::phone::runtime::rt;
use crate::phone::wda::state::http_conn_slot;
use crate::phone::wda::test_support::{
    read_http_request, read_http_request_with_headers, remote_test_phone, tcp_provider,
    write_json_reply,
};
use agent_screen_model::remote_phone::DEFAULT_MJPEG_PORT;
use idevice::services::wda::{WdaClient, WdaPorts};
use std::io::Write;
use std::net::TcpListener;
use std::sync::Arc;
use std::time::Instant;

#[test]
fn keep_alive_wda_response_completes_immediately_without_waiting_for_eof() {
    // Reproduces real Appium WDA 16.x behavior: responds with HTTP/1.1 +
    // Content-Length and holds the socket open despite `Connection: close`.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        read_http_request(&mut conn);
        let body = br#"{"value":{"ready":true},"sessionId":"abc"}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n",
            body.len()
        );
        conn.write_all(resp.as_bytes()).unwrap();
        conn.write_all(body).unwrap();
        conn.flush().unwrap();
        hold_rx.recv_timeout(Duration::from_secs(5)).ok();
    });

    let ports = WdaPorts {
        http: port,
        mjpeg: DEFAULT_MJPEG_PORT,
    };
    let provider = tcp_provider("test-wda");
    let started = Instant::now();
    let val = rt()
        .block_on(
            WdaClient::new(&provider)
                .with_ports(ports)
                .with_timeout(Duration::from_secs(2))
                .status(),
        )
        .expect("idevice WdaClient must not time out on keep-alive WDA response");
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "should complete immediately on Content-Length, took {:?}",
        started.elapsed()
    );
    assert_eq!(val["sessionId"], "abc");
    hold_tx.send(()).ok();
    server.join().unwrap();
}

#[test]
fn raw_wda_json_handles_chunked_trailing_bytes_and_error_bodies() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (hold_tx, hold_rx) = std::sync::mpsc::channel::<()>();
    let server = std::thread::spawn(move || {
        // 1) Chunked response on keep-alive socket (held open until hold_rx).
        let (mut c1, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut c1);
        let part1 = br#"{"value":{"#;
        let part2 = br#""ok":true}}"#;
        let chunked_raw = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{}\r\n{:x}\r\n{}\r\n0\r\n\r\n",
            part1.len(),
            std::str::from_utf8(part1).unwrap(),
            part2.len(),
            std::str::from_utf8(part2).unwrap(),
        );
        c1.write_all(chunked_raw.as_bytes()).unwrap();
        c1.flush().unwrap();

        // 2) Content-Length with trailing garbage bytes past Content-Length.
        let (mut c2, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut c2);
        let body = br#"{"value":42}"#;
        let resp = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
        c2.write_all(resp.as_bytes()).unwrap();
        c2.write_all(body).unwrap();
        c2.write_all(b"TRAILING-GARBAGE").unwrap();
        c2.flush().unwrap();

        // 3) HTTP 500 with W3C error body.
        let (mut c3, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut c3);
        write_json_reply(
            &mut c3,
            "500 Internal Server Error",
            r#"{"value":{"error":"unknown error","message":"w3c boom detail"}}"#,
        );

        // 4) HTTP 200 with non-zero JSONWP status.
        let (mut c4, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut c4);
        write_json_reply(
            &mut c4,
            "200 OK",
            r#"{"status":13,"value":{"message":"jsonwp failure"}}"#,
        );

        // 5) Oversized Content-Length (> 16 MiB cap).
        let (mut c5, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut c5);
        c5.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 20000000\r\n\r\n")
            .ok();
        c5.flush().ok();

        hold_rx.recv_timeout(Duration::from_secs(5)).ok();
        drop(c1);
    });

    let provider = tcp_provider("test-http");

    rt().block_on(async {
        let started = Instant::now();
        let chunked = raw_wda_json(
            &provider,
            port,
            "GET",
            "/status",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("chunked response must decode cleanly");
        assert_eq!(chunked["value"]["ok"], true);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "chunked keep-alive response should complete immediately"
        );

        let exact = raw_wda_json(
            &provider,
            port,
            "GET",
            "/exact",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("trailing bytes past Content-Length must be ignored");
        assert_eq!(exact["value"], 42);

        let err500 = raw_wda_json(&provider, port, "GET", "/err", None, Duration::from_secs(2))
            .await
            .expect_err("HTTP 500 must fail");
        assert_eq!(err500.status, Some(500));
        assert!(err500.message.contains("w3c boom detail"), "{err500:?}");

        let err_jsonwp = raw_wda_json(
            &provider,
            port,
            "GET",
            "/jsonwp",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect_err("non-zero JSONWP status must fail");
        assert!(
            err_jsonwp.message.contains("jsonwp failure"),
            "{err_jsonwp:?}"
        );

        let err_big = raw_wda_json(
            &provider,
            port,
            "GET",
            "/huge",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect_err("oversized Content-Length must be rejected");
        assert!(err_big.message.contains("exceeds"), "{err_big:?}");
    });
    hold_tx.send(()).ok();
    server.join().unwrap();
}

#[test]
fn raw_wda_json_rejects_malformed_content_length() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let _ = read_http_request(&mut conn);
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: nope\r\n\r\n{}")
            .ok();
        conn.flush().ok();
    });

    let provider = tcp_provider("test-bad-cl");
    let err = rt()
        .block_on(raw_wda_json(
            &provider,
            port,
            "GET",
            "/status",
            None,
            Duration::from_secs(2),
        ))
        .expect_err("malformed Content-Length must fail");
    server.join().unwrap();
    assert!(err.message.contains("Content-Length"), "{err:?}");
}

#[test]
fn http_keep_alive_pool_reuses_socket_and_reconnects_once_on_stale_eof() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let accepts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let accepts_srv = accepts.clone();

    let server = std::thread::spawn(move || {
        // Connection #1 serves two keep-alive requests, then closes (simulating idle timeout).
        let (mut conn1, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (req1, headers1, _) = read_http_request_with_headers(&mut conn1);
        assert!(req1.contains("GET /status HTTP/1.1"));
        assert!(
            headers1
                .to_ascii_lowercase()
                .contains("connection: keep-alive"),
            "expected Connection: keep-alive header, got: {headers1}"
        );
        write_json_reply(
            &mut conn1,
            "200 OK",
            r#"{"value":{"ready":true},"sessionId":"s1"}"#,
        );

        let (req2, _) = read_http_request(&mut conn1);
        assert!(req2.contains("GET /wda/screen HTTP/1.1"));
        write_json_reply(
            &mut conn1,
            "200 OK",
            r#"{"value":{"statusBarSize":{"width":390,"height":844},"scale":3}}"#,
        );
        drop(conn1);

        // Connection #2 handles the 3rd request after transparent 1-shot reconnect on EOF.
        let (mut conn2, _) = listener.accept().unwrap();
        accepts_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let (req3, _) = read_http_request(&mut conn2);
        assert!(req3.contains("GET /status HTTP/1.1"));
        write_json_reply(
            &mut conn2,
            "200 OK",
            r#"{"value":{"ready":true},"sessionId":"s1"}"#,
        );
    });

    let (info, route) = remote_test_phone(port);
    let provider = tcp_provider("test-keepalive");
    let pool = http_conn_slot(&info.serial, route, port);

    rt().block_on(async {
        let r1 = raw_wda_json_pooled(
            &provider,
            pool.as_ref(),
            port,
            "GET",
            "/status",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("first keep-alive request");
        assert_eq!(r1.get("sessionId").and_then(Value::as_str), Some("s1"));
        assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst), 1);

        let r2 = raw_wda_json_pooled(
            &provider,
            pool.as_ref(),
            port,
            "GET",
            "/wda/screen",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("second keep-alive request reuses socket");
        assert_eq!(r2["value"]["scale"].as_u64(), Some(3));
        assert_eq!(
            accepts.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "second request must reuse the first TCP connection"
        );

        // Wait briefly for server drop(conn1) FIN to arrive so the 3rd request hits EOF on pooled socket.
        tokio::time::sleep(Duration::from_millis(40)).await;
        let r3 = raw_wda_json_pooled(
            &provider,
            pool.as_ref(),
            port,
            "GET",
            "/status",
            None,
            Duration::from_secs(2),
        )
        .await
        .expect("third request must reconnect transparently once after stale EOF");
        assert_eq!(r3.get("sessionId").and_then(Value::as_str), Some("s1"));
        assert_eq!(accepts.load(std::sync::atomic::Ordering::SeqCst), 2);
    });

    server.join().unwrap();
    crate::phone::wda::stop_tunnels(&info.serial);
}
