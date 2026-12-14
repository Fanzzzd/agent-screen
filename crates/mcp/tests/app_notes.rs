//! App Notes through the real MCP binary against a mock socket (ADR 0037):
//! the tool's actions forward to the app, a credential never leaves the
//! MCP process, and a window's note shows once per session, and again
//! after it changed. No app is launched and no display exists.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

const WECOM: &str = "com.tencent.WeWorkMac";
const WECHAT: &str = "com.tencent.xinWeChat";

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = PathBuf::from("/tmp").join(format!("as-notes-{}", std::process::id()));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir(&path).expect("create the fixture home directory");
        Self(path)
    }

    fn listener(&self) -> tokio::net::UnixListener {
        #[cfg(target_os = "macos")]
        let base = self.0.join("Library/Application Support/Agent Screen");
        #[cfg(not(target_os = "macos"))]
        let base = self.0.join("agent-screen");
        std::fs::create_dir_all(&base).expect("create the app socket directory");
        tokio::net::UnixListener::bind(base.join("control-notes.sock"))
            .expect("bind the fake app socket")
    }

    fn child(&self) -> Client {
        Client(
            Command::new(env!("CARGO_BIN_EXE_agent-screen-mcp"))
                .arg("--v1")
                .env("HOME", &self.0)
                .env("XDG_RUNTIME_DIR", &self.0)
                .env("AGENTSCREEN_INSTANCE", "notes")
                .env_remove("CLAUDE_CODE_SESSION_ID")
                .env_remove("CLAUDE_PROJECT_DIR")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .expect("start agent-screen-mcp"),
        )
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

struct Client(Child);

impl Drop for Client {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

fn note(bundle: &str, text: &str, source: &str) -> Value {
    json!({ "bundleId": bundle, "note": text, "source": source, "bytes": text.len() })
}

/// The app's side: answers each control method the tools call, and returns
/// the calls it served that matter, in order.
#[expect(
    clippy::panic,
    reason = "a mock app that gets a method it never scripted fails the test"
)]
async fn serve_notes(listener: tokio::net::UnixListener) -> Vec<String> {
    let (stream, _) = listener.accept().await.expect("accept the pipe");
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    let mut calls = Vec::new();
    let mut wechat = "WeChat tip.".to_string();
    while let Some(line) = lines.next_line().await.expect("read a request line") {
        let request: Value = serde_json::from_str(&line).expect("the host writes JSON lines");
        let p = &request["params"];
        let method = request["method"]
            .as_str()
            .expect("a request has a method")
            .to_string();
        let result = match method.as_str() {
            "agentReady" | "settle" => json!({}),
            "placeWindow" => json!({
                "windowId": 8,
                "window": { "windowId": 8, "app": "WeCom", "x": 0, "y": 30, "width": 800, "height": 600 },
                "bundleId": WECOM,
                "appNote": note(WECOM, "WeCom tip.", "builtIn"),
            }),
            "windowState" => {
                let (app, bundle, text) = match p["windowId"].as_i64() {
                    Some(8) => ("WeCom", WECOM, "WeCom tip.".to_string()),
                    _ => ("WeChat", WECHAT, wechat.clone()),
                };
                json!({
                    "window": { "windowId": p["windowId"], "app": app, "bundleId": bundle },
                    "tree": "[0] window",
                    "elements": 1,
                    "depthLimited": false,
                    "appNote": note(bundle, &text, "learned"),
                })
            }
            "appNotesGet" if p.get("bundleId").is_none() => json!({
                "notes": [note(WECOM, "WeCom tip.", "builtIn"), note(WECHAT, &wechat, "learned")],
                "maxBytes": 2048,
                "maxApps": 64,
            }),
            "appNotesGet" => note(WECHAT, &wechat, "learned"),
            "appNotesSet" => {
                assert_eq!(p["bundleId"], WECHAT);
                wechat = if p["append"] == true {
                    format!("{wechat}\n{}", p["note"].as_str().expect("a note"))
                } else {
                    p["note"].as_str().expect("a note").to_string()
                };
                let mut reply = note(WECHAT, &wechat, "learned");
                reply["changed"] = json!(true);
                reply
            }
            "appNotesDelete" => {
                assert_eq!(p["bundleId"], WECOM);
                json!({ "bundleId": WECOM, "removed": true, "now": note(WECOM, "WeCom tip.", "builtIn") })
            }
            other => panic!("unexpected control method {other}"),
        };
        if method != "agentReady" && method != "settle" {
            let mut call = method.clone();
            if let Some(action) = p.get("append").and_then(Value::as_bool) {
                call.push_str(if action { ":append" } else { ":set" });
            }
            if p.get("resetDefaults") == Some(&json!(true)) {
                call.push_str(":reset");
            }
            calls.push(call);
        }
        let reply = json!({ "id": request["id"], "result": result });
        write
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .expect("write the reply");
        if method == "appNotesDelete" {
            // The next windowState sees a note another session wrote.
            wechat = "WeChat tip, changed elsewhere.".into();
        }
    }
    calls
}

#[tokio::test]
async fn app_notes_forward_refuse_credentials_and_show_once_per_session() {
    let fixture = Fixture::new();
    let listener = fixture.listener();
    let server = tokio::spawn(serve_notes(listener));
    let mut client = fixture.child();
    tokio::task::spawn_blocking(move || {
        let mut input = client.0.stdin.take().unwrap();
        let mut output = std::io::BufReader::new(client.0.stdout.take().unwrap());
        let mut id = 0;
        let mut exchange = |method: &str, params: Value| -> Value {
            id += 1;
            writeln!(input, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
            if method == "initialize" {
                writeln!(input, "{}", json!({ "jsonrpc": "2.0", "method": "notifications/initialized" })).unwrap();
            }
            let mut line = String::new();
            output.read_line(&mut line).unwrap();
            serde_json::from_str(&line).expect("the host writes JSON lines")
        };
        exchange("initialize", json!({ "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "notes-test", "version": "1" } }));
        let tools = exchange("tools/list", json!({}));
        let tool = tools["result"]["tools"].as_array().unwrap().iter().find(|t| t["name"] == "app_notes").unwrap().clone();
        let description = tool["description"].as_str().unwrap();
        assert!(description.contains("Never store chat messages") && description.contains("credentials"), "{description}");
        assert_eq!(tool["inputSchema"]["required"], json!(["action"]));
        let mut call = |name: &str, arguments: Value| exchange("tools/call", json!({ "name": name, "arguments": arguments }));
        let text = |reply: &Value, i: usize| reply["result"]["content"][i]["text"].as_str().unwrap_or_default().to_string();

        // place_window shows WeCom's note; its first get_window_state doesn't again.
        let placed = call("place_window", json!({ "display_id": 7, "app": "WeCom" }));
        let placed = &placed["result"]["structuredContent"];
        assert_eq!(placed["bundleId"], WECOM, "{placed}");
        assert_eq!(placed["appNote"]["note"], "WeCom tip.", "{placed}");
        assert_eq!(placed["appNote"]["source"], "builtIn");
        let read = call("get_window_state", json!({ "display_id": 7, "window_id": 8, "image": false }));
        assert!(!text(&read, 0).starts_with("App note"), "{read}");
        assert!(text(&read, 0).contains(WECOM), "the header names the bundle id: {read}");

        // The first read of WeChat shows its note first, the second doesn't.
        let first = call("get_window_state", json!({ "display_id": 7, "window_id": 9, "image": false }));
        assert!(text(&first, 0).starts_with(&format!("App note for {WECHAT} (learned")), "{first}");
        assert!(text(&first, 0).ends_with("WeChat tip."), "{first}");
        let again = call("get_window_state", json!({ "display_id": 7, "window_id": 9, "image": false }));
        assert!(!text(&again, 0).contains("App note"), "{again}");

        // A credential never reaches the app.
        let secret = call("app_notes", json!({ "action": "set", "bundle_id": WECHAT, "note": "login password=hunter22!" }));
        assert_eq!(secret["result"]["isError"], true, "{secret}");
        assert!(text(&secret, 0).contains("never credentials"), "{secret}");
        let too_long = call("app_notes", json!({ "action": "append", "bundle_id": WECHAT, "note": "x".repeat(2049) }));
        assert_eq!(too_long["result"]["isError"], true, "{too_long}");
        let bad = call("app_notes", json!({ "action": "get", "bundle_id": "not a bundle" }));
        assert_eq!(bad["result"]["isError"], true, "{bad}");
        let missing = call("app_notes", json!({ "action": "delete" }));
        assert!(text(&missing, 0).contains("bundle_id is required"), "{missing}");

        // CRUD forwards; what the session wrote doesn't show again.
        let appended = call("app_notes", json!({ "action": "append", "bundle_id": WECHAT, "note": "- Press Return to send." }));
        assert_eq!(appended["result"]["structuredContent"]["note"], "WeChat tip.\n- Press Return to send.", "{appended}");
        let after_write = call("get_window_state", json!({ "display_id": 7, "window_id": 9, "image": false }));
        assert!(!text(&after_write, 0).contains("App note"), "{after_write}");
        let got = call("app_notes", json!({ "action": "get", "bundle_id": WECHAT }));
        assert_eq!(got["result"]["structuredContent"]["source"], "learned");
        let listed = call("app_notes", json!({ "action": "list" }));
        assert_eq!(listed["result"]["structuredContent"]["notes"].as_array().unwrap().len(), 2);
        let set = call("app_notes", json!({ "action": "set", "bundle_id": WECHAT, "note": "Only this." }));
        assert_eq!(set["result"]["structuredContent"]["changed"], true);
        let reset = call("app_notes", json!({ "action": "reset", "bundle_id": WECOM }));
        assert_eq!(reset["result"]["structuredContent"]["now"]["source"], "builtIn", "{reset}");

        // A note another session changed shows once more.
        let changed = call("get_window_state", json!({ "display_id": 7, "window_id": 9, "image": false }));
        assert!(text(&changed, 0).ends_with("WeChat tip, changed elsewhere."), "{changed}");
    })
    .await
    .unwrap();
    let calls = server.await.unwrap();
    assert_eq!(
        calls,
        [
            "placeWindow",
            "windowState",
            "windowState",
            "windowState",
            "appNotesSet:append",
            "windowState",
            "appNotesGet",
            "appNotesGet",
            "appNotesSet:set",
            "appNotesDelete:reset",
            "windowState",
        ]
    );
}
