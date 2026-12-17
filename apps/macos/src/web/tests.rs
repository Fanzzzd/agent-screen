//! Unit tests for Web Preview parsing, stream write limits and feed reuse.

use super::*;
use crate::web::feed::{EncodedFrame, FeedHandle};
use crate::web::http::{
    ParsedRequest, format_mjpeg_part, page_response_head, parse_http_request, serve_connection,
    write_stream_chunk_timeout,
};
use agent_screen_model::web_preview::PAGE_CSP;
use std::sync::atomic::Ordering;
use std::time::Instant;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::watch;

#[test]
fn http_request_parser_accepts_get_and_rejects_other_methods() {
    let req = b"GET /d/0123456789abcdef0123456789abcdef/stream HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n";
    assert_eq!(
        parse_http_request(req),
        Some(ParsedRequest::Get(
            "/d/0123456789abcdef0123456789abcdef/stream"
        ))
    );
    assert_eq!(
        parse_http_request(b"POST /d/abc HTTP/1.1\r\n\r\n"),
        Some(ParsedRequest::MethodNotAllowed)
    );
    assert_eq!(
        parse_http_request(b"GET not-a-path HTTP/1.1\r\n\r\n"),
        Some(ParsedRequest::BadRequest)
    );
    assert_eq!(parse_http_request(b"GET /incomplete"), None);
}

#[test]
fn mjpeg_part_frames_content_length_and_trailing_boundary() {
    let part = format_mjpeg_part(&[0xff, 0xd8, 0xff, 0xd9]);
    let expected =
        b"Content-Type: image/jpeg\r\nContent-Length: 4\r\n\r\n\xff\xd8\xff\xd9\r\n--frame\r\n";
    assert_eq!(part, expected);
}

#[test]
fn page_head_sends_real_content_security_policy_header() {
    let head = page_response_head(512);
    assert!(head.contains(&format!("Content-Security-Policy: {PAGE_CSP}\r\n")));
    assert!(head.contains("Content-Type: text/html; charset=utf-8\r\n"));
    assert!(head.contains("Cache-Control: no-store\r\n"));
}

fn test_feed_handle(
    generation: u64,
    display: DisplayId,
) -> (Arc<FeedHandle>, watch::Sender<Option<EncodedFrame>>) {
    let (tx, rx) = watch::channel(Some(EncodedFrame {
        seq: 1,
        data: Arc::from(vec![0xff, 0xd8, 0x01, 0xff, 0xd9]),
    }));
    let feed = Arc::new(FeedHandle::new(generation, display, (1280, 800), true, rx));
    (feed, tx)
}

#[test]
fn stopped_preview_cannot_take_a_fallback_screenshot() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let latest = Arc::new(Latest::default());
    latest.note_stop(&screencapturekit::error::SCStreamErrorCode::UserStopped.into());
    let source = encode::Source::Display {
        display: 0,
        pixels: (1280, 800),
        latest,
    };
    let result = rt.block_on(encode::encode_off_main(source));
    assert_eq!(result.expect_err("no screenshot"), "user stopped sharing");
}

#[test]
fn expiring_preview_disconnects_viewers_and_invalidates_the_cached_jpeg() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let (events, mut rx) = mpsc::unbounded();
    let state = Arc::new(ServerState {
        port: 0,
        events,
        registry: Mutex::new(Registry::default()),
        runtime: rt.handle().clone(),
    });
    let (feed, _tx) = test_feed_handle(1, 42);
    let token = {
        let mut reg = state.registry.lock();
        reg.feeds.insert(42, feed.clone());
        reg.tokens
            .issue(42, [0x22; TOKEN_BYTES], "Agent 1", (1280, 800))
    };
    let path = format!("/d/{token}/frame.jpg");
    assert!(matches!(
        feed::resolve_target(&state, &path),
        Some(feed::Resolved::FrameInstant(_))
    ));
    expire_preview(&state, 42);
    assert!(feed.stopped());
    assert!(matches!(
        rx.try_recv(),
        Ok(Event::Unsubscribe { display: 42 })
    ));
    for suffix in ["", "/frame.jpg", "/stream"] {
        assert!(feed::resolve_target(&state, &format!("/d/{token}{suffix}")).is_none());
    }
}

#[test]
fn stalled_stream_write_times_out_and_expiry_cuts_pending_write() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _stalled_client = TcpStream::connect(addr).await.unwrap();
        let (server_stream, _) = listener.accept().await.unwrap();
        let (_reader, mut writer) = server_stream.into_split();
        let (feed, _tx) = test_feed_handle(1, 7);

        // Fill kernel socket buffers with a multi-megabyte payload while the
        // client never reads: write_stream_chunk_timeout must return false.
        let huge = vec![0xabu8; 16 * 1024 * 1024];
        let ok =
            write_stream_chunk_timeout(&mut writer, &feed, &huge, Duration::from_millis(60)).await;
        assert!(!ok);

        // Expiring the display cuts a pending write immediately via `stop`.
        let _stalled_client_2 = TcpStream::connect(addr).await.unwrap();
        let (server_stream_2, _) = listener.accept().await.unwrap();
        let (_reader_2, mut writer_2) = server_stream_2.into_split();
        let (feed_2, _tx_2) = test_feed_handle(2, 8);
        let feed_for_expire = feed_2.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            feed_for_expire.expired.store(true, Ordering::Release);
            feed_for_expire.stop.notify_waiters();
        });
        let started = Instant::now();
        let ok_2 =
            write_stream_chunk_timeout(&mut writer_2, &feed_2, &huge, Duration::from_secs(10))
                .await;
        assert!(!ok_2);
        assert!(started.elapsed() < Duration::from_secs(2));
    });
}

#[test]
fn page_localizes_readonly_text_and_frame_reuses_feed_with_grace() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap();
    let (events_tx, mut events_rx) = mpsc::unbounded();
    let state = Arc::new(ServerState {
        port: 0,
        events: events_tx,
        registry: Mutex::new(Registry::default()),
        runtime: rt.handle().clone(),
    });
    let token = {
        let mut reg = state.registry.lock();
        let tok = reg
            .tokens
            .issue(42, [0x22; TOKEN_BYTES], "Agent 1", (2560, 1600));
        let (feed, tx) = test_feed_handle(1, 42);
        // Seed an idle grace-eligible feed (no stream clients, 1 active lease
        // that we drop into grace on first /frame.jpg).
        feed.active_clients.store(0, Ordering::Release);
        feed.stream_clients.store(0, Ordering::Release);
        feed.leases.store(1, Ordering::Release);
        *feed.grace_until.lock() = Some(tokio::time::Instant::now() + Duration::from_secs(5));
        std::mem::forget(tx);
        reg.feeds.insert(42, feed);
        reg.next_gen = 1;
        tok
    };

    for (lang, expected) in [
        (crate::i18n::Lang::En, "Read-only preview"),
        (crate::i18n::Lang::ZhHans, "只读预览"),
    ] {
        crate::i18n::set_for_test(lang);
        let st = state.clone();
        let resp = rt.block_on(async move {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let client = tokio::spawn(async move {
                let mut c = TcpStream::connect(addr).await.unwrap();
                c.write_all(
                    format!("GET /d/{token} HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n").as_bytes(),
                )
                .await
                .unwrap();
                let mut out = Vec::new();
                c.read_to_end(&mut out).await.unwrap();
                String::from_utf8(out).unwrap()
            });
            let (srv, _) = listener.accept().await.unwrap();
            serve_connection(st, srv).await.unwrap();
            client.await.unwrap()
        });
        assert!(resp.contains(&format!("Content-Security-Policy: {PAGE_CSP}\r\n")));
        assert!(resp.contains(expected));
    }

    // Two /frame.jpg polls reuse generation 1 without sending Unsubscribe.
    rt.block_on(async {
        for _ in 0..2 {
            let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
            let addr = listener.local_addr().unwrap();
            let client = tokio::spawn(async move {
                let mut c = TcpStream::connect(addr).await.unwrap();
                c.write_all(
                    format!("GET /d/{token}/frame.jpg HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
                let mut out = Vec::new();
                c.read_to_end(&mut out).await.unwrap();
                out
            });
            let (srv, _) = listener.accept().await.unwrap();
            serve_connection(state.clone(), srv).await.unwrap();
            let raw = client.await.unwrap();
            assert!(raw.starts_with(b"HTTP/1.1 200 OK\r\n"));
        }
        let reg = state.registry.lock();
        assert_eq!(reg.feeds.get(&42).map(|f| f.generation), Some(1));
        assert!(events_rx.try_recv().is_err());
    });
}

#[test]
fn state_file_deletion_requires_matching_pid() {
    assert!(owns_state_file(r#"{"port":8080,"pid":42}"#, 42));
    assert!(owns_state_file(r#"{"pid":42}"#, 42));
    assert!(!owns_state_file(r#"{"port":8080,"pid":99}"#, 42));
    assert!(!owns_state_file(r#"{"pid":99}"#, 42));
    assert!(!owns_state_file(r#"{"port":8080}"#, 42));
    assert!(!owns_state_file("[42]", 42));
    assert!(!owns_state_file("[8080, 42]", 42));
    assert!(!owns_state_file("42", 42));
    assert!(!owns_state_file("not json", 42));
    assert!(!owns_state_file("", 42));
}
