use super::*;
use agent_screen_model::tree::{Scope, TreeSnapshot};

/// A call that reaches a connection after its reader ended, and after
/// the reader answered every waiting call, hears that it closed.
#[test]
fn a_call_after_the_connection_ended_does_not_wait_forever() {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let (app, ours) = tokio::io::duplex(1 << 16);
            let (reader, writer) = tokio::io::split(ours);
            let pending: Arc<parking_lot::Mutex<FxHashMap<u64, oneshot::Sender<Reply>>>> =
                Arc::default();
            let open = Arc::new(AtomicBool::new(true));
            let connection = Connection {
                writer: Mutex::new(Box::new(writer)),
                shutdown: CancellationToken::new(),
                pending: pending.clone(),
                open: open.clone(),
                _receive_task: None,
            };
            // The app ends its side without reading: the reader drains.
            let (app_reads, mut app_writes) = tokio::io::split(app);
            app_writes.shutdown().await.unwrap();
            let reader: Reader = Box::new(reader);
            receive(BufReader::new(reader), pending, open).await;
            let control = Control::default();
            let answered = tokio::time::timeout(
                std::time::Duration::from_secs(1),
                control.call_on(&connection, ControlMethod::ListWindows, json!({})),
            )
            .await;
            drop(app_reads);
            let reply = answered.expect("the call waited for an answer that never comes");
            assert_eq!(reply.unwrap_err().code, "unavailable");
        });
}

#[test]
fn one_pipe_never_diffs_against_another_sessions_read() {
    let control = Control::default();
    let read = |session: &str| {
        SESSION_KEY.sync_scope(session.to_owned(), || {
            control.record_tree(7, 8, Scope::default(), TreeSnapshot::complete(session))
        })
    };
    assert_eq!(read("first"), None);
    assert_eq!(read("second"), None);
    SESSION_KEY.sync_scope("second".into(), || {
        control.invalidate_window_trees(7, 8);
        for window in 1..=100 {
            control.record_tree(
                7,
                window,
                Scope::default(),
                TreeSnapshot::complete("second"),
            );
        }
    });
    assert_eq!(read("first"), Some(TreeSnapshot::complete("first")));
    SESSION_KEY.sync_scope("second".into(), || control.invalidate_display_trees(7));
    assert_eq!(read("second"), None);
    assert_eq!(read("first"), Some(TreeSnapshot::complete("first")));
    for i in 0..100 {
        assert_eq!(read(&format!("other-{i}")), None);
    }
    assert_eq!(read("first"), Some(TreeSnapshot::complete("first")));
    assert_eq!(read("other-99"), None);
}

#[tokio::test]
async fn a_new_connection_forgets_the_trees_of_one_that_closed_during_a_call() {
    let app = Arc::new(parking_lot::Mutex::new(None));
    let end = app.clone();
    let mut control = Control::default();
    control.link = AppLink::InProcess(Arc::new(move || {
        let (host, app) = tokio::io::duplex(4096);
        *end.lock() = Some(app);
        let (reader, writer) = tokio::io::split(host);
        (Box::new(reader), Box::new(writer))
    }));
    control.open().await.unwrap();
    let (scope, tree) = (Scope::default(), TreeSnapshot::complete("before"));
    control.record_tree(7, 8, scope, tree);
    app.lock().take();
    let target = crate::protocol::DisplayOnlyRequest { display_id: 7 };
    control
        .call(ControlMethod::Settle, &target)
        .await
        .unwrap_err();
    control.open().await.unwrap();
    assert_eq!(control.last_tree(7, 8, scope), None);
}

#[test]
fn change_baselines_are_separate_for_roots_and_traversal_depths() {
    use agent_screen_model::tree::{Scope, TreeSnapshot, TruncationReasons};
    let control = Control::default();
    let full = Scope::default();
    let shallow = Scope {
        root: None,
        max_depth: Some(1),
    };
    let pane = Scope {
        root: Some(2),
        max_depth: Some(1),
    };
    let complete = TreeSnapshot::complete;
    assert_eq!(control.record_tree(7, 8, full, complete("full")), None);
    assert_eq!(
        control.record_tree(7, 8, shallow, complete("shallow")),
        None
    );
    assert_eq!(control.record_tree(7, 8, pane, complete("pane")), None);
    assert_eq!(
        control.record_tree(7, 8, pane, complete("new pane")),
        Some(complete("pane"))
    );
    assert_eq!(
        control.record_tree(7, 8, full, complete("[0] a\n[1] b")),
        Some(complete("full"))
    );
    // Truncated read merges observed edits while retaining unseen complete nodes.
    let truncated = TreeSnapshot::truncated("[0] a2", TruncationReasons::NODE_CAP);
    assert_eq!(
        control.record_tree(7, 8, full, truncated),
        Some(complete("[0] a\n[1] b"))
    );
    assert_eq!(
        control.last_tree(7, 8, full),
        Some(complete("[0] a2\n[1] b"))
    );
    // Window and display invalidation clear cached baselines.
    control.invalidate_window_trees(7, 8);
    assert_eq!(control.last_tree(7, 8, full), None);
    assert_eq!(control.last_tree(7, 8, pane), None);
    control.record_tree(7, 9, full, complete("win9"));
    control.invalidate_display_trees(7);
    assert_eq!(control.last_tree(7, 9, full), None);
}

#[tokio::test]
async fn every_request_names_the_session_of_its_tool_call() {
    let named = SESSION_KEY
        .scope("a".into(), async {
            with_session(json!({ "displayId": 7 }))
        })
        .await;
    assert_eq!(named, json!({ "displayId": 7, "sessionKey": "a" }));
    // createDisplay names its own; outside a tool call, nothing is added.
    let own = SESSION_KEY
        .scope("a".into(), async {
            with_session(json!({ "sessionKey": "b" }))
        })
        .await;
    assert_eq!(own, json!({ "sessionKey": "b" }));
    assert_eq!(with_session(json!({})), json!({}));
}

#[test]
fn control_error_code_classifies_dispatched_codes() {
    for (raw, expected) in [
        ("not_found", ErrorCode::NotFound),
        ("off_screen", ErrorCode::OffScreen),
        ("ended", ErrorCode::Ended),
        ("unavailable", ErrorCode::Unavailable),
        ("invalid", ErrorCode::Other),
        ("future_code", ErrorCode::Other),
    ] {
        assert_eq!(ErrorCode::parse(raw), expected);
    }

    let err = ControlError::invalid("display_id is required");
    let err_ref: &dyn std::error::Error = &err;
    assert_eq!(err_ref.to_string(), "invalid: display_id is required");
}

#[tokio::test]
async fn malformed_control_reply_fails_instead_of_returning_empty_ok() {
    let (client, mut server) = tokio::io::duplex(4096);
    let (cr, cw) = tokio::io::split(client);
    let control = Control::default();
    *control.connection.lock().await = Some(attach(Box::new(cr), Box::new(cw)));
    let responder = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let mut reader = BufReader::new(&mut server);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        let req: Value = serde_json::from_str(&line).unwrap();
        let id = req["id"].as_u64().unwrap();
        server
            .write_all(format!("{{\"id\":{id},\"result\":123}}\n").as_bytes())
            .await
            .unwrap();
    });
    let err = control
        .call(
            ControlMethod::Settle,
            &crate::protocol::DisplayOnlyRequest { display_id: 7 },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "failed");
    assert!(err.message.contains("malformed"), "{}", err.message);
    responder.await.unwrap();
}

#[tokio::test]
async fn dropping_control_and_connection_cancels_background_tasks() {
    struct DropSignal(Option<oneshot::Sender<()>>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                tx.send(()).ok();
            }
        }
    }
    impl tokio::io::AsyncRead for DropSignal {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            _: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Pending
        }
    }
    let control = Control::default();
    let token = control.cancel.clone();
    assert!(!token.is_cancelled());
    drop(control);
    assert!(token.is_cancelled());

    let (dropped_tx, dropped_rx) = oneshot::channel();
    let (_app, ours) = tokio::io::duplex(64);
    let (_, writer) = tokio::io::split(ours);
    let conn = attach(Box::new(DropSignal(Some(dropped_tx))), Box::new(writer));
    drop(conn);
    tokio::time::timeout(std::time::Duration::from_secs(1), dropped_rx)
        .await
        .expect("receive task aborted on Connection drop")
        .unwrap();
}

#[test]
fn windows_app_exe_prefers_app_binary_or_sibling_without_fork_looping() {
    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("AgentScreen.exe");
    let mcp = dir.path().join("agent-screen-mcp.exe");
    let fallback_dir = dir.path().join("installed");
    fs_err::create_dir_all(&fallback_dir).unwrap();
    let fallback_app = fallback_dir.join("AgentScreen.exe");

    // A standalone MCP binary with no AgentScreen.exe nearby returns None.
    assert_eq!(launch::windows_app_exe_in(&mcp, &[]), None);
    assert_eq!(
        launch::windows_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        None
    );

    // Fallback install directory is used when present.
    fs_err::write(&fallback_app, "").unwrap();
    assert_eq!(
        launch::windows_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        Some(fallback_app)
    );

    // Sibling AgentScreen.exe takes precedence over fallback.
    fs_err::write(&app, "").unwrap();
    assert_eq!(
        launch::windows_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        Some(app.clone())
    );

    // Running from AgentScreen.exe itself returns that path directly.
    assert_eq!(launch::windows_app_exe_in(&app, &[]), Some(app));
}

#[test]
fn windows_app_only_launches_when_named_pipe_is_absent() {
    let absent = std::io::Error::new(std::io::ErrorKind::NotFound, "pipe missing");
    assert!(launch::should_launch_windows_app(&absent));

    let busy = std::io::Error::from_raw_os_error(endpoint::ERROR_PIPE_BUSY);
    assert!(!launch::should_launch_windows_app(&busy));

    let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
    assert!(!launch::should_launch_windows_app(&denied));
}

#[test]
fn linux_app_exe_prefers_app_binary_or_sibling_without_fork_looping() {
    let make_exec = |path: &std::path::Path| {
        fs_err::write(path, "").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs_err::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    };

    let dir = tempfile::tempdir().unwrap();
    let app = dir.path().join("agent-screen-linux");
    let mcp = dir.path().join("agent-screen-mcp");
    let fallback_dir = dir.path().join("installed");
    fs_err::create_dir_all(&fallback_dir).unwrap();
    let fallback_app = fallback_dir.join("agent-screen-linux");

    // A standalone MCP binary with no agent-screen-linux nearby returns None.
    assert_eq!(launch::linux_app_exe_in(&mcp, &[]), None);
    assert_eq!(
        launch::linux_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        None
    );

    make_exec(&fallback_app);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Non-executable earlier fallback is skipped in favor of a later executable fallback.
        let non_exec_dir = dir.path().join("non-exec");
        fs_err::create_dir_all(&non_exec_dir).unwrap();
        let non_exec_app = non_exec_dir.join("agent-screen-linux");
        fs_err::write(&non_exec_app, "").unwrap();
        fs_err::set_permissions(&non_exec_app, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            launch::linux_app_exe_in(&mcp, &[non_exec_dir, fallback_dir.clone()]),
            Some(fallback_app.clone())
        );

        // Non-executable sibling is skipped rather than shadowing a valid fallback.
        fs_err::write(&app, "").unwrap();
        fs_err::set_permissions(&app, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(
            launch::linux_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
            Some(fallback_app.clone())
        );
    }

    // Fallback install directory is used when present and executable.
    assert_eq!(
        launch::linux_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        Some(fallback_app)
    );

    // Executable sibling agent-screen-linux takes precedence over fallback.
    make_exec(&app);
    assert_eq!(
        launch::linux_app_exe_in(&mcp, std::slice::from_ref(&fallback_dir)),
        Some(app.clone())
    );

    // Running from agent-screen-linux itself returns that path directly.
    assert_eq!(launch::linux_app_exe_in(&app, &[]), Some(app));
}

#[test]
fn linux_app_only_launches_when_socket_is_absent_or_stale() {
    let absent = std::io::Error::new(std::io::ErrorKind::NotFound, "socket missing");
    assert!(launch::should_launch_linux_app(&absent));

    let stale = std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "stale socket");
    assert!(launch::should_launch_linux_app(&stale));

    let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "access denied");
    assert!(!launch::should_launch_linux_app(&denied));
}

#[tokio::test]
async fn input_cancellation_before_connect_and_during_a_partial_write() {
    use tokio::io::AsyncReadExt;
    let (tx, mut streams) = tokio::sync::mpsc::unbounded_channel();
    let control = Control::new(
        AppLink::InProcess(Arc::new(move || {
            let (host, app) = tokio::io::duplex(16);
            tx.send(app).unwrap();
            let (reader, writer) = tokio::io::split(host);
            (Box::new(reader), Box::new(writer))
        })),
        Arc::default(),
    );
    let params = json!({"text":"x".repeat(4096)});
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(
        control
            .call_cancellable_wait(ControlMethod::Type, &params, &cancel)
            .await
            .is_err()
    );
    assert!(streams.try_recv().is_err());

    let cancel = CancellationToken::new();
    let driver = async {
        let mut app = streams.recv().await.unwrap();
        let mut bytes = vec![app.read_u8().await.unwrap()];
        cancel.cancel();
        app.read_to_end(&mut bytes).await.unwrap();
        assert!(!bytes.contains(&b'\n'));
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let (reply, ()) = tokio::join!(
            control.call_cancellable_wait(ControlMethod::Type, &params, &cancel),
            driver
        );
        assert!(reply.unwrap_err().message.contains("cancelled"));
        assert!(control.connection.lock().await.is_none());
    })
    .await
    .expect("partial input frame must close promptly");
}

#[tokio::test]
async fn shutdown_publishes_closure_before_waking_writers() {
    use std::task::{Context, Wake, Waker};

    struct WriterWake {
        open: Arc<AtomicBool>,
        woke_closed: AtomicBool,
    }
    impl Wake for WriterWake {
        fn wake(self: Arc<Self>) {
            self.woke_closed
                .store(!self.open.load(Ordering::Acquire), Ordering::Release);
        }
    }

    let (_app, host) = tokio::io::duplex(128);
    let (reader, writer) = tokio::io::split(host);
    let connection = attach(Box::new(reader), Box::new(writer));
    let writer = Arc::new(WriterWake {
        open: connection.open.clone(),
        woke_closed: AtomicBool::new(false),
    });
    let waker = Waker::from(writer.clone());
    let mut shutdown = std::pin::pin!(connection.shutdown.cancelled());
    assert!(
        shutdown
            .as_mut()
            .poll(&mut Context::from_waker(&waker))
            .is_pending()
    );
    invalidate(&connection, "cancelled input");
    assert!(writer.woke_closed.load(Ordering::Acquire));
}

#[tokio::test]
async fn legacy_input_cancel_interrupts_a_blocked_write_and_retry_uses_a_fresh_stream() {
    use tokio::io::AsyncReadExt;
    let (tx, mut streams) = tokio::sync::mpsc::unbounded_channel();
    let control = Control::new(
        AppLink::InProcess(Arc::new(move || {
            let (host, app) = tokio::io::duplex(128);
            tx.send(app).unwrap();
            let (reader, writer) = tokio::io::split(host);
            (Box::new(reader), Box::new(writer))
        })),
        Arc::default(),
    );
    let cancel = CancellationToken::new();
    let args = json!({});
    let driver = async {
        let mut app = BufReader::new(streams.recv().await.unwrap());
        let mut line = String::new();
        app.read_line(&mut line).await.unwrap();
        let large = json!({"text": "x".repeat(4096)});
        let blocked = control.call(ControlMethod::Type, &large);
        let stop = async {
            assert_eq!(app.read_u8().await.unwrap(), b'{');
            cancel.cancel();
        };
        let (result, ()) = tokio::join!(blocked, stop);
        assert!(result.is_err());
        let retry = control.call(ControlMethod::ListWindows, &args);
        let serve = async {
            let mut fresh = BufReader::new(streams.recv().await.unwrap());
            line.clear();
            fresh.read_line(&mut line).await.unwrap();
            let request: Value = serde_json::from_str(&line).unwrap();
            assert_eq!(request["method"], "listWindows");
            let reply = json!({"id":request["id"],"result":{"fresh":true}});
            fresh
                .get_mut()
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .unwrap();
        };
        let (reply, ()) = tokio::join!(retry, serve);
        assert_eq!(reply.unwrap()["fresh"], true);
        let mut tail = Vec::new();
        app.read_to_end(&mut tail).await.unwrap();
        assert!(!tail.contains(&b'\n'));
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let (reply, ()) = tokio::join!(
            control.call_cancellable_wait(ControlMethod::Key, &args, &cancel),
            driver
        );
        assert!(reply.unwrap_err().message.contains("cancelled"));
    })
    .await
    .expect("a stalled sibling must not pin the socket");
}

#[tokio::test]
async fn input_cancellation_preserves_a_concurrent_session_call() {
    let (tx, mut streams) = tokio::sync::mpsc::unbounded_channel();
    let control = Control::new(
        AppLink::Session(Arc::new(move |token| {
            let (host, app) = tokio::io::duplex(4096);
            tx.send((token, BufReader::new(app).lines())).unwrap();
            let (reader, writer) = tokio::io::split(host);
            (Box::new(reader), Box::new(writer))
        })),
        Arc::default(),
    );
    let cancel = CancellationToken::new();
    let args = json!({});
    let driver = async {
        let (None, mut session) = streams.recv().await.unwrap() else {
            panic!("session")
        };
        let (Some(wait), mut input) = streams.recv().await.unwrap() else {
            panic!("input")
        };
        let request: Value =
            serde_json::from_str(&session.next_line().await.unwrap().unwrap()).unwrap();
        assert!(input.next_line().await.unwrap().is_some());
        cancel.cancel();
        wait.cancelled().await;
        assert!(input.next_line().await.unwrap().is_none());
        let reply = json!({"id":request["id"], "result":{"ok":true}});
        session
            .get_mut()
            .get_mut()
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
    };
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let (input, other, ()) = tokio::join!(
            control.call_cancellable_wait(ControlMethod::Key, &args, &cancel),
            control.call(ControlMethod::ListWindows, &args),
            driver
        );
        assert!(input.unwrap_err().message.contains("cancelled"));
        assert_eq!(other.unwrap()["ok"], true);
    })
    .await
    .expect("only the input stream should close");
}

#[tokio::test]
async fn send_cancel_bounded_returns_after_timeout_when_peer_is_silent() {
    let (_peer, ours) = tokio::io::duplex(4096);
    let (reader, writer) = tokio::io::split(ours);
    let control = Control::default();
    let conn = attach(Box::new(reader), Box::new(writer));
    let started = std::time::Instant::now();
    control
        .send_cancel_bounded(
            &conn,
            ControlMethod::CancelWaitForControl,
            json!({ "waitId": 9 }),
            std::time::Duration::from_millis(50),
        )
        .await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "bounded cancel ack must not hang on silent peer"
    );
    assert!(
        conn.pending.lock().is_empty(),
        "timed-out cancel ack must clean up its pending map entry"
    );
}

#[tokio::test]
async fn blocked_write_during_cancel_times_out_and_invalidates_connection() {
    let (_peer, ours) = tokio::io::duplex(16);
    let (reader, writer) = tokio::io::split(ours);
    let control = Control::default();
    let conn = attach(Box::new(reader), Box::new(writer));
    let started = std::time::Instant::now();
    control
        .send_cancel_bounded(
            &conn,
            ControlMethod::CancelWaitForControl,
            json!({ "waitId": 99 }),
            std::time::Duration::from_millis(50),
        )
        .await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "blocked write must respect cancel timeout"
    );
    assert!(
        conn.pending.lock().is_empty(),
        "cancelled blocked write must clean up pending entry"
    );
    assert!(
        !conn.open.load(Ordering::Relaxed),
        "partial-write timeout must invalidate the connection"
    );
}
