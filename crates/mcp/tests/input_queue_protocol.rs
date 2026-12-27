//! Real MCP transport against a mock socket. A queue approval is not an
//! executed drag; errors must not trigger a screenshot or fallback input.
#![cfg(unix)]

use serde_json::{Value, json};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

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
    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        let req = json!({"jsonrpc":"2.0","id":id,"method":method,"params":params});
        writeln!(self.input, "{req}").expect("write MCP request");
        let mut line = String::new();
        self.output.read_line(&mut line).expect("read MCP reply");
        serde_json::from_str(&line).expect("the host writes JSON lines")
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Value {
        self.request("tools/call", &json!({"name":name,"arguments":arguments}))
    }
}

async fn run_session<H, C>(name: &'static str, mut handle: H, client_fn: C) -> Vec<Value>
where
    H: FnMut(&str, &Value) -> Result<Value, (&'static str, &'static str)> + Send + 'static,
    C: FnOnce(&mut Mcp) + Send + 'static,
{
    let home = PathBuf::from("/tmp").join(format!("as-{name}-{}", std::process::id()));
    fs_err::create_dir(&home).expect("create the fixture home directory");
    let _dir = CleanupDir(home.clone());
    #[cfg(target_os = "macos")]
    let sock_dir = home.join("Library/Application Support/Agent Screen");
    #[cfg(not(target_os = "macos"))]
    let sock_dir = home.join("agent-screen");
    fs_err::create_dir_all(&sock_dir).expect("create the app socket directory");
    let listener =
        UnixListener::bind(sock_dir.join("control-queue.sock")).expect("bind the fake app socket");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept the pipe");
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        let mut calls = Vec::new();
        while let Some(line) = lines.next_line().await.expect("read a request line") {
            let req: Value = serde_json::from_str(&line).expect("the host writes JSON lines");
            let method = req["method"].as_str().expect("a request has a method");
            let reply = if method == "agentReady" {
                json!({"id": req["id"], "result": {}})
            } else {
                calls.push(req.clone());
                match handle(method, &req) {
                    Ok(res) => json!({"id": req["id"], "result": res}),
                    Err((code, msg)) => {
                        json!({"id": req["id"], "error": {"code": code, "message": msg}})
                    }
                }
            };
            write
                .write_all(format!("{reply}\n").as_bytes())
                .await
                .expect("write the reply");
        }
        calls
    });
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_agent-screen-mcp"))
            .arg("--v1")
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &home)
            .env("AGENTSCREEN_INSTANCE", "queue")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("start agent-screen-mcp"),
    );
    tokio::task::spawn_blocking(move || {
        let mut mcp = Mcp {
            input: child.0.stdin.take().expect("child stdin"),
            output: std::io::BufReader::new(child.0.stdout.take().expect("child stdout")),
            next_id: 1,
        };
        mcp.request(
            "initialize",
            &json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":format!("{name}-test"),"version":"1"}}),
        );
        writeln!(mcp.input, "{}", json!({"jsonrpc":"2.0","method":"notifications/initialized"}))
            .expect("write initialized notification");
        client_fn(&mut mcp);
        drop(mcp);
        assert!(child.0.wait().expect("wait for MCP child").success());
    })
    .await
    .expect("MCP client task");
    server.await.expect("mock server task")
}

fn assert_err_text(reply: &Value, expected: &str) {
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    let text = reply["result"]["content"][0]["text"]
        .as_str()
        .expect("reply text");
    assert!(text.contains(expected), "{reply}");
}

fn methods(calls: &[Value]) -> Vec<&str> {
    calls
        .iter()
        .map(|r| r["method"].as_str().expect("request method"))
        .collect()
}

#[tokio::test]
async fn queue_status_and_drag_failure_never_imply_execution() {
    let calls = run_session(
        "queue",
        |method, req| match method {
            "inputQueue" => {
                let action = req["params"]["action"].as_str().expect("an action");
                let state = match action {
                    "request" => "queued",
                    "wait" => "approved",
                    "withdraw" => "stopped",
                    _ => "none",
                };
                Ok(json!({"executorAvailable":true,"grantActive":action=="wait","requests":[{"requestId":42,"state":state}],"note":"Approval does not execute the action."}))
            }
            "drag" if req["params"]["realInput"] == true => {
                Err(("input_pending", "requestId 42; no drag sent; waiting for user approval"))
            }
            "drag" => Ok(json!({"route": "accessibility"})),
            "click" if req["params"]["realInput"] == true => Err((
                "input_pending",
                "The click at (10, 20) waits for the user to allow their pointer. No click was sent, not on the background route either.",
            )),
            "screenshot" => Ok(json!({"width":800,"height":600,"data":"","mimeType":"image/png"})),
            // Keep the isolated listener alive even for a regression,
            // so no failed mock request can launch the installed app.
            _ => Err(("failed", "unexpected mock control call")),
        },
        |mcp| {
            let tools = mcp.request("tools/list", &json!({}));
            assert!(tools["result"]["tools"].as_array().unwrap().iter().any(|t| t["name"] == "input_queue"));
            for action in ["request", "wait", "withdraw", "done"] {
                let mut args = json!({"display_id":7,"action":action,"request_id":42,"operation":"drag-1","reason":"Move a card","timeout_seconds":0});
                if action == "done" {
                    args.as_object_mut().unwrap().remove("request_id");
                }
                let res = mcp.call("input_queue", &args);
                assert_ne!(res["result"]["isError"], true, "{res}");
                assert_eq!(res["result"]["structuredContent"]["executorAvailable"], true);
                if action == "wait" {
                    assert_eq!(res["result"]["structuredContent"]["requests"][0]["state"], "approved");
                }
            }
            assert_eq!(mcp.call("input_queue", &json!({"display_id":7,"action":"request"}))["result"]["isError"], true);
            // done forgets the session's requests; it is refused with a request
            // id before reaching the app, so it cannot succeed and then fail.
            let done = mcp.call("input_queue", &json!({"display_id":7,"action":"done","request_id":42}));
            assert_eq!(done["result"]["isError"], true, "done with request_id must be refused: {done}");
            let drag = |real| json!({"display_id":7,"action":"left_click_drag","start_coordinate":[10,20],"coordinate":[30,40],"real_input":real});
            assert_err_text(&mcp.call("computer", &drag(true)), "no drag sent");
            let changed = mcp.call("computer", &drag(false));
            assert_ne!(changed["result"]["isError"], true, "{changed}");
            assert!(changed["result"]["content"][0]["text"].as_str().unwrap().contains("Input route: accessibility"));
            // A click asks for the user's pointer and, while it waits, sends
            // nothing: no background click, no screenshot.
            assert_err_text(&mcp.call("computer", &json!({"display_id":7,"action":"double_click","coordinate":[10,20],"real_input":true})), "No click was sent");
            assert_eq!(mcp.call("computer", &json!({"display_id":7,"action":"scroll","coordinate":[10,20],"real_input":true}))["result"]["isError"], true);
            // Only the app knows whether the grant can hold a context menu.
            assert_err_text(&mcp.call("computer", &json!({"display_id":7,"action":"right_click","coordinate":[10,20],"real_input":true})), "No click was sent");
            assert_err_text(&mcp.call("computer", &json!({"display_id":7,"action":"middle_click","coordinate":[10,20],"real_input":true})), "show_menu");
        },
    )
    .await;
    assert_eq!(
        methods(&calls),
        [
            "inputQueue",
            "inputQueue",
            "inputQueue",
            "inputQueue",
            "drag",
            "drag",
            "screenshot",
            "click",
            "click"
        ]
    );
    assert_eq!(calls[0]["params"]["operation"], "drag-1");
    assert_eq!(calls[1]["params"]["requestId"], 42);
    assert_eq!(calls[4]["params"]["fromX"], 10.0);
    assert_eq!(calls[4]["params"]["realInput"], true);
    assert_eq!(calls[7]["params"]["realInput"], true);
    assert_eq!(calls[7]["params"]["button"], "left");
    assert_eq!(calls[7]["params"]["count"], 2);
    assert_eq!(calls[8]["params"]["button"], "right");
    assert_eq!(calls[8]["params"]["count"], 1);
    assert_eq!(calls[8]["params"]["realInput"], true);
}

#[tokio::test]
async fn mouse_move_forwards_modifiers_and_reports_delivery() {
    let calls = run_session(
        "hover",
        |method, _| match method {
            "move" => Ok(json!({"route":"posted", "note":"Move only.", "waitedSeconds":1.5})),
            "settle" => Ok(json!({})),
            _ => Err(("failed", "unexpected mock control call")),
        },
        |mcp| {
            let mut args = json!({"display_id":7, "action":"mouse_move", "coordinate":[10,20],
                                  "text":"cmd+shift", "screenshot":false});
            let result = mcp.call("computer", &args);
            let text = result["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("Input route: posted."), "{text}");
            assert!(text.contains("waited 1.5 s"), "{text}");
            assert!(text.contains("Move only."), "{text}");
            args["real_input"] = json!(true);
            assert_err_text(&mcp.call("computer", &args), "real_input applies to");
        },
    )
    .await;
    assert_eq!(methods(&calls), ["move", "settle"]);
    assert_eq!(calls[0]["params"]["modifiers"], json!(["cmd", "shift"]));
}

#[tokio::test]
async fn a_real_element_right_click_shows_the_display_including_the_context_menu() {
    let calls = run_session(
        "contextmenu",
        |method, _| match method {
            "elementAction" => Ok(json!({"route":"real_input", "note":"Menu held"})),
            "screenshot" => Ok(json!({"data":"menu", "mimeType":"image/png"})),
            "windowState" => Ok(json!({"tree":"[9] button"})),
            _ => Err(("failed", "unexpected mock control call")),
        },
        |mcp| {
            let result = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":9,"action":"right_click","real_input":true}),
            );
            let blocks = result["result"]["content"].as_array().unwrap();
            assert_eq!(blocks[0]["text"], "Menu held");
            assert!(blocks[1]["text"].as_str().unwrap().contains("[9] button"));
            assert_eq!(blocks.last().unwrap()["data"], "menu");
        },
    )
    .await;
    assert_eq!(
        methods(&calls),
        ["elementAction", "windowState", "screenshot"]
    );
    assert_eq!(calls[1]["params"]["image"], false);
    assert_eq!(calls[2]["params"]["settle"], true);
}

#[tokio::test]
async fn declining_a_real_click_is_fine_for_every_element_action() {
    let calls = run_session(
        "nofocusclick",
        |method, _| match method {
            "elementAction" => Ok(json!({"route":"ax"})),
            _ => Ok(json!({"tree":"[9] button"})),
        },
        |mcp| {
            let result = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":9,"action":"focus","real_input":false}),
            );
            assert_ne!(result["result"]["isError"], true, "{result}");
        },
    )
    .await;
    assert_eq!(calls[0]["method"], "elementAction");
}

/// A menu press that waits for a real click and comes back `input_pending`
/// reports it and stops: no window state, no second press. The same applies
/// to a real right click at an element's center.
#[tokio::test]
async fn a_pending_menu_press_is_reported_without_a_fallback() {
    let calls = run_session(
        "menu",
        |method, _| match method {
            "elementAction" => Err((
                "input_pending",
                "Go > Previous view needs a real click. No click was sent, and the item was not pressed through accessibility either.",
            )),
            _ => Err(("failed", "unexpected mock control call")),
        },
        |mcp| {
            let tools = mcp.request("tools/list", &json!({}));
            let act = tools["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|t| t["name"] == "act_on_element")
                .unwrap();
            assert_eq!(act["inputSchema"]["properties"]["real_input"]["type"], "boolean");
            let call = |mcp: &mut Mcp, action, real| {
                mcp.call("act_on_element", &json!({"display_id":7,"window_id":8,"element":9,"action":action,"real_input":real}))
            };
            assert_err_text(&call(mcp, "press", json!(true)), "No click was sent");
            assert_err_text(&call(mcp, "right_click", json!(true)), "No click was sent");
            assert_eq!(call(mcp, "focus", json!(true))["result"]["isError"], true);
            assert_eq!(call(mcp, "press", json!("yes"))["result"]["isError"], true);
        },
    )
    .await;
    assert_eq!(methods(&calls), ["elementAction", "elementAction"]);
    assert_eq!(calls[0]["params"]["action"], "press");
    assert_eq!(calls[0]["params"]["realInput"], true);
    assert_eq!(calls[1]["params"]["action"], "right_click");
    assert_eq!(calls[1]["params"]["realInput"], true);
}
