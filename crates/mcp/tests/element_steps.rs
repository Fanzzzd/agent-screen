//! The real MCP binary forwards step actions to an isolated mock socket.
//! No app is launched, no display exists and no Accessibility call runs.
#![cfg(unix)]

use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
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
    fn send(&mut self, msg: &Value) {
        writeln!(self.input, "{msg}").expect("write MCP message");
    }

    fn request(&mut self, method: &str, params: &Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        self.send(&json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}));
        let mut line = String::new();
        self.output.read_line(&mut line).expect("read MCP reply");
        serde_json::from_str(&line).expect("parse MCP reply")
    }

    fn tools(&mut self) -> Vec<Value> {
        self.request("tools/list", &json!({}))["result"]["tools"]
            .as_array()
            .expect("tools array")
            .clone()
    }

    fn call(&mut self, name: &str, arguments: &Value) -> Value {
        self.request("tools/call", &json!({"name":name,"arguments":arguments}))
    }
}

enum Reply {
    Ok(Value),
    Err(&'static str, &'static str),
    Defer,
    Raw(Vec<Value>),
}

async fn run_session<S, H, C>(mut state: S, mut handle: H, client_fn: C) -> S
where
    S: Send + 'static,
    H: FnMut(&mut S, &str, &Value) -> Reply + Send + 'static,
    C: FnOnce(&mut Mcp) + Send + 'static,
{
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let home = PathBuf::from("/tmp").join(format!(
        "as-steps-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs_err::create_dir(&home).expect("create the fixture home directory");
    let _dir = CleanupDir(home.clone());
    #[cfg(target_os = "macos")]
    let sock_dir = home.join("Library/Application Support/Agent Screen");
    #[cfg(not(target_os = "macos"))]
    let sock_dir = home.join("agent-screen");
    fs_err::create_dir_all(&sock_dir).expect("create the app socket directory");
    let listener =
        UnixListener::bind(sock_dir.join("control-steps.sock")).expect("bind the fake app socket");
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.expect("accept mock socket");
        let (read, mut write) = stream.into_split();
        let mut lines = BufReader::new(read).lines();
        while let Some(line) = lines.next_line().await.expect("read control request") {
            let req: Value = serde_json::from_str(&line).expect("control request JSON");
            let method = req["method"].as_str().expect("request method");
            let reply = if method == "agentReady" {
                Reply::Ok(json!({}))
            } else {
                handle(&mut state, method, &req)
            };
            let payloads = match reply {
                Reply::Ok(res) => vec![json!({"id": req["id"], "result": res})],
                Reply::Err(code, message) => {
                    vec![json!({"id": req["id"], "error": {"code": code, "message": message}})]
                }
                Reply::Defer => Vec::new(),
                Reply::Raw(values) => values,
            };
            for payload in payloads {
                write
                    .write_all(format!("{payload}\n").as_bytes())
                    .await
                    .expect("write control reply");
            }
        }
        state
    });
    let mut child = ChildGuard(
        Command::new(env!("CARGO_BIN_EXE_agent-screen-mcp"))
            .arg("--v1")
            .env("HOME", &home)
            .env("XDG_RUNTIME_DIR", &home)
            .env("AGENTSCREEN_INSTANCE", "steps")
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
            &json!({"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"steps-test","version":"1"}}),
        );
        mcp.send(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        client_fn(&mut mcp);
        drop(mcp);
        assert!(child.0.wait().expect("wait for MCP child").success());
    })
    .await
    .expect("MCP client task");
    server.await.expect("mock server task")
}

fn reply_text(reply: &Value) -> &str {
    reply["result"]["content"][0]["text"]
        .as_str()
        .expect("reply text")
}

fn assert_ok(reply: &Value) -> &str {
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    reply_text(reply)
}

fn assert_err(reply: &Value) -> &str {
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    reply_text(reply)
}

fn content_kinds(reply: &Value) -> Vec<&str> {
    reply["result"]["content"]
        .as_array()
        .expect("content array")
        .iter()
        .map(|c| c["type"].as_str().expect("content type"))
        .collect()
}

#[tokio::test]
async fn step_actions_are_advertised_and_forwarded_without_click_fallbacks() {
    let methods = run_session(
        Vec::<String>::new(),
        |methods, method, req| match method {
            "settle" => {
                methods.push(method.into());
                Reply::Ok(json!({}))
            }
            "elementAction" => {
                let p = &req["params"];
                assert_eq!(
                    (&p["displayId"], &p["windowId"], &p["element"]),
                    (&json!(7), &json!(8), &json!(9))
                );
                let action = p["action"].as_str().unwrap();
                assert!(matches!(action, "increment" | "decrement"));
                methods.push(format!("elementAction:{action}"));
                if action == "decrement" {
                    Reply::Err(
                        "failed",
                        "The control did not confirm decrement; inspect its value.",
                    )
                } else {
                    Reply::Ok(json!({}))
                }
            }
            "windowState" => {
                methods.push(method.into());
                Reply::Ok(json!({"tree": "[9] slider value=2", "elements": 1}))
            }
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            let tools = mcp.tools();
            let def = tools.iter().find(|t| t["name"] == "act_on_element").unwrap();
            let actions = def["inputSchema"]["properties"]["action"]["enum"]
                .as_array()
                .unwrap();
            assert!(actions.contains(&json!("increment")) && actions.contains(&json!("decrement")));
            let step = |mcp: &mut Mcp, action| {
                mcp.call(
                    "act_on_element",
                    &json!({"display_id":7,"window_id":8,"element":9,"action":action,"result":"none"}),
                )
            };
            assert_eq!(assert_ok(&step(mcp, "increment")), "Done.");
            assert!(assert_err(&step(mcp, "decrement")).contains("inspect its value"));
            assert_eq!(step(mcp, "step_sideways")["result"]["isError"], true);
        },
    )
    .await;
    assert_eq!(
        methods,
        [
            "elementAction:increment",
            "settle",
            "elementAction:decrement",
        ]
    );
}

#[tokio::test]
async fn subtree_reads_forward_scope_and_keep_change_baselines_separate() {
    let (reads, _) = run_session(
        (0usize, false),
        |(reads, pressed), method, req| {
            let p = &req["params"];
            if p["root"] == 999 {
                return Reply::Err("invalid", "root element 999 is unavailable in this window");
            }
            match method {
                "settle" => Reply::Ok(json!({})),
                "elementAction" => {
                    assert_eq!((&p["element"], &p["root"]), (&json!(10), &json!(2)));
                    *pressed = true;
                    Reply::Ok(json!({}))
                }
                "windowState" => {
                    *reads += 1;
                    let tree = match (p["root"].as_u64(), p["maxDepth"].as_u64()) {
                        (None, None | Some(1)) => "[1] row Sidebar\n[2] table Messages",
                        (Some(2), Some(1)) if *pressed => {
                            "[2] table Messages\n  [10] row Card opened"
                        }
                        (Some(2), Some(1)) => "[2] table Messages\n  [10] row Card",
                        (Some(0), Some(0)) => "[0] window",
                        _ => panic!("unexpected snapshot parameters {p}"),
                    };
                    Reply::Ok(json!({
                        "tree": tree, "elements": 2, "root": p["root"],
                        "depthLimited": p["root"] == 0, "data": "", "mimeType": "image/png"
                    }))
                }
                other => panic!("unexpected method {other}"),
            }
        },
        |mcp| {
            let tools = mcp.tools();
            for name in ["get_window_state", "act_on_element"] {
                let tool = tools.iter().find(|t| t["name"] == name).unwrap();
                assert_eq!(tool["inputSchema"]["properties"]["root"]["type"], "integer");
            }
            for args in [
                json!({"display_id":7,"window_id":8}),
                json!({"display_id":7,"window_id":8,"max_depth":1}),
                json!({"display_id":7,"window_id":8,"root":2,"max_depth":1}),
            ] {
                assert_ne!(mcp.call("get_window_state", &args)["result"]["isError"], true);
            }
            let changed = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":10,"action":"press","root":2,"max_depth":1,"result":"changes"}),
            );
            let text = assert_ok(&changed);
            assert_eq!(content_kinds(&changed), ["text"], "{changed}");
            assert!(text.contains("~ [10] row Card opened"), "{text}");
            assert!(!text.contains("Sidebar") && !text.contains("+ [2]"), "{text}");
            let none = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":10,"action":"press","root":2,"max_depth":1,"result":"none"}),
            );
            assert_eq!(assert_ok(&none), "Done.");
            assert_eq!(none["result"]["content"].as_array().unwrap().len(), 1);
            let zero = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"root":0,"max_depth":0}),
            );
            assert!(assert_ok(&zero).contains("Deeper elements were not read"));
            for name in ["get_window_state", "act_on_element"] {
                let stale = mcp.call(
                    name,
                    &json!({"display_id":7,"window_id":8,"element":10,"action":"press","root":999}),
                );
                let text = assert_err(&stale);
                assert!(text.contains("root element 999") && !text.contains("closed window"), "{text}");
            }
            for root in [json!(-1), json!("2")] {
                let bad = mcp.call("get_window_state", &json!({"display_id":7,"window_id":8,"root":root}));
                assert_eq!(bad["result"]["isError"], true, "{bad}");
            }
        },
    )
    .await;
    // result "none" skips reading windowState (strayed news comes from settle),
    // and rooted actions no longer run a redundant preflight windowState.
    assert_eq!(reads, 5);
}

#[tokio::test]
async fn scoped_actions_keep_success_when_the_root_is_removed() {
    let (_, actions) = run_session(
        (HashSet::<u64>::new(), 0usize),
        |(removed, actions), method, req| {
            let p = &req["params"];
            let root = p["root"].as_u64();
            match method {
                "settle" => Reply::Ok(json!({})),
                "windowState" if removed.contains(&root.unwrap()) => {
                    Reply::Err("invalid", "the root element no longer belongs to this window")
                }
                "windowState" => Reply::Ok(json!({
                    "root": root, "tree": format!("[{}] row", root.unwrap()),
                    "elements": 1, "data": "", "mimeType": "image/png"
                })),
                "elementAction" => {
                    *actions += 1;
                    removed.insert(root.unwrap());
                    Reply::Ok(json!({}))
                }
                other => panic!("unexpected control call {other}"),
            }
        },
        |mcp| {
            for (root, result) in [(11, "none"), (12, "state"), (13, "changes")] {
                let reply = mcp.call(
                    "act_on_element",
                    &json!({"display_id":7,"window_id":8,"root":root,"element":10,"action":"press","result":result}),
                );
                assert_ne!(
                    reply["result"]["isError"], true,
                    "an action that already ran must not report failure: {reply}"
                );
                assert!(reply_text(&reply).starts_with("Done"), "{reply}");
            }
        },
    )
    .await;
    assert_eq!(actions, 3);
}

#[tokio::test]
async fn a_cancelled_wait_for_change_stops_the_apps_wait() {
    let (methods, _) = run_session(
        (Vec::<String>::new(), None::<(Value, Value)>),
        |(methods, waiting), method, req| match method {
            // The app answers a wait only when it ends.
            "waitForChange" => {
                assert_eq!(req["params"]["conditions"]["appears"]["text"], "Delivered");
                assert_eq!(req["params"]["timeoutSeconds"], 120.0);
                *waiting = Some((req["id"].clone(), req["params"]["waitId"].clone()));
                methods.push(method.into());
                Reply::Defer
            }
            "cancelWaitForChange" => {
                let (id, wait) = waiting.take().expect("a running wait");
                assert_eq!(req["params"]["waitId"], wait);
                methods.push(method.into());
                Reply::Raw(vec![
                    json!({"id": id, "error": {"code": "failed", "message": "the wait was cancelled"}}),
                    json!({"id": req["id"], "result": {"cancelled": true}}),
                ])
            }
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            mcp.send(&json!({
                "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                "params": {"name":"wait_for_change","arguments":{"display_id":7,"window_id":8,"appears":{"text":"Delivered"},"timeout_seconds":500}}
            }));
            std::thread::sleep(Duration::from_millis(800));
            mcp.send(&json!({"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3,"reason":"user"}}));
            std::thread::sleep(Duration::from_millis(800));
        },
    )
    .await;
    assert_eq!(methods, ["waitForChange", "cancelWaitForChange"]);
}

/// Every `timeout_seconds` is a number: a fractional wait reaches the app
/// as given, where these waits once refused it as not an integer.
#[tokio::test]
async fn waits_take_fractional_timeouts() {
    let timeouts = run_session(
        Vec::<Value>::new(),
        |timeouts, method, req| match method {
            "waitForControl" => {
                timeouts.push(req["params"]["timeoutSeconds"].clone());
                Reply::Ok(json!({"outcome": "agent", "resolution": "control"}))
            }
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            for tool in mcp.tools() {
                if let Some(timeout) = tool["inputSchema"]["properties"].get("timeout_seconds") {
                    assert_eq!(timeout["type"], "number", "{}", tool["name"]);
                    assert!(timeout["maximum"].is_number(), "{}", tool["name"]);
                }
            }
            let wait = mcp.call(
                "wait_for_control",
                &json!({"display_id": 7, "timeout_seconds": 1.5}),
            );
            assert_ne!(wait["result"]["isError"], true, "{wait}");
        },
    )
    .await;
    assert_eq!(timeouts, [json!(1.5)]);
}

/// computer with `screenshot: false` and `get_window_state` with `image: false`
/// leave the picture out and say so, and the action still settles first.
#[tokio::test]
async fn images_can_be_left_out() {
    let calls = run_session(
        Vec::<String>::new(),
        |calls, method, req| {
            let p = &req["params"];
            let result = match method {
                "key" | "click" | "type" => json!({}),
                "settle" => {
                    json!({"strayed": [{"app": "Notes", "windowId": 41, "placeable": true}]})
                }
                "screenshot" => {
                    json!({"width": 1280, "height": 800, "data": "AAAA", "mimeType": "image/jpeg"})
                }
                "windowState" => {
                    let mut state =
                        json!({"tree": "[9] button \"OK\"", "elements": 1, "window": "\"Notes\""});
                    if p["image"] != false {
                        state["data"] = json!("AAAA");
                        state["mimeType"] = json!("image/jpeg");
                    }
                    state
                }
                other => panic!("unexpected control method {other}"),
            };
            calls.push(format!(
                "{method}:{}",
                p.get("image")
                    .or_else(|| p.get("news"))
                    .unwrap_or(&Value::Null)
            ));
            Reply::Ok(result)
        },
        |mcp| {
            let quiet = mcp.call(
                "computer",
                &json!({"display_id":7,"action":"key","text":"Down","screenshot":false}),
            );
            assert_eq!(content_kinds(&quiet), ["text"], "{quiet}");
            let said = reply_text(&quiet);
            assert!(
                said.contains("without a screenshot") && said.contains("41"),
                "{said}"
            );
            let shot = mcp.call(
                "computer",
                &json!({"display_id":7,"action":"key","text":"Down"}),
            );
            assert_eq!(content_kinds(&shot), ["text", "image"], "{shot}");
            for action in [
                json!({"display_id":7,"action":"left_click","coordinate":[118,202]}),
                json!({"display_id":7,"action":"type","text":"example"}),
            ] {
                let reply = mcp.call("computer", &action);
                assert_eq!(content_kinds(&reply), ["text", "image"], "{reply}");
            }
            let tree = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert_eq!(content_kinds(&tree), ["text"], "{tree}");
            let said = reply_text(&tree);
            assert!(
                said.contains("[9] button") && !said.contains("image shows"),
                "{said}"
            );
            let pictured = mcp.call("get_window_state", &json!({"display_id":7,"window_id":8}));
            assert_eq!(content_kinds(&pictured), ["text", "image"], "{pictured}");
        },
    )
    .await;
    assert_eq!(
        calls,
        [
            "key:null",
            "settle:true",
            "key:null",
            "screenshot:true",
            "click:null",
            "screenshot:true",
            "type:null",
            "screenshot:true",
            "windowState:false",
            "windowState:null"
        ]
    );
}

#[tokio::test]
async fn truncated_reads_never_emit_fake_deletions_or_corrupt_complete_baselines() {
    let seen_wait_baselines = run_session(
        (0usize, Vec::<Value>::new()),
        |(reads, wait_baselines), method, req| match method {
            "settle" | "elementAction" => Reply::Ok(json!({})),
            "windowState" => {
                *reads += 1;
                match *reads {
                    // 1. Complete read establishes baseline [1], [2], [3].
                    1 => Reply::Ok(json!({
                        "tree": "[1] button \"Save\"\n[2] row \"Inbox\"\n[3] row \"Sent\"",
                        "elements": 3,
                        "truncated": false
                    })),
                    // 2. Truncated read omits [3] and edits [1]: must not emit `- [3]`.
                    2 => Reply::Ok(json!({
                        "tree": "[1] button \"Saved\"\n[2] row \"Inbox\"",
                        "elements": 2,
                        "truncated": true,
                        "truncationReasons": ["node_cap"]
                    })),
                    // 3. Complete read returns with [3] still present: must not emit `+ [3]`.
                    3 => Reply::Ok(json!({
                        "tree": "[1] button \"Saved\"\n[2] row \"Inbox\"\n[3] row \"Sent\"",
                        "elements": 3,
                        "truncated": false
                    })),
                    other => panic!("unexpected windowState read #{other}"),
                }
            }
            "waitForChange" => {
                wait_baselines.push(json!({
                    "baseline": req["params"]["baseline"],
                    "baselineTruncated": req["params"]["baselineTruncated"],
                    "baselineTruncationReasons": req["params"].get("baselineTruncationReasons"),
                }));
                Reply::Ok(json!({
                    "outcome": "timedOut",
                    "elements": 2,
                    "truncated": true,
                    "truncationReasons": ["partial_read"],
                    "tree": "[1] button \"Saved\"",
                    "treeTruncated": true,
                    "treeTruncationReasons": ["partial_read"],
                    "waitedSeconds": 0.1
                }))
            }
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            let first = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert!(assert_ok(&first).contains("[3] row \"Sent\""));

            let second = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":1,"action":"press","result":"changes"}),
            );
            let text2 = assert_ok(&second);
            assert!(text2.contains("~ [1] button \"Saved\""), "{text2}");
            assert!(!text2.contains("- [3]"), "bogus deletion on truncated read: {text2}");
            assert!(text2.contains("element budget"), "{text2}");

            // Complete baseline from read 1 merged read 2's edit (~ [1] "Saved") while retaining
            // unseen [3] "Sent", so read 3 sees zero duplicate edits and zero fake `+ [3]` churn.
            let third = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":1,"action":"press","result":"changes"}),
            );
            let text3 = assert_ok(&third);
            assert!(text3.contains("didn't change"), "{text3}");
            assert!(!text3.contains("+ [3]"), "baseline corrupted by truncated read: {text3}");

            // wait_for_change sends complete baseline, receives truncated timeout, and
            // does NOT overwrite the complete baseline.
            let wait = mcp.call(
                "wait_for_change",
                &json!({"display_id":7,"window_id":8,"timeout_seconds":0.1}),
            );
            let wait_text = assert_ok(&wait);
            assert!(wait_text.contains("partial read error"), "{wait_text}");
            assert!(
                wait_text.contains("No observed changes in visited elements"),
                "{wait_text}"
            );

            let wait2 = mcp.call(
                "wait_for_change",
                &json!({"display_id":7,"window_id":8,"timeout_seconds":0.1}),
            );
            assert!(assert_ok(&wait2).contains("timed_out"));
        },
    )
    .await
    .1;
    assert_eq!(seen_wait_baselines.len(), 2);
    assert_eq!(seen_wait_baselines[0]["baselineTruncated"], false);
    assert_eq!(seen_wait_baselines[1]["baselineTruncated"], false);
    assert!(
        seen_wait_baselines[1]["baseline"]
            .as_str()
            .unwrap()
            .contains("[3] row \"Sent\"")
    );
}

#[tokio::test]
async fn direct_window_state_not_found_invalidates_baseline_and_legacy_wait_diffs_sanitize() {
    let seen_baseline = run_session(
        (0usize, Option::<String>::None),
        |(state_reads, seen_baseline), method, req| match method {
            "windowState" => {
                *state_reads += 1;
                match *state_reads {
                    1 => Reply::Ok(json!({
                        "tree": "[1] button \"Old\"\n[2] row \"Stale\"",
                        "elements": 2,
                        "truncated": false
                    })),
                    2 => Reply::Err("not_found", "no window 8 on display 7; see list_windows"),
                    3 => Reply::Ok(json!({
                        "tree": "[1] button \"Fresh\"",
                        "elements": 1,
                        "truncated": false
                    })),
                    other => panic!("unexpected windowState #{other}"),
                }
            }
            "elementAction" => Reply::Ok(json!({
                "menu": "[4] menuitem \"Copy\"",
                "truncated": true,
                "truncationReasons": ["depth_cap", "partial_read"]
            })),
            "waitForChange" => {
                *seen_baseline = req["params"]["baseline"].as_str().map(String::from);
                Reply::Ok(json!({
                    "outcome": "fired",
                    "fired": ["changed"],
                    "baselineFromAgent": true,
                    "changes": "~ [1] button \"Fresh 2\"\n- [2] row \"BeyondCut\"",
                    "tree": "[1] button \"Fresh 2\"",
                    "truncated": true,
                    "treeTruncated": true,
                    "waitedSeconds": 0.2
                }))
            }
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            // Seed baseline for window 8.
            let first = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert!(assert_ok(&first).contains("[2] row \"Stale\""));

            // Direct get_window_state NotFound must invalidate window 8's baseline.
            let gone = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert!(gone["result"]["isError"] == true, "{gone}");

            // Reused window ID 8 must get fresh state without diffing against stale baseline,
            // and legacy wait diffs on truncated final trees must drop bogus `-` deletions.
            let reused = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert!(assert_ok(&reused).contains("[1] button \"Fresh\""));

            let wait = mcp.call(
                "wait_for_change",
                &json!({"display_id":7,"window_id":8,"timeout_seconds":0.2}),
            );
            let wait_text = assert_ok(&wait);
            assert!(
                wait_text.contains("~ [1] button \"Fresh 2\""),
                "{wait_text}"
            );
            assert!(
                !wait_text.contains("- [2]"),
                "stale or bogus deletion leaked: {wait_text}"
            );
            assert!(
                wait_text.contains("deletions omitted while truncated")
                    && !wait_text.contains("- gone"),
                "{wait_text}"
            );

            // Truncated menu completeness surfaces through MCP act_on_element.
            let menu = mcp.call(
                "act_on_element",
                &json!({"display_id":7,"window_id":8,"element":1,"action":"press"}),
            );
            let menu_text = assert_ok(&menu);
            assert!(
                menu_text.contains("Menu read was truncated (depth limit, partial read error)"),
                "{menu_text}"
            );
        },
    )
    .await
    .1;
    assert_eq!(seen_baseline.as_deref(), Some("[1] button \"Fresh\""));
}

#[tokio::test]
async fn wait_for_change_preserves_promoted_partial_diff_from_completeness_aware_daemon() {
    run_session(
        (),
        |(), method, _| match method {
            // Seed a truncated baseline containing only [1] A.
            "windowState" => Reply::Ok(json!({
                "tree": "[1] button \"A\"",
                "elements": 1,
                "truncated": true,
                "truncationReasons": ["node_cap"]
            })),
            // Daemon promoted baseline mid-wait on a complete read revealing [2] B, then fired
            // `changed` on a later partial read where [2] became C. MCP must preserve `~ [2] C`.
            "waitForChange" => Reply::Ok(json!({
                "outcome": "fired",
                "fired": ["changed"],
                "baselineFromAgent": true,
                "changes": "~ [2] statictext \"C\"",
                "tree": "[1] button \"A\"\n[2] statictext \"C\"",
                "truncated": true,
                "truncationReasons": ["node_cap"],
                "treeTruncated": true,
                "treeTruncationReasons": ["node_cap"],
                "waitedSeconds": 0.3
            })),
            other => panic!("unexpected control method {other}"),
        },
        |mcp| {
            let first = mcp.call(
                "get_window_state",
                &json!({"display_id":7,"window_id":8,"image":false}),
            );
            assert!(assert_ok(&first).contains("[1] button \"A\""));

            let wait = mcp.call(
                "wait_for_change",
                &json!({"display_id":7,"window_id":8,"timeout_seconds":0.5}),
            );
            let text = assert_ok(&wait);
            assert!(
                text.contains("~ [2] statictext \"C\""),
                "post-promotion partial diff was dropped: {text}"
            );
            assert!(
                text.contains("deletions omitted while truncated") && !text.contains("- gone"),
                "{text}"
            );
        },
    )
    .await;
}
