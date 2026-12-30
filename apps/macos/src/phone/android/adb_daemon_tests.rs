use super::*;
use std::io::{BufRead, BufReader};
use std::process::{Command, Stdio};
use std::sync::atomic::AtomicUsize;

fn send_smartsocket(port: u16, req: &str) -> Vec<u8> {
    let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
    let frame = format!("{:04x}{req}", req.len());
    s.write_all(frame.as_bytes()).unwrap();
    let mut out = Vec::new();
    s.read_to_end(&mut out).unwrap();
    out
}

#[test]
fn parse_adb_server_addrs_handles_env_variants() {
    assert_eq!(
        parse_adb_server_addrs(None, None, None).unwrap(),
        vec![SocketAddr::from(([127, 0, 0, 1], 5037))]
    );
    assert_eq!(
        parse_adb_server_addrs(None, None, Some("5038")).unwrap(),
        vec![SocketAddr::from(([127, 0, 0, 1], 5038))]
    );
    assert_eq!(
        parse_adb_server_addrs(
            Some("tcp:127.0.0.1:5041"),
            Some("tcp:127.0.0.1:5039"),
            Some("5038"),
        )
        .unwrap(),
        vec![SocketAddr::from(([127, 0, 0, 1], 5041))]
    );
    assert_eq!(
        parse_adb_server_addrs(None, Some("tcp:127.0.0.1:5039"), Some("5038")).unwrap(),
        vec![SocketAddr::from(([127, 0, 0, 1], 5039))]
    );
    assert_eq!(
        parse_adb_server_addrs(Some("tcp:5040"), None, None).unwrap(),
        vec![SocketAddr::from(([127, 0, 0, 1], 5040))]
    );
    assert!(parse_adb_server_addrs(Some("localfilesystem:/tmp/adb"), None, None).is_err());
    assert!(parse_adb_server_addrs(Some("tcp:192.168.1.5:5037"), None, None).is_err());
    assert!(parse_adb_server_addrs(None, None, Some("0")).is_err());
    assert!(parse_adb_server_addrs(None, None, Some("not-a-port")).is_err());
}

#[test]
fn live_daemon_anchor_relays_and_rejects_host_kill() {
    let _epoch_guard = crate::phone::hub::adb_epoch_test_lock().write();
    retire_anchor();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let handled = Arc::new(AtomicUsize::new(0));
    let handled_bg = Arc::clone(&handled);
    let server = std::thread::spawn(move || {
        let mut trackers = Vec::new();
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut conn, _)) = listener.accept() else {
                break;
            };
            if stop_bg.load(Ordering::Acquire) {
                break;
            }
            let Some((_, payload)) = read_first_smartsocket_frame(&mut conn) else {
                continue;
            };
            if payload == b"host:track-devices" {
                conn.write_all(b"OKAY").unwrap();
                trackers.push(conn);
            } else if payload == b"host:version" {
                handled_bg.fetch_add(1, Ordering::SeqCst);
                conn.write_all(b"OKAY00040029").unwrap();
            }
        }
        for conn in trackers {
            conn.shutdown(Shutdown::Both).ok();
        }
    });

    let lease = attach_to_addrs(&[addr]).unwrap();
    assert!(lease.is_valid());
    let envs = lease.env_vars();
    let expected_sock = format!("tcp:127.0.0.1:{}", lease.proxy_port());
    assert!(
        envs.iter()
            .any(|(k, v)| k == "ADB_SERVER_SOCKET" && v == &expected_sock)
    );
    assert!(
        envs.iter()
            .any(|(k, v)| k == "ANDROID_ADB_SERVER_PORT" && v == &lease.proxy_port().to_string())
    );
    assert_eq!(
        send_smartsocket(lease.proxy_port(), "host:version"),
        b"OKAY00040029"
    );
    assert_eq!(handled.load(Ordering::SeqCst), 1);

    let kill_reply = send_smartsocket(lease.proxy_port(), "host:kill");
    assert!(kill_reply.starts_with(b"FAIL"));
    assert_eq!(handled.load(Ordering::SeqCst), 1);

    drop(lease);
    retire_anchor();
    stop.store(true, Ordering::Release);
    wake_listener(addr.port());
    server.join().unwrap();
}

#[test]
fn external_daemon_restart_fails_closed_without_forwarding_to_replacement() {
    let _epoch_guard = crate::phone::hub::adb_epoch_test_lock().write();
    retire_anchor();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let drop_tracker = Arc::new(AtomicBool::new(false));
    let drop_tracker_bg = Arc::clone(&drop_tracker);
    let replacement_hits = Arc::new(AtomicUsize::new(0));
    let replacement_hits_bg = Arc::clone(&replacement_hits);
    let stop = Arc::new(AtomicBool::new(false));
    let stop_bg = Arc::clone(&stop);
    let (dropped_tx, dropped_rx) = std::sync::mpsc::channel();

    let server = std::thread::spawn(move || {
        let mut tracker_conn: Option<TcpStream> = None;
        while !stop_bg.load(Ordering::Acquire) {
            let Ok((mut conn, _)) = listener.accept() else {
                break;
            };
            if stop_bg.load(Ordering::Acquire) {
                break;
            }
            if drop_tracker_bg.load(Ordering::Acquire) {
                if tracker_conn.take().is_some() {
                    dropped_tx.send(()).ok();
                }
                replacement_hits_bg.fetch_add(1, Ordering::SeqCst);
                conn.write_all(b"OKAY").ok();
                continue;
            }
            let Some((_, payload)) = read_first_smartsocket_frame(&mut conn) else {
                continue;
            };
            if payload == b"host:track-devices" {
                conn.write_all(b"OKAY").unwrap();
                tracker_conn = Some(conn);
            }
        }
        drop(tracker_conn);
    });

    let lease = attach_to_addrs(&[addr]).unwrap();
    let epoch_before = lease.adb_epoch();
    let proxy_port = lease.proxy_port();
    let phone = "android:EXTERNAL_RESTART_TEST";
    let gen0 = crate::phone::hub::route_generation(phone);
    crate::phone::hub::set_verified_transport(phone, "1".to_owned(), epoch_before);
    assert_eq!(
        crate::phone::hub::verified_transport_at_generation(phone, gen0),
        Ok(("1".to_owned(), epoch_before))
    );

    // Simulate an external daemon restart: the old daemon closes its
    // tracker socket and a replacement daemon answers on the same address.
    drop_tracker.store(true, Ordering::Release);
    wake_listener(addr.port());
    dropped_rx.recv_timeout(Duration::from_secs(2)).unwrap();

    let reply = send_smartsocket(proxy_port, "host:transport-id:1");
    let reply_str = String::from_utf8_lossy(&reply);
    assert!(
        reply_str.starts_with("FAIL") && reply_str.contains(DAEMON_RESTARTED_MSG),
        "expected FAIL response, got {reply_str:?}"
    );
    assert!(
        !lease.is_valid(),
        "lease must report invalid once tracker closes"
    );
    assert_ne!(crate::phone::hub::adb_daemon_epoch(), epoch_before);
    assert!(crate::phone::hub::verified_transport_at_generation(phone, gen0).is_err());
    // Only our own wake_listener hit the replacement path; the proxy never
    // forwarded the client's transport command to the replacement daemon.
    assert_eq!(replacement_hits.load(Ordering::SeqCst), 1);

    drop(lease);
    retire_anchor();
    stop.store(true, Ordering::Release);
    wake_listener(addr.port());
    server.join().unwrap();
}

#[test]
fn replacement_listener_while_old_tracker_remains_open_fails_closed() {
    let _epoch_guard = crate::phone::hub::adb_epoch_test_lock().write();
    retire_anchor();

    // Bind L1 in this process, accept the tracker, keep the tracker OPEN,
    // and drop L1 so a separate OS process can bind the exact same port.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    let (tracker_tx, tracker_rx) = std::sync::mpsc::channel();
    let accept_thread = std::thread::spawn(move || {
        let (mut conn, _) = listener.accept().unwrap();
        let (_, payload) = read_first_smartsocket_frame(&mut conn).unwrap();
        assert_eq!(payload, b"host:track-devices");
        conn.write_all(b"OKAY").unwrap();
        tracker_tx.send(conn).unwrap();
        drop(listener);
    });

    let lease = attach_to_addrs(&[addr]).unwrap();
    let held_tracker = tracker_rx.recv_timeout(Duration::from_secs(2)).unwrap();
    accept_thread.join().unwrap();
    let epoch_before = lease.adb_epoch();
    let proxy_port = lease.proxy_port();
    let phone = "android:REPLACEMENT_WHILE_TRACKER_OPEN";
    let gen0 = crate::phone::hub::route_generation(phone);
    crate::phone::hub::set_verified_transport(phone, "1".to_owned(), epoch_before);

    // Spawn a separate process that binds the same port while `held_tracker`
    // remains open in this process.
    let script = format!(
        "import socket\n\
         s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)\n\
         s.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)\n\
         s.bind(('127.0.0.1', {}))\n\
         s.listen(4)\n\
         print('READY', flush=True)\n\
         s.settimeout(5.0)\n\
         c, _ = s.accept()\n\
         c.settimeout(2.0)\n\
         data = c.recv(1024)\n\
         print(f'BYTES:{{len(data)}}', flush=True)\n\
         c.close()\n\
         s.close()\n",
        addr.port()
    );
    let mut child = Command::new("python3")
        .args(["-c", &script])
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut child_out = BufReader::new(child.stdout.take().unwrap());
    let mut ready = String::new();
    child_out.read_line(&mut ready).unwrap();
    assert_eq!(ready.trim(), "READY");

    // Send a transport command while the old tracker is STILL OPEN.
    let reply = send_smartsocket(proxy_port, "host:transport-id:1");
    let reply_str = String::from_utf8_lossy(&reply);
    assert!(
        reply_str.starts_with("FAIL") && reply_str.contains(DAEMON_RESTARTED_MSG),
        "expected FAIL response, got {reply_str:?}"
    );

    let mut received = String::new();
    child_out.read_line(&mut received).unwrap();
    child.wait().ok();
    assert_eq!(
        received.trim(),
        "BYTES:0",
        "proxy must not forward any bytes to a different daemon process"
    );
    assert!(!lease.is_valid());
    assert_ne!(crate::phone::hub::adb_daemon_epoch(), epoch_before);
    assert!(crate::phone::hub::verified_transport_at_generation(phone, gen0).is_err());

    drop(held_tracker);
    drop(lease);
    retire_anchor();
}
