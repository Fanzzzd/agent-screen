use super::*;
use crate::core::tests::MockBackend;
use std::time::Duration;
use tokio::io::AsyncBufReadExt as _;

#[tokio::test]
async fn v1_ping_and_diagnostics_work_over_duplex_stream() {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let core = Arc::new(WindowsCore::in_memory());
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(sr, sw, core, ledger, shutdown.clone()));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);

    cw.write_all(br#"{"id":1,"method":"ping","params":{}}"#)
        .await
        .unwrap();
    cw.write_all(b"\n").await.unwrap();

    let mut line = String::new();
    cr.read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 1);
    assert_eq!(reply["result"]["ok"], true);
    assert_eq!(reply["result"]["platform"], "windows");

    drop((cr, cw));
    shutdown.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn mcp_v2_create_and_end_display_cycle_over_duplex_pipe() {
    let (client, server) = tokio::io::duplex(128 * 1024);
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend,
        Duration::from_secs(60),
    ));
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(sr, sw, core, ledger, shutdown.clone()));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);

    // 1. v2 pipe hello handshake.
    let hello = agent_screen_mcp::pipe::Hello::current(env!("CARGO_PKG_VERSION"));
    cw.write_all(&hello.line()).await.unwrap();
    let mut line = String::new();
    cr.read_line(&mut line).await.unwrap();
    let ack: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        ack["result"]["version"],
        agent_screen_mcp::pipe::PIPE_PROTOCOL_VERSION
    );

    // 2. MCP initialize + initialized notification.
    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "test-client", "version": "1.0" }
        }
    });
    write_json_line(&mut cw, &init).await.unwrap();
    line.clear();
    cr.read_line(&mut line).await.unwrap();
    let init_reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(init_reply["id"], 1);
    assert!(init_reply.get("result").is_some());

    let initialized = json!({
        "jsonrpc": "2.0",
        "method": "notifications/initialized"
    });
    write_json_line(&mut cw, &initialized).await.unwrap();

    // 3. Call create_display with omitted width/height (MCP sends null for Option<i64>).
    let create_call = json!({
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {
            "name": "create_display",
            "arguments": {}
        }
    });
    write_json_line(&mut cw, &create_call).await.unwrap();
    line.clear();
    cr.read_line(&mut line).await.unwrap();
    let create_reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(create_reply["id"], 2);
    assert_ne!(create_reply["result"]["isError"], true, "{create_reply}");
    let body_text = create_reply["result"]["content"][0]["text"]
        .as_str()
        .unwrap();
    let created_json: Value = serde_json::from_str(body_text).unwrap();
    let display_id = created_json["display_id"]
        .as_u64()
        .expect("create_display must return display_id");
    assert_eq!(created_json["width"], 1920);
    assert_eq!(created_json["height"], 1080);

    // 4. Call end_display via MCP using the returned display_id.
    let end_call = json!({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {
            "name": "end_display",
            "arguments": { "display_id": display_id }
        }
    });
    write_json_line(&mut cw, &end_call).await.unwrap();
    line.clear();
    cr.read_line(&mut line).await.unwrap();
    let end_reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(end_reply["id"], 3);
    assert_ne!(end_reply["result"]["isError"], true, "{end_reply}");

    drop((cr, cw));
    shutdown.cancel();
    task.await.unwrap();
}

async fn mcp_rpc<R, W>(cr: &mut BufReader<R>, cw: &mut W, req: &Value) -> Value
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    write_json_line(cw, req).await.unwrap();
    let mut line = String::new();
    cr.read_line(&mut line).await.unwrap();
    serde_json::from_str(&line).unwrap()
}

async fn mcp_init_and_create_display<R, W>(cr: &mut BufReader<R>, cw: &mut W) -> u64
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let hello = agent_screen_mcp::pipe::Hello::current(env!("CARGO_PKG_VERSION"));
    cw.write_all(&hello.line()).await.unwrap();
    let mut line = String::new();
    cr.read_line(&mut line).await.unwrap();

    let _ = mcp_rpc(
        cr,
        cw,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-03-26",
                "capabilities": {},
                "clientInfo": { "name": "test-client", "version": "1.0" }
            }
        }),
    )
    .await;
    write_json_line(
        cw,
        &json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }),
    )
    .await
    .unwrap();

    let created = mcp_rpc(
        cr,
        cw,
        &json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "create_display", "arguments": {} }
        }),
    )
    .await;
    let body: Value =
        serde_json::from_str(created["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    body["display_id"].as_u64().unwrap()
}

#[tokio::test]
async fn mcp_v2_computer_exercises_screenshot_and_settle_follow_ups() {
    let (client, server) = tokio::io::duplex(128 * 1024);
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(
        sr,
        sw,
        Arc::clone(&core),
        ledger,
        shutdown,
    ));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);
    let display_id = mcp_init_and_create_display(&mut cr, &mut cw).await;
    backend.add_window(crate::win::windows::WindowInfo {
        hwnd: 3003,
        pid: 901,
        title: "Editor".into(),
        class_name: "Notepad".into(),
        bounds: crate::win::ccd::ScreenRect::new(2600, -1000, 800, 600),
        visible: true,
        minimized: false,
        cloaked: false,
    });

    // 1. computer left_click with screenshot=true (default) -> triggers follow-up `screenshot`.
    let click_reply = mcp_rpc(
        &mut cr,
        &mut cw,
        &json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "computer",
                "arguments": {
                    "display_id": display_id,
                    "action": "left_click",
                    "coordinate": [120, 140]
                }
            }
        }),
    )
    .await;
    assert_ne!(click_reply["result"]["isError"], true, "{click_reply}");
    let blocks = click_reply["result"]["content"].as_array().unwrap();
    assert!(
        blocks
            .iter()
            .any(|b| b["type"] == "image" && b["mimeType"] == "image/png"),
        "expected follow-up PNG screenshot block: {click_reply}"
    );

    // 2. computer type with screenshot=false -> triggers follow-up `settle`.
    let type_reply = mcp_rpc(
        &mut cr,
        &mut cw,
        &json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "computer",
                "arguments": {
                    "display_id": display_id,
                    "action": "type",
                    "text": "abc",
                    "screenshot": false
                }
            }
        }),
    )
    .await;
    assert_ne!(type_reply["result"]["isError"], true, "{type_reply}");
    let header = type_reply["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        header.contains("without a screenshot"),
        "expected settle follow-up text, got: {header}"
    );

    // 3. Dropping the v2 client without calling end_display must release the owned display.
    drop((cr, cw));
    task.await.unwrap();
    assert_eq!(core.diagnostics().managed_displays, 0);
    assert_eq!(core.closed_connection_count(), 0);
    assert_eq!(backend.removed_count(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn abrupt_v2_task_abort_releases_displays_and_reclaims_fence() {
    let (client, server) = tokio::io::duplex(128 * 1024);
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(
        sr,
        sw,
        Arc::clone(&core),
        ledger,
        shutdown,
    ));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);
    let _display_id = mcp_init_and_create_display(&mut cr, &mut cw).await;
    assert_eq!(core.diagnostics().managed_displays, 1);

    // Pause a second in-flight `create_display` worker inside the backend so we can
    // abruptly abort the parent connection task while the worker is still executing.
    let entered = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
    let release = Arc::new((Mutex::new(false), parking_lot::Condvar::new()));
    let entered_hook = Arc::clone(&entered);
    let release_hook = Arc::clone(&release);
    *backend.on_add_display.lock() = Some(Box::new(move || {
        {
            let (lock, cv) = &*entered_hook;
            *lock.lock() = true;
            cv.notify_all();
        }
        let (lock, cv) = &*release_hook;
        let mut go = lock.lock();
        while !*go {
            cv.wait(&mut go);
        }
    }));

    let mut second_create = serde_json::to_vec(&json!({
        "jsonrpc": "2.0",
        "id": 99,
        "method": "tools/call",
        "params": {
            "name": "create_display",
            "arguments": { "new": true }
        }
    }))
    .unwrap();
    second_create.push(b'\n');
    cw.write_all(&second_create).await.unwrap();
    cw.flush().await.unwrap();

    // Wait until the v2 worker is actively inside `add_display`.
    tokio::task::spawn_blocking({
        let entered = Arc::clone(&entered);
        move || {
            let (lock, cv) = &*entered;
            let mut started = lock.lock();
            while !*started {
                cv.wait(&mut started);
            }
        }
    })
    .await
    .unwrap();

    // Abruptly abort the connection task without normal EOF teardown.
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    drop((cr, cw));

    // Display #1 is released synchronously in Drop, while the connection fence MUST
    // remain active until the in-flight worker completes.
    assert_eq!(core.diagnostics().managed_displays, 0);
    assert_eq!(core.closed_connection_count(), 1);
    assert_eq!(backend.removed_count(), 1);

    // Release the blocked worker; it must hit the fence, roll back display #2,
    // and let the Drop reaper finish joining it and reclaim the fence.
    {
        let (lock, cv) = &*release;
        *lock.lock() = true;
        cv.notify_all();
    }

    for _ in 0..100 {
        if core.diagnostics().managed_displays == 0
            && core.closed_connection_count() == 0
            && backend.removed_count() == 2
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(core.diagnostics().managed_displays, 0);
    assert_eq!(core.closed_connection_count(), 0);
    assert_eq!(backend.removed_count(), 2);
}

#[tokio::test]
async fn v1_disconnect_releases_owned_displays() {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let backend = MockBackend::with_primary_monitor();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(
        sr,
        sw,
        Arc::clone(&core),
        ledger,
        shutdown,
    ));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);
    write_json_line(
        &mut cw,
        &json!({
            "id": 1,
            "method": "createDisplay",
            "params": {
                "sessionKey": "v1-drop",
                "client": "CLI",
                "title": "Temp",
                "width": null,
                "height": null,
                "new": false,
                "adoptGroups": null,
                "turns": null
            }
        }),
    )
    .await
    .unwrap();
    let mut line = String::new();
    cr.read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert!(reply["result"]["displayId"].is_u64(), "{reply}");
    assert_eq!(core.diagnostics().managed_displays, 1);

    // Drop client without endDisplay -> owned display must be removed immediately.
    drop((cr, cw));
    task.await.unwrap();
    assert_eq!(core.diagnostics().managed_displays, 0);
    assert_eq!(core.closed_connection_count(), 0);
    assert_eq!(backend.removed_count(), 1);
}

#[cfg(windows)]
#[tokio::test]
async fn real_windows_named_pipe_server_handles_v1_and_v2_clients() {
    use crate::win::pipe_security::server_process_id;
    use std::os::windows::io::AsHandle as _;
    use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};

    async fn connect_bounded(pipe_name: &str, srv: &JoinHandle<io::Result<()>>) -> NamedPipeClient {
        let mut last_err = None;
        for _ in 0..50 {
            assert!(
                !srv.is_finished(),
                "named pipe server exited before client connected"
            );
            match ClientOptions::new().open(pipe_name) {
                Ok(c) => return c,
                Err(err) => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            }
        }
        panic!("failed to connect to {pipe_name} within 1s: {last_err:?}");
    }

    let pipe_name = format!(
        r"\\.\pipe\agent-screen-win-srv-test-{}",
        uuid::Uuid::new_v4().simple()
    );
    let core = Arc::new(WindowsCore::in_memory());
    let shutdown = CancellationToken::new();

    let srv = tokio::spawn(run_named_pipe_server(
        pipe_name.clone(),
        core,
        shutdown.clone(),
    ));
    let client = connect_bounded(&pipe_name, &srv).await;
    assert_eq!(
        server_process_id(client.as_handle()).expect("server pid"),
        std::process::id()
    );
    let (reader, mut writer) = tokio::io::split(client);
    let mut reader = BufReader::new(reader);

    writer
        .write_all(br#"{"id":7,"method":"getDiagnostics","params":{}}"#)
        .await
        .unwrap();
    writer.write_all(b"\n").await.unwrap();

    let mut line = String::new();
    reader.read_line(&mut line).await.unwrap();
    let reply: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"]["platform"], "windows");

    // Second concurrent connection using v2 pipe hello.
    let client2 = connect_bounded(&pipe_name, &srv).await;
    let (r2, mut w2) = tokio::io::split(client2);
    let mut r2 = BufReader::new(r2);
    let hello = agent_screen_mcp::pipe::Hello::current(env!("CARGO_PKG_VERSION"));
    w2.write_all(&hello.line()).await.unwrap();
    let mut ack_line = String::new();
    r2.read_line(&mut ack_line).await.unwrap();
    let ack: Value = serde_json::from_str(&ack_line).unwrap();
    assert_eq!(
        ack["result"]["version"],
        agent_screen_mcp::pipe::PIPE_PROTOCOL_VERSION
    );

    drop((writer, reader, w2, r2));
    shutdown.cancel();
    srv.await.unwrap().unwrap();
}
