use super::*;
use crate::core::semantic_mock::SemanticMockBackend;
use std::time::Duration;
use tokio::io::AsyncBufReadExt as _;

async fn send_mcp_call<W: AsyncWrite + Unpin>(
    cw: &mut W,
    cr: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    id: u64,
    name: &str,
    arguments: Value,
) -> Value {
    let req = json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "tools/call",
        "params": {
            "name": name,
            "arguments": arguments,
        }
    });
    let mut line = serde_json::to_string(&req).unwrap();
    line.push('\n');
    cw.write_all(line.as_bytes()).await.unwrap();
    cw.flush().await.unwrap();

    let mut reply_line = String::new();
    cr.read_line(&mut reply_line).await.unwrap();
    serde_json::from_str(&reply_line).unwrap()
}

async fn handshake_and_create_display(
    cw: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    cr: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
) -> i64 {
    let hello = agent_screen_mcp::pipe::Hello::current(env!("CARGO_PKG_VERSION"));
    cw.write_all(&hello.line()).await.unwrap();
    let mut ack_line = String::new();
    cr.read_line(&mut ack_line).await.unwrap();
    let ack: Value = serde_json::from_str(&ack_line).unwrap();
    assert_eq!(
        ack["result"]["version"],
        agent_screen_mcp::pipe::PIPE_PROTOCOL_VERSION
    );

    let init = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": { "name": "win-semantic-test", "version": "0.1" }
        }
    });
    let mut init_line = serde_json::to_string(&init).unwrap();
    init_line.push('\n');
    cw.write_all(init_line.as_bytes()).await.unwrap();
    let mut init_reply = String::new();
    cr.read_line(&mut init_reply).await.unwrap();
    let init_val: Value = serde_json::from_str(&init_reply).unwrap();
    assert!(init_val.get("result").is_some());
    cw.write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    cw.flush().await.unwrap();

    let created = send_mcp_call(
        cw,
        cr,
        2,
        "create_display",
        json!({ "title": "Semantic Test" }),
    )
    .await;
    assert_ne!(created["result"]["isError"], json!(true));
    let text = created["result"]["content"][0]["text"].as_str().unwrap();
    let parsed: Value = serde_json::from_str(text).unwrap();
    parsed["display_id"].as_i64().unwrap()
}

#[tokio::test]
async fn mcp_v2_exercises_window_state_element_action_computer_and_input_queue() {
    let (client, server) = tokio::io::duplex(256 * 1024);
    let backend = SemanticMockBackend::with_primary_and_window();
    let core = Arc::new(WindowsCore::with_backend_and_watchdog(
        backend.clone(),
        Duration::from_secs(60),
    ));
    let ledger = Arc::new(Ledger::default());
    let shutdown = CancellationToken::new();

    let (sr, sw) = tokio::io::split(server);
    let task = tokio::spawn(serve_connection(sr, sw, core, ledger, shutdown.clone()));

    let (cr, mut cw) = tokio::io::split(client);
    let mut cr = BufReader::new(cr);
    let display_id = handshake_and_create_display(&mut cw, &mut cr).await;

    // 4. get_window_state returns UIA tree + window PNG image.
    let ws = send_mcp_call(
        &mut cw,
        &mut cr,
        3,
        "get_window_state",
        json!({ "display_id": display_id, "window_id": 9001 }),
    )
    .await;
    assert_ne!(ws["result"]["isError"], json!(true));
    let ws_content = ws["result"]["content"].as_array().unwrap();
    let ws_text = ws_content[0]["text"].as_str().unwrap();
    assert!(ws_text.contains("[1] button \"Submit\""));
    assert!(!ws_text.contains("topsecret"));
    assert!(ws_content.iter().any(|c| c["type"] == "image"));

    // 5. act_on_element(press) invokes UIA and follows up cleanly.
    let act = send_mcp_call(
        &mut cw,
        &mut cr,
        4,
        "act_on_element",
        json!({
            "display_id": display_id,
            "window_id": 9001,
            "element": 1,
            "action": "press",
            "result": "none"
        }),
    )
    .await;
    assert_ne!(act["result"]["isError"], json!(true));

    // 6. act_on_element(read_text) returns Value + Selected text.
    let read = send_mcp_call(
        &mut cw,
        &mut cr,
        5,
        "act_on_element",
        json!({
            "display_id": display_id,
            "window_id": 9001,
            "element": 3,
            "action": "read_text"
        }),
    )
    .await;
    assert_ne!(read["result"]["isError"], json!(true));
    let read_text = read["result"]["content"][0]["text"].as_str().unwrap();
    assert!(read_text.contains("hello notes"));
    assert!(read_text.contains("notes"));

    verify_computer_and_queue_tools(&mut cw, &mut cr, display_id).await;

    let ended = send_mcp_call(
        &mut cw,
        &mut cr,
        10,
        "end_display",
        json!({ "display_id": display_id }),
    )
    .await;
    assert_ne!(ended["result"]["isError"], json!(true));

    drop((cr, cw));
    shutdown.cancel();
    task.await.unwrap();
}

async fn verify_computer_and_queue_tools(
    cw: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    cr: &mut BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>,
    display_id: i64,
) {
    let mv = send_mcp_call(
        cw,
        cr,
        6,
        "computer",
        json!({
            "display_id": display_id,
            "action": "mouse_move",
            "coordinate": [180, 160],
            "screenshot": false
        }),
    )
    .await;
    assert_ne!(mv["result"]["isError"], json!(true));

    let cp = send_mcp_call(
        cw,
        cr,
        7,
        "computer",
        json!({ "display_id": display_id, "action": "cursor_position" }),
    )
    .await;
    assert_ne!(cp["result"]["isError"], json!(true));
    let cp_text = cp["result"]["content"][0]["text"].as_str().unwrap();
    assert!(cp_text.contains("(180, 160)") || cp_text.contains("(180.0, 160.0)"));

    let sc = send_mcp_call(
        cw,
        cr,
        8,
        "computer",
        json!({
            "display_id": display_id,
            "action": "scroll",
            "coordinate": [180, 160],
            "scroll_direction": "down",
            "scroll_amount": 3,
            "screenshot": false
        }),
    )
    .await;
    assert_ne!(sc["result"]["isError"], json!(true));

    let iq = send_mcp_call(
        cw,
        cr,
        9,
        "input_queue",
        json!({ "display_id": display_id, "action": "status" }),
    )
    .await;
    assert_ne!(iq["result"]["isError"], json!(true));
    let iq_val: Value =
        serde_json::from_str(iq["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(iq_val["mode"], "ask");
}
