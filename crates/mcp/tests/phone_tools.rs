//! End-to-end MCP host tests for connected phone tools (`list_phones`,
//! `connect_phone`, `disconnect_phone`, `phone_action`, `phone_ui_tree`,
//! `phone_act_on_element`, `phone_control`) against an in-process fake app.
#![cfg(unix)]

use agent_screen_mcp::AppLink;
use agent_screen_mcp::endpoint::{Reader, Writer};
use agent_screen_mcp::host::{self, Client};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn fake_phone_app(requests: Arc<Mutex<Vec<Value>>>) -> AppLink {
    AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (mut app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let requests = requests.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(app_reads).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let request: Value = serde_json::from_str(&line).unwrap();
                let method = request["method"].as_str().unwrap();
                requests.lock().unwrap().push(request.clone());
                let reply = match method {
                    "listPhones" => json!({
                        "id": request["id"],
                        "result": {
                            "phones": [{
                                "phoneId": "android:emulator-5554",
                                "name": "Pixel 8",
                                "platform": "android",
                                "available": true,
                                "isPhysical": false,
                                "width": 1080,
                                "height": 2400,
                                "scale": 2.625,
                                "takeover": false
                            }]
                        }
                    }),
                    "connectPhone" => json!({
                        "id": request["id"],
                        "result": {
                            "phoneId": "android:emulator-5554",
                            "name": "Pixel 8",
                            "platform": "android",
                            "width": 1080,
                            "height": 2400,
                            "scale": 2.625,
                            "image": "iVBORw0KGgo=",
                            "mimeType": "image/png"
                        }
                    }),
                    "phoneAction" => {
                        if request["params"]["action"] == "tap"
                            && request["params"]["coordinate"] == json!([10.0, 10.0])
                        {
                            json!({
                                "id": request["id"],
                                "error": {
                                    "code": "TAKEOVER_ACTIVE",
                                    "message": "The user took over Pixel 8. Call phone_control(action: 'wait_for_control') to wait for hand-back."
                                }
                            })
                        } else {
                            json!({
                                "id": request["id"],
                                "result": {
                                    "phoneId": "android:emulator-5554",
                                    "action": request["params"]["action"],
                                    "image": "iVBORw0KGgo=",
                                    "mimeType": "image/png",
                                    "width": 1080,
                                    "height": 2400
                                }
                            })
                        }
                    }
                    "phoneUiTree" => json!({
                        "id": request["id"],
                        "result": {
                            "phoneId": "android:emulator-5554",
                            "width": 1080,
                            "height": 2400,
                            "totalElements": 1,
                            "tree": "[1] button \"Continue\" (540, 1800) 400x120"
                        }
                    }),
                    "phoneActOnElement" => json!({
                        "id": request["id"],
                        "result": {
                            "phoneId": "android:emulator-5554",
                            "element": 1,
                            "action": "tap",
                            "center": [540.0, 1800.0],
                            "image": "iVBORw0KGgo=",
                            "mimeType": "image/png",
                            "width": 1080,
                            "height": 2400
                        }
                    }),
                    "phoneControl" => json!({
                        "id": request["id"],
                        "result": {
                            "phoneId": "android:emulator-5554",
                            "state": "handed_back",
                            "answer": "continue signing in"
                        }
                    }),
                    "disconnectPhone" => json!({
                        "id": request["id"],
                        "result": {
                            "phoneId": "android:emulator-5554",
                            "disconnected": true
                        }
                    }),
                    _ => json!({ "id": request["id"], "result": {} }),
                };
                app_writes
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .unwrap();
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
        .unwrap();
    let line = lines.next_line().await.unwrap().unwrap();
    serde_json::from_str(&line).unwrap()
}

#[tokio::test]
async fn phone_tools_round_trip_through_mcp_host() {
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
            Default::default(),
        )
        .await
        .unwrap();
    });

    let mut lines = BufReader::new(client_reads).lines();
    let init = send(
        &mut client_writes,
        &mut lines,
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
    client_writes
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","method":"notifications/initialized"})
            )
            .as_bytes(),
        )
        .await
        .unwrap();

    // 1. list_phones
    let listed = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": { "name": "list_phones", "arguments": {} }
        }),
    )
    .await;
    assert!(listed["result"]["isError"].is_null());
    assert_eq!(
        listed["result"]["structuredContent"]["phones"][0]["phoneId"],
        "android:emulator-5554"
    );

    // 2. connect_phone returns metadata text + screenshot image
    let connected = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "connect_phone",
                "arguments": {
                    "phone_id": "android:emulator-5554",
                    "user_instruction": "open settings"
                }
            }
        }),
    )
    .await;
    let blocks = connected["result"]["content"].as_array().unwrap();
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0]["type"], "text");
    assert_eq!(blocks[1]["type"], "image");
    assert_eq!(blocks[1]["mimeType"], "image/png");

    // 3. phone_action forwards params and returns metadata + image
    let tapped = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "phone_action",
                "arguments": {
                    "phone_id": "android:emulator-5554",
                    "action": "tap",
                    "coordinate": [540, 1200]
                }
            }
        }),
    )
    .await;
    assert!(tapped["result"]["isError"].is_null());
    assert_eq!(tapped["result"]["content"][1]["type"], "image");

    // 4. Takeover error propagates cleanly as isError
    let blocked = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 5,
            "method": "tools/call",
            "params": {
                "name": "phone_action",
                "arguments": {
                    "phone_id": "android:emulator-5554",
                    "action": "tap",
                    "coordinate": [10, 10]
                }
            }
        }),
    )
    .await;
    assert_eq!(blocked["result"]["isError"], true);
    assert!(
        blocked["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("took over")
    );

    // 5. phone_ui_tree + phone_act_on_element
    let tree = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 6,
            "method": "tools/call",
            "params": {
                "name": "phone_ui_tree",
                "arguments": { "phone_id": "android:emulator-5554" }
            }
        }),
    )
    .await;
    assert!(
        tree["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("[1] button")
    );

    let acted = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "phone_act_on_element",
                "arguments": {
                    "phone_id": "android:emulator-5554",
                    "element": 1,
                    "action": "tap"
                }
            }
        }),
    )
    .await;
    assert!(acted["result"]["isError"].is_null());
    assert_eq!(acted["result"]["content"][1]["type"], "image");

    // 6. phone_control & disconnect_phone
    let waited = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 8,
            "method": "tools/call",
            "params": {
                "name": "phone_control",
                "arguments": {
                    "phone_id": "android:emulator-5554",
                    "action": "wait_for_control"
                }
            }
        }),
    )
    .await;
    assert_eq!(
        waited["result"]["structuredContent"]["state"],
        "handed_back"
    );

    let disconnected = send(
        &mut client_writes,
        &mut lines,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {
                "name": "disconnect_phone",
                "arguments": { "phone_id": "android:emulator-5554" }
            }
        }),
    )
    .await;
    assert_eq!(
        disconnected["result"]["structuredContent"]["disconnected"],
        true
    );

    drop(client_writes);
    server.await.unwrap();

    let methods: Vec<String> = requests
        .lock()
        .unwrap()
        .iter()
        .map(|r| r["method"].as_str().unwrap().to_string())
        .collect();
    for expected in [
        "listPhones",
        "connectPhone",
        "phoneAction",
        "phoneUiTree",
        "phoneActOnElement",
        "phoneControl",
        "disconnectPhone",
    ] {
        assert!(
            methods.iter().any(|m| m == expected),
            "missing control method {expected} in {methods:?}"
        );
    }
}
