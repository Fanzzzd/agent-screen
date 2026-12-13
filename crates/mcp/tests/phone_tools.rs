//! MCP host tests for a connected phone through the one display API
//! (ADR 0033): `use_display` with `phone` attaches, and `computer`,
//! `get_window_state` and `end_display` take the phone's `display_id`,
//! against an in-process fake app.
#![cfg(unix)]

use agent_screen_mcp::AppLink;
use agent_screen_mcp::endpoint::{Reader, Writer};
use agent_screen_mcp::host::{self, Client};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const PHONE: u64 = 0x7E00_0000;

fn fake_phone_app(requests: Arc<Mutex<Vec<Value>>>) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let requests = requests.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value =
                    serde_json::from_str(&line).expect("the host writes JSON lines");
                let method = request["method"].as_str().expect("a request has a method");
                requests
                    .lock()
                    .expect("the request log lock is not poisoned")
                    .push(request.clone());
                let result = match method {
                    "useDisplay" => json!({
                        "displayId": PHONE,
                        "displayKind": "phone",
                        "phoneId": "android:emulator-5554",
                        "name": "Pixel 8",
                        "platform": "android",
                        "width": 1080,
                        "height": 2400,
                        "scale": 1.0,
                        "reused": false,
                        "phones": [{
                            "displayId": PHONE,
                            "phoneId": "android:emulator-5554",
                            "name": "Pixel 8",
                            "platform": "android",
                            "available": true,
                            "attached": true,
                            "samePhoneAs": "ios-mirror:default"
                        }],
                        "data": "iVBORw0KGgo=",
                        "mimeType": "image/png"
                    }),
                    "screenshot" => json!({
                        "data": "iVBORw0KGgo=",
                        "mimeType": "image/png",
                        "width": 1080,
                        "height": 2400
                    }),
                    "windowState" => json!({
                        "window": "Android \"Pixel 8\"",
                        "elements": 1,
                        "tree": "[1] button \"Continue\" (540, 1800) 400x120",
                        "depthLimited": false,
                        "data": "iVBORw0KGgo=",
                        "mimeType": "image/png"
                    }),
                    "endDisplay" => json!({
                        "ended": true,
                        "displayKind": "phone",
                        "note": "Detached from the phone. Nothing on it was closed."
                    }),
                    _ => json!({}),
                };
                let reply = json!({ "id": request["id"], "result": result });
                app_writes
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write the reply");
            }
        });
        (
            Box::new(host_reads) as Reader,
            Box::new(host_writes) as Writer,
        )
    }))
}

async fn send(
    writer: &mut tokio::io::DuplexStream,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
    request: Value,
) -> Value {
    writer
        .write_all(format!("{request}\n").as_bytes())
        .await
        .expect("write the request");
    let line = lines
        .next_line()
        .await
        .expect("read the reply")
        .expect("the host answered before closing");
    serde_json::from_str(&line).expect("the host writes JSON lines")
}

/// Initialize the host as a client would, and say the client is ready.
async fn handshake(
    writer: &mut tokio::io::DuplexStream,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::DuplexStream>>,
) {
    let init = send(
        writer,
        lines,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-06-18",
                "capabilities": {},
                "clientInfo": { "name": "phone-test", "version": "1" }
            }
        }),
    )
    .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "agent-screen");
    writer
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .as_bytes(),
        )
        .await
        .expect("write the initialized notification");
}

#[tokio::test]
async fn a_phone_goes_through_use_display_and_the_display_tools() {
    let requests: Arc<Mutex<Vec<Value>>> = Arc::default();
    let (mut client_writes, host_reads) = tokio::io::duplex(1 << 16);
    let (host_writes, client_reads) = tokio::io::duplex(1 << 16);
    let app_link = fake_phone_app(requests.clone());
    let server = tokio::spawn(async move {
        host::serve(
            BufReader::new(host_reads),
            host_writes,
            Client::this_process(),
            app_link,
            Arc::default(),
        )
        .await
        .expect("the host served until the client closed");
    });
    let mut lines = BufReader::new(client_reads).lines();
    handshake(&mut client_writes, &mut lines).await;
    let mut id = 1;
    let mut call = async |name: &str, arguments: Value| {
        id += 1;
        send(
            &mut client_writes,
            &mut lines,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "tools/call",
                "params": { "name": name, "arguments": arguments }
            }),
        )
        .await
    };

    // The listed tools have no phone-only entries.
    let attached = call(
        "use_display",
        json!({ "phone": "pixel", "user_instruction": "test my app on the phone" }),
    )
    .await;
    let content = attached["result"]["content"].as_array().unwrap();
    assert!(attached["result"]["isError"].is_null(), "{attached}");
    assert_eq!(content.last().unwrap()["type"], "image", "{attached}");
    let reply: Value = serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(reply["display_kind"], "phone");
    assert_eq!(reply["display_id"], PHONE);
    assert_eq!(reply["phones"][0]["phone_id"], "android:emulator-5554");
    assert_eq!(reply["phones"][0]["same_phone_as"], "ios-mirror:default");

    let refused = call("use_display", json!({ "phone": "any", "screen": "main" })).await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");

    let tapped = call(
        "computer",
        json!({ "display_id": PHONE, "action": "left_click", "coordinate": [540, 1800] }),
    )
    .await;
    assert!(tapped["result"]["isError"].is_null(), "{tapped}");

    let state = call(
        "get_window_state",
        json!({ "display_id": PHONE, "window_id": 1 }),
    )
    .await;
    let text = state["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Continue"), "{state}");

    // On a phone, open alone opens a URL; elsewhere app stays required.
    let opened = call(
        "launch_app",
        json!({ "display_id": PHONE, "open": "https://example.com/?a=1&b=2" }),
    )
    .await;
    assert!(opened["result"]["isError"].is_null(), "{opened}");
    let refused = call(
        "launch_app",
        json!({ "display_id": 7, "open": "https://a.test" }),
    )
    .await;
    assert_eq!(refused["result"]["isError"], true, "{refused}");

    let ended = call("end_display", json!({ "display_id": PHONE })).await;
    let text = ended["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("\"phone\""), "{ended}");

    drop(client_writes);
    server.await.unwrap();

    let requests = requests
        .lock()
        .expect("the request log lock is not poisoned");
    let used = requests
        .iter()
        .find(|r| r["method"] == "useDisplay")
        .unwrap();
    assert_eq!(used["params"]["phone"], "pixel");
    assert_eq!(
        used["params"]["userInstruction"],
        "test my app on the phone"
    );
    let click = requests.iter().find(|r| r["method"] == "click").unwrap();
    let launches: Vec<_> = requests
        .iter()
        .filter(|r| r["method"] == "launchApp")
        .collect();
    assert_eq!(
        launches.len(),
        1,
        "launch_app without app off a phone must not reach the app"
    );
    assert_eq!(
        launches[0]["params"]["open"],
        "https://example.com/?a=1&b=2"
    );
    assert!(launches[0]["params"]["app"].is_null());
    assert_eq!(click["params"]["displayId"], PHONE);
    assert_eq!(
        requests
            .iter()
            .filter(|r| r["method"] == "useDisplay")
            .count(),
        1,
        "use_display with both phone and screen must not reach the app"
    );
}
