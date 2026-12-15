use super::*;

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
fn change_baselines_are_separate_for_roots_and_traversal_depths() {
    let control = Control::default();
    let full = agent_screen_model::tree::Scope::default();
    let shallow = agent_screen_model::tree::Scope {
        root: None,
        max_depth: Some(1),
    };
    let pane = agent_screen_model::tree::Scope {
        root: Some(2),
        max_depth: Some(1),
    };
    assert_eq!(control.swap_tree(7, 8, full, "full".into(), false), None);
    assert_eq!(
        control.swap_tree(7, 8, shallow, "shallow".into(), false),
        None
    );
    assert_eq!(control.swap_tree(7, 8, pane, "pane".into(), false), None);
    assert_eq!(
        control.swap_tree(7, 8, pane, "new pane".into(), false),
        Some("pane".into())
    );
    assert_eq!(
        control.swap_tree(7, 8, full, "new full".into(), false),
        Some("full".into())
    );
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
fn control_error_code_round_trips_and_detects_unknown_method() {
    for (raw, expected) in [
        ("invalid", ErrorCode::Invalid),
        ("not_found", ErrorCode::NotFound),
        ("off_screen", ErrorCode::OffScreen),
        ("ended", ErrorCode::Ended),
        ("front_blocked", ErrorCode::FrontBlocked),
        ("takeover", ErrorCode::Takeover),
        ("app_busy", ErrorCode::AppBusy),
        ("input_pending", ErrorCode::InputPending),
        ("unavailable", ErrorCode::Unavailable),
        ("failed", ErrorCode::Failed),
        ("away", ErrorCode::Away),
        ("unsupported", ErrorCode::Unsupported),
        ("window_pending", ErrorCode::WindowPending),
        ("blocked", ErrorCode::Blocked),
        ("locked", ErrorCode::Locked),
        ("permission", ErrorCode::Permission),
        ("disabled", ErrorCode::Disabled),
        ("window_in_use", ErrorCode::WindowInUse),
        ("future_code", ErrorCode::Other("future_code".into())),
    ] {
        let parsed = ErrorCode::parse(raw);
        assert_eq!(parsed, expected);
        assert_eq!(parsed.as_str(), raw);
    }

    let legacy = ControlError::invalid("unknown method waitForChange");
    assert!(legacy.is_unknown_method());
    let future = ControlError::new("unknown_method", "no handler");
    assert!(future.is_unknown_method());
    let other_invalid = ControlError::invalid("display_id is required");
    assert!(!other_invalid.is_unknown_method());
    // `ControlError` implements `std::error::Error`.
    let err_ref: &dyn std::error::Error = &legacy;
    assert_eq!(err_ref.to_string(), "invalid: unknown method waitForChange");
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
