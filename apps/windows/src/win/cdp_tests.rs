use super::*;
use crate::win::windows::parse_key_chord;
use std::io::{BufRead as _, Write as _};
use std::net::TcpListener;
use std::thread;

#[test]
fn rfc6455_accept_vector_matches_spec() {
    // RFC 6455 Section 1.3 canonical test vector.
    assert_eq!(
        websocket_accept("dGhlIHNhbXBsZSBub25jZQ=="),
        "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
    );
}

#[test]
fn loopback_ws_url_rejects_remote_hosts_and_crlf_injection() {
    assert!(parse_loopback_ws_url("ws://127.0.0.1:9222/devtools/page/1").is_ok());
    assert!(parse_loopback_ws_url("ws://localhost:9222/devtools/page/1").is_ok());
    assert!(parse_loopback_ws_url("ws://[::1]:9222/devtools/page/1").is_ok());
    assert!(matches!(
        parse_loopback_ws_url("ws://192.168.1.10:9222/devtools/page/1"),
        Err(CdpError::NonLoopback(_))
    ));
    assert!(matches!(
        parse_loopback_ws_url("ws://evil.example.com:9222/devtools/page/1"),
        Err(CdpError::NonLoopback(_))
    ));
    assert!(matches!(
        parse_loopback_ws_url("ws://127.0.0.1:9222/page\r\nX-Injected: 1"),
        Err(CdpError::InvalidUrl(_))
    ));
    assert!(matches!(
        parse_loopback_ws_url("ws://127.0.0.1:9222/page with space"),
        Err(CdpError::InvalidUrl(_))
    ));
}

#[test]
fn select_page_target_requires_unambiguous_match() {
    let targets = vec![
        CdpTarget {
            id: "1".into(),
            kind: "page".into(),
            title: "Docs A".into(),
            url: "http://localhost/a".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/1".into()),
        },
        CdpTarget {
            id: "2".into(),
            kind: "page".into(),
            title: "Docs B".into(),
            url: "http://localhost/b".into(),
            web_socket_debugger_url: Some("ws://127.0.0.1:9222/devtools/page/2".into()),
        },
    ];
    assert_eq!(
        select_page_target(&targets, Some("Docs A"), 9222)
            .unwrap()
            .id,
        "1"
    );
    assert!(matches!(
        select_page_target(&targets, Some("Unrelated Window"), 9222),
        Err(CdpError::NoTarget(9222))
    ));
    assert!(matches!(
        select_page_target(&targets, Some("Docs"), 9222),
        Err(CdpError::AmbiguousTarget(9222))
    ));
    assert!(matches!(
        select_page_target(&targets, None, 9222),
        Err(CdpError::AmbiguousTarget(9222))
    ));
}

fn accept_ws_and_send_raw(raw_frame: Vec<u8>) -> Result<Value, CdpError> {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (ws_sock, _) = listener.accept().unwrap();
        let mut writer = ws_sock.try_clone().unwrap();
        let mut reader = BufReader::new(ws_sock);
        let mut key = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-key")
            {
                key = v.trim().to_string();
            }
        }
        let accept = websocket_accept(&key);
        let up = format!(
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        );
        writer.write_all(up.as_bytes()).unwrap();
        writer.flush().unwrap();
        let _ = read_client_frame(&mut reader);
        writer.write_all(&raw_frame).unwrap();
        writer.flush().unwrap();
    });
    let mut sess = CdpSession::connect_ws(&format!("ws://127.0.0.1:{port}/devtools/page/1"))?;
    let res = sess.send_command("Runtime.evaluate", &json!({}));
    handle.join().unwrap();
    res
}

#[test]
fn rfc6455_rejects_masked_rsv_and_fragmented_control_frames() {
    // Masked server text frame (RFC 6455 §5.1 violation).
    let err = accept_ws_and_send_raw(vec![0x81, 0x82, 1, 2, 3, 4, 0, 0]).unwrap_err();
    assert!(!err.is_pre_dispatch());
    assert!(matches!(err, CdpError::Protocol(_)));

    // Non-zero RSV1 bit (RFC 6455 §5.2 violation).
    let err = accept_ws_and_send_raw(vec![0xC1, 0x02, b'{', b'}']).unwrap_err();
    assert!(!err.is_pre_dispatch());
    assert!(matches!(err, CdpError::Protocol(_)));

    // Fragmented Ping control frame (FIN=0, opcode=9: RFC 6455 §5.5 violation).
    let err = accept_ws_and_send_raw(vec![0x09, 0x02, b'h', b'i']).unwrap_err();
    assert!(!err.is_pre_dispatch());
    assert!(matches!(err, CdpError::Protocol(_)));
}

#[test]
fn handshake_rejects_oversized_header_line_without_unbounded_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().unwrap();
        let mut buf = [0u8; 512];
        let n = sock.read(&mut buf).unwrap_or(0);
        assert!(n > 0);
        let mut oversized = b"HTTP/1.1 101 Switching Protocols\r\nX-Big: ".to_vec();
        oversized.resize(oversized.len() + MAX_HEADER_LINE_BYTES + 256, b'a');
        oversized.extend_from_slice(b"\r\n\r\n");
        sock.write_all(&oversized).ok();
    });
    let err = CdpSession::connect_ws(&format!("ws://127.0.0.1:{port}/devtools/page/1"))
        .err()
        .expect("oversized header must fail");
    assert!(err.is_pre_dispatch());
    handle.join().unwrap();
}

fn write_server_frame(stream: &mut TcpStream, fin: bool, opcode: u8, payload: &[u8]) {
    let mut head = vec![if fin { 0x80 } else { 0x00 } | (opcode & 0x0F)];
    if payload.len() < 126 {
        head.push(u8::try_from(payload.len()).unwrap());
    } else {
        head.push(126);
        head.extend_from_slice(&u16::try_from(payload.len()).unwrap().to_be_bytes());
    }
    stream.write_all(&head).unwrap();
    stream.write_all(payload).unwrap();
    stream.flush().unwrap();
}

fn read_client_frame(reader: &mut BufReader<TcpStream>) -> (u8, Vec<u8>) {
    let mut head = [0u8; 2];
    reader.read_exact(&mut head).unwrap();
    let opcode = head[0] & 0x0F;
    assert_ne!(head[1] & 0x80, 0, "client frames must be masked");
    let len_code = head[1] & 0x7F;
    let len = if len_code < 126 {
        usize::from(len_code)
    } else {
        let mut ext = [0u8; 2];
        reader.read_exact(&mut ext).unwrap();
        usize::from(u16::from_be_bytes(ext))
    };
    let mut mask = [0u8; 4];
    reader.read_exact(&mut mask).unwrap();
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).unwrap();
    for (i, b) in payload.iter_mut().enumerate() {
        *b ^= mask[i & 3];
    }
    (opcode, payload)
}

#[test]
fn loopback_cdp_discovery_handshake_and_input_commands() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();

    let server = thread::spawn(move || {
        // 1. Serve HTTP /json/list
        {
            let (mut http_sock, _) = listener.accept().unwrap();
            let mut http_reader = BufReader::new(http_sock.try_clone().unwrap());
            loop {
                let mut line = String::new();
                let n = http_reader.read_line(&mut line).unwrap();
                if n == 0 || line.trim().is_empty() {
                    break;
                }
            }
            let body = serde_json::to_string(&json!([
                {
                    "id": "page-1",
                    "type": "page",
                    "title": "Agent Screen Docs",
                    "url": "https://example.local",
                    "webSocketDebuggerUrl": format!("ws://127.0.0.1:{port}/devtools/page/page-1")
                }
            ]))
            .unwrap();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            http_sock.write_all(resp.as_bytes()).unwrap();
            http_sock.flush().unwrap();
        }

        // 2. Serve WebSocket upgrade + 6 CDP input commands
        let (ws_sock, _) = listener.accept().unwrap();
        let mut writer = ws_sock.try_clone().unwrap();
        let mut reader = BufReader::new(ws_sock);
        let mut key = String::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line.trim().is_empty() {
                break;
            }
            if let Some((k, v)) = line.trim().split_once(':')
                && k.trim().eq_ignore_ascii_case("sec-websocket-key")
            {
                key = v.trim().to_string();
            }
        }
        let accept = websocket_accept(&key);
        write!(
            writer,
            "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
        )
        .unwrap();
        writer.flush().unwrap();

        let mut received_methods = Vec::new();
        for step in 0..6 {
            let (opcode, data) = read_client_frame(&mut reader);
            assert_eq!(opcode, 0x1);
            let msg: Value = serde_json::from_slice(&data).unwrap();
            let id = msg["id"].as_u64().unwrap();
            received_methods.push(msg["method"].as_str().unwrap().to_string());

            if step == 0 {
                // Send a Ping and an unsolicited CDP event before the reply to test framing.
                write_server_frame(&mut writer, true, 0x9, b"hi");
                let (pong_op, pong_payload) = read_client_frame(&mut reader);
                assert_eq!(pong_op, 0xA);
                assert_eq!(pong_payload, b"hi");
                write_server_frame(
                    &mut writer,
                    true,
                    0x1,
                    br#"{"method":"Page.frameNavigated","params":{}}"#,
                );
                // Send reply fragmented across two frames.
                let reply = format!(r#"{{"id":{id},"result":{{}}}}"#);
                let mid = reply.len() / 2;
                write_server_frame(&mut writer, false, 0x1, &reply.as_bytes()[..mid]);
                write_server_frame(&mut writer, true, 0x0, &reply.as_bytes()[mid..]);
            } else {
                let reply = format!(r#"{{"id":{id},"result":{{}}}}"#);
                write_server_frame(&mut writer, true, 0x1, reply.as_bytes());
            }
        }
        received_methods
    });

    let mut session = CdpSession::connect_port(port, Some("Agent Screen Docs")).unwrap();
    session
        .dispatch_click(120.0, 80.0, MouseButton::Left, 1, 0)
        .unwrap();
    session.dispatch_insert_text("hello cdp").unwrap();
    let chord = parse_key_chord("ctrl+a").unwrap();
    session.dispatch_key_chord(&chord).unwrap();

    let methods = server.join().unwrap();
    assert_eq!(
        methods,
        vec![
            "Input.dispatchMouseEvent",
            "Input.dispatchMouseEvent",
            "Input.dispatchMouseEvent",
            "Input.insertText",
            "Input.dispatchKeyEvent",
            "Input.dispatchKeyEvent",
        ]
    );
}
