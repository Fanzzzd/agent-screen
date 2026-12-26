#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{Notify, mpsc};

struct CleanupDir(PathBuf);
impl Drop for CleanupDir {
    fn drop(&mut self) {
        fs_err::remove_dir_all(&self.0).ok();
    }
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        self.0.kill().ok();
        self.0.wait().ok();
    }
}

struct Mcp {
    input: ChildStdin,
    output: std::io::BufReader<ChildStdout>,
    next_id: u64,
}

impl Mcp {
    fn send(&mut self, msg: &Value) {
        writeln!(self.input, "{msg}").expect("write MCP message");
        self.input.flush().expect("flush MCP message");
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let mut line = String::new();
        self.output.read_line(&mut line).expect("read MCP reply");
        serde_json::from_str(&line).expect("parse MCP reply")
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Value {
        self.request("tools/call", &json!({"name":name,"arguments":arguments}))
    }

    fn send_call(&mut self, name: &str, arguments: &Value) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": { "name": name, "arguments": arguments }
        }));
        id
    }

    fn cancel(&mut self, request_id: u64) {
        self.send(&json!({
            "jsonrpc": "2.0",
            "method": "notifications/cancelled",
            "params": { "requestId": request_id, "reason": "user" }
        }));
    }
}

fn temp_socket() -> (CleanupDir, PathBuf, UnixListener) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let home = PathBuf::from("/tmp").join(format!(
        "as-cancel-err-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs_err::create_dir(&home).expect("create fixture home");
    #[cfg(target_os = "macos")]
    let sock_dir = home.join("Library/Application Support/Agent Screen");
    #[cfg(not(target_os = "macos"))]
    let sock_dir = home.join("agent-screen");
    fs_err::create_dir_all(&sock_dir).expect("create socket dir");
    let listener = UnixListener::bind(sock_dir.join("control-ce.sock")).expect("bind mock socket");
    (CleanupDir(home.clone()), home, listener)
}

fn spawn_mcp(home: &PathBuf) -> (ChildGuard, Mcp) {
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_agent-screen-mcp"))
            .arg("--v1")
            .env("HOME", home)
            .env("XDG_RUNTIME_DIR", home)
            .env("AGENTSCREEN_INSTANCE", "ce")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start agent-screen-mcp"),
    );
    let mut mcp = Mcp {
        input: child.0.stdin.take().expect("stdin"),
        output: std::io::BufReader::new(child.0.stdout.take().expect("stdout")),
        next_id: 1,
    };
    mcp.request(
        "initialize",
        &json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"ce-test","version":"1"}}),
    );
    mcp.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
    (child, mcp)
}

#[tokio::test]
async fn cancelling_input_over_jsonrpc_closes_the_socket_and_reconnects() {
    let (_guard, home, listener) = temp_socket();
    let (_child, mut mcp) = tokio::task::spawn_blocking(move || spawn_mcp(&home))
        .await
        .expect("start MCP client");
    let wait = json!({"display_id":7,"action":"wait","request_id":42,"timeout_seconds":60});
    for (tool, method, args) in [
        (
            "computer",
            "key",
            json!({"display_id":7,"action":"key","text":"Return"}),
        ),
        (
            "computer",
            "click",
            json!({"display_id":7,"action":"left_click","coordinate":[1,2]}),
        ),
        (
            "act_on_element",
            "elementAction",
            json!({"display_id":7,"window_id":8,"element":9,"action":"press"}),
        ),
        ("input_queue", "inputQueue", wait.clone()),
        (
            "input_queue",
            "inputQueue",
            json!({"display_id":7,"action":"withdraw","request_id":42}),
        ),
        (
            "input_queue",
            "inputQueue",
            json!({"display_id":7,"action":"request","operation":"op","reason":"click"}),
        ),
    ] {
        let id = mcp.send_call(tool, &args);
        let (mut lines, _writer, req) = next_input(&listener).await;
        assert_eq!(req["method"], method);
        if method == "inputQueue" {
            assert_eq!(req["params"]["timeout"], 60.0);
        }
        mcp.cancel(id);
        let eof = tokio::time::timeout(Duration::from_secs(1), lines.next_line())
            .await
            .unwrap_or_else(|_| panic!("{tool} {method} kept its socket open"))
            .expect("read socket EOF");
        assert_eq!(eof, None);
    }

    let id = mcp.send_call("input_queue", &wait);
    let (_lines, mut writer, req) = next_input(&listener).await;
    assert_eq!(req["method"], "inputQueue");
    let reply = json!({"id":req["id"],"result":{"status":"completed"}});
    writer
        .write_all(format!("{reply}\n").as_bytes())
        .await
        .expect("write successful queue reply");
    let result = tokio::task::spawn_blocking(move || {
        for line in mcp.output.lines() {
            let response: Value =
                serde_json::from_str(&line.expect("read reply")).expect("MCP reply");
            if response["id"] == id {
                return response;
            }
        }
        panic!("missing reply")
    });
    let reply = tokio::time::timeout(Duration::from_secs(3), result)
        .await
        .expect("timely reply")
        .expect("read task");
    assert_eq!(
        reply["result"]["structuredContent"]["status"], "completed",
        "{reply}"
    );
}

async fn next_input(
    listener: &UnixListener,
) -> (
    tokio::io::Lines<BufReader<tokio::net::unix::OwnedReadHalf>>,
    tokio::net::unix::OwnedWriteHalf,
    Value,
) {
    tokio::time::timeout(Duration::from_secs(3), async {
        let (socket, _) = listener.accept().await.expect("accept input");
        let (reader, writer) = socket.into_split();
        let mut lines = BufReader::new(reader).lines();
        loop {
            let line = lines
                .next_line()
                .await
                .expect("read input")
                .expect("open socket");
            let req: Value = serde_json::from_str(&line).expect("input request JSON");
            if req["method"] != "agentReady" {
                return (lines, writer, req);
            }
        }
    })
    .await
    .expect("input request")
}

#[tokio::test]
async fn every_control_error_emits_structured_content_on_the_wire() {
    let (_guard, home, listener) = temp_socket();
    let queue_summary = json!([{
        "id": 42,
        "peer": "Codex · Main",
        "purpose": "click button",
        "s": 2,
        "expectS": 5,
        "state": "waiting_for_app"
    }]);
    let queue_for_server = queue_summary.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept mock socket");
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        while let Some(line) = lines.next_line().await.expect("read control line") {
            let req: Value = serde_json::from_str(&line).expect("control request json");
            let method = req["method"].as_str().expect("method");
            let reply = match method {
                "agentReady" => json!({"id": req["id"], "result": {}}),
                "reportContext" => json!({
                    "id": req["id"],
                    "error": { "code": "refused", "message": "reports unavailable" }
                }),
                "listWindows" => {
                    let display_id = req["params"]["displayId"].as_i64().unwrap();
                    let error = match display_id {
                        1 => {
                            json!({"code": "ended", "message": "display 1 ended", "currentRun": true})
                        }
                        2 => json!({"code": "takeover", "message": "user took over display 2"}),
                        3 => json!({"code": "blocked", "message": "protected app blocked input"}),
                        4 => json!({"code": "refused", "message": "user refused access"}),
                        5 => json!({"code": "locked", "message": "screen is locked"}),
                        6 => json!({"code": "not_found", "message": "display 6 not found"}),
                        7 => json!({"code": "input_pending", "message": "waiting without queue"}),
                        8 => json!({
                            "code": "input_pending",
                            "message": "waiting with queue",
                            "queue": queue_for_server,
                        }),
                        other => panic!("unexpected display_id {other}"),
                    };
                    json!({"id": req["id"], "error": error})
                }
                other => panic!("unexpected method {other}"),
            };
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .expect("write control reply");
        }
    });

    tokio::task::spawn_blocking(move || {
        let (mut child, mut mcp) = spawn_mcp(&home);
        for (display_id, code, message, expect_queue) in [
            (1, "ended", "display 1 ended", None),
            (2, "takeover", "user took over display 2", None),
            (3, "blocked", "protected app blocked input", None),
            (4, "refused", "user refused access", None),
            (5, "locked", "screen is locked", None),
            (6, "not_found", "display 6 not found", None),
            (7, "input_pending", "waiting without queue", None),
            (
                8,
                "input_pending",
                "waiting with queue",
                Some(queue_summary),
            ),
        ] {
            let reply = mcp.call("list_windows", &json!({"display_id": display_id}));
            let res = &reply["result"];
            assert_eq!(res["isError"], true, "{reply}");
            assert_eq!(res["content"][0]["text"], format!("{code}: {message}"));
            assert_eq!(res["structuredContent"]["code"], code);
            assert_eq!(res["structuredContent"]["message"], message);
            match expect_queue {
                Some(q) => assert_eq!(res["structuredContent"]["queue"], q),
                None => assert!(res["structuredContent"].get("queue").is_none(), "{reply}"),
            }
        }
        let report_err = mcp.call(
            "report_issue",
            &json!({"title": "bug", "expected": "ok", "actual": "bad"}),
        );
        let res = &report_err["result"];
        assert_eq!(res["isError"], true, "{report_err}");
        assert_eq!(res["content"][0]["text"], "refused: reports unavailable");
        assert_eq!(res["structuredContent"]["code"], "refused");
        assert_eq!(res["structuredContent"]["message"], "reports unavailable");

        drop(mcp);
        assert!(child.0.wait().expect("wait mcp").success());
    })
    .await
    .expect("client task");
    server.await.expect("server task");
}

#[tokio::test]
async fn notifications_cancelled_stops_request_help_and_wait_for_control_over_jsonrpc() {
    let (_guard, home, listener) = temp_socket();
    let release_help = Arc::new(Notify::new());
    let (seen_tx, mut seen_rx) = mpsc::unbounded_channel::<(String, Value)>();

    let release_for_server = release_help.clone();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept mock socket");
        let (read, write) = stream.into_split();
        let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
        let writer = tokio::spawn(async move {
            let mut write = write;
            while let Some(line) = out_rx.recv().await {
                if write.write_all(line.as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let mut lines = BufReader::new(read).lines();
        let mut methods = Vec::<String>::new();
        let mut waiting: Option<(Value, Value)> = None;
        while let Some(line) = lines.next_line().await.expect("read control line") {
            let req: Value = serde_json::from_str(&line).expect("control request");
            let method = req["method"].as_str().expect("method").to_string();
            if method == "agentReady" {
                out_tx
                    .send(format!("{}\n", json!({"id": req["id"], "result": {}})))
                    .ok();
                continue;
            }
            methods.push(method.clone());
            seen_tx.send((method.clone(), req["params"].clone())).ok();
            match method.as_str() {
                "requestHelp" => {
                    let out_tx = out_tx.clone();
                    let release = release_for_server.clone();
                    let id = req["id"].clone();
                    tokio::spawn(async move {
                        release.notified().await;
                        out_tx
                            .send(format!(
                                "{}\n",
                                json!({"id": id, "result": {"requestId": 1}})
                            ))
                            .ok();
                    });
                }
                "waitForControl" => {
                    waiting = Some((req["id"].clone(), req["params"]["waitId"].clone()));
                }
                "cancelWaitForControl" => {
                    let (id, wait_id) = waiting.take().expect("running waitForControl");
                    assert_eq!(req["params"]["waitId"], wait_id);
                    out_tx
                        .send(format!(
                            "{}\n",
                            json!({"id": id, "error": {"code": "failed", "message": "the wait was cancelled"}})
                        ))
                        .ok();
                    out_tx
                        .send(format!(
                            "{}\n",
                            json!({"id": req["id"], "result": {"cancelled": true}})
                        ))
                        .ok();
                }
                "listWindows" => {
                    out_tx
                        .send(format!(
                            "{}\n",
                            json!({"id": req["id"], "result": {"windows": []}})
                        ))
                        .ok();
                }
                other => panic!("unexpected method {other}"),
            }
        }
        drop(out_tx);
        writer.await.ok();
        methods
    });

    let (client_tx, mut client_rx) = mpsc::unbounded_channel::<String>();
    let release_for_client = release_help.clone();
    let client = tokio::task::spawn_blocking(move || {
        let (mut child, mut mcp) = spawn_mcp(&home);

        let help_id = mcp.send_call("request_help", &json!({"display_id": 7, "reason": "login"}));
        assert_eq!(client_rx.blocking_recv().as_deref(), Some("requestHelp"));
        mcp.cancel(help_id);
        std::thread::sleep(Duration::from_millis(150));
        release_for_client.notify_waiters();
        std::thread::sleep(Duration::from_millis(150));

        let wait_id = mcp.send_call(
            "wait_for_control",
            &json!({"display_id": 7, "timeout_seconds": 60}),
        );
        assert_eq!(client_rx.blocking_recv().as_deref(), Some("waitForControl"));
        let started = Instant::now();
        mcp.cancel(wait_id);
        assert_eq!(
            client_rx.blocking_recv().as_deref(),
            Some("cancelWaitForControl")
        );
        assert!(started.elapsed() < Duration::from_secs(2));

        let ok = mcp.call("list_windows", &json!({"display_id": 7}));
        assert_ne!(ok["result"]["isError"], true, "{ok}");

        drop(mcp);
        assert!(child.0.wait().expect("wait mcp").success());
    });

    while let Some((method, _)) = seen_rx.recv().await {
        client_tx.send(method).ok();
    }
    client.await.expect("client task");
    let methods = server.await.expect("server task");
    assert_eq!(
        methods,
        [
            "requestHelp",
            "waitForControl",
            "cancelWaitForControl",
            "listWindows"
        ]
    );
}

#[tokio::test]
async fn a_wait_on_a_display_that_ended_with_the_app_says_so() {
    let (_guard, home, listener) = temp_socket();
    let server = tokio::spawn(async move {
        for restarted in [false, true] {
            let (stream, _) = listener.accept().await.expect("accept mock socket");
            let (read, mut write) = stream.into_split();
            let mut lines = BufReader::new(read).lines();
            while let Some(line) = lines.next_line().await.expect("read control line") {
                let req: Value = serde_json::from_str(&line).expect("control request json");
                let reply = match req["method"].as_str().expect("method") {
                    "createDisplay" => {
                        json!({"id": req["id"], "result": {"displayId": 7, "width": 800, "height": 600}})
                    }
                    "screenshot" if restarted => json!({"id": req["id"], "error": {
                        "code": "not_found",
                        "message": "display 7 does not exist; call create_display again"
                    }}),
                    _ => json!({"id": req["id"], "result": {}}),
                };
                write
                    .write_all(format!("{reply}\n").as_bytes())
                    .await
                    .expect("write control reply");
                if !restarted && req["method"] == "createDisplay" {
                    break;
                }
            }
        }
    });

    tokio::task::spawn_blocking(move || {
        let (mut child, mut mcp) = spawn_mcp(&home);
        mcp.call("create_display", &json!({}));
        std::thread::sleep(Duration::from_millis(200));
        let reply = mcp.call(
            "computer",
            &json!({"display_id": 7, "action": "wait", "duration": 0}),
        );
        assert!(
            reply
                .to_string()
                .contains("ended when the Agent Screen app quit"),
            "{reply}"
        );
        drop(mcp);
        assert!(child.0.wait().expect("wait mcp").success());
    })
    .await
    .expect("client task");
    server.await.expect("server task");
}
