use super::args;
use crate::control::{AppLink, Control};
use crate::session::Session;
use crate::tools::run;
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{Notify, mpsc};
use tokio_util::sync::CancellationToken;

fn session() -> Session {
    Session {
        key: "k".into(),
        client: "test".into(),
        folder: "proj".into(),
    }
}

pub(super) struct GatedApp {
    pub(super) link: AppLink,
    pub(super) control: Control,
    pub(super) requests: Arc<Mutex<Vec<(String, Value)>>>,
    pub(super) arrived_rx: mpsc::UnboundedReceiver<String>,
    pub(super) release: Arc<Notify>,
}

pub(super) fn gated_app(hold_method: &'static str, hold_reply: Value) -> GatedApp {
    let requests = Arc::new(Mutex::new(Vec::<(String, Value)>::new()));
    let (arrived_tx, arrived_rx) = mpsc::unbounded_channel();
    let release = Arc::new(Notify::new());

    let seen = requests.clone();
    let notify_release = release.clone();
    let link = AppLink::InProcess(Arc::new(move || {
        let (host_writes, app_reads) = tokio::io::duplex(1 << 16);
        let (app_writes, host_reads) = tokio::io::duplex(1 << 16);
        let (seen, arrived_tx, notify_release, hold_reply) = (
            seen.clone(),
            arrived_tx.clone(),
            notify_release.clone(),
            hold_reply.clone(),
        );
        tokio::spawn(async move {
            let (out_tx, mut out_rx) = mpsc::unbounded_channel::<String>();
            tokio::spawn(async move {
                let mut app_writes = app_writes;
                while let Some(line) = out_rx.recv().await {
                    if app_writes.write_all(line.as_bytes()).await.is_err() {
                        break;
                    }
                }
            });
            let mut lines = BufReader::new(app_reads).lines();
            let mut held_once = false;
            let mut shot_ids = 44..;
            while let Ok(Some(line)) = lines.next_line().await {
                let req: Value = serde_json::from_str(&line).unwrap();
                let method = req["method"].as_str().unwrap().to_string();
                seen.lock().push((method.clone(), req["params"].clone()));
                arrived_tx.send(method.clone()).ok();
                if method == hold_method && !held_once {
                    held_once = true;
                    let out_tx = out_tx.clone();
                    let notify_release = notify_release.clone();
                    let hold_reply = hold_reply.clone();
                    let id = req["id"].clone();
                    tokio::spawn(async move {
                        notify_release.notified().await;
                        let reply = json!({ "id": id, "result": hold_reply });
                        out_tx.send(format!("{reply}\n")).ok();
                    });
                } else {
                    let result = match method.as_str() {
                        "windowState" => json!({"tree":"[1] button Save"}),
                        "elementAction" => json!({"route":"real_input"}),
                        "click" => json!({"outdatesShots":true}),
                        "screenshot" => {
                            json!({"data":"AAAA","mimeType":"image/png","shotId":shot_ids.next()})
                        }
                        _ => json!({}),
                    };
                    let reply = json!({ "id": req["id"], "result": result });
                    out_tx.send(format!("{reply}\n")).ok();
                }
            }
        });
        (
            Box::new(host_reads) as crate::endpoint::Reader,
            Box::new(host_writes) as crate::endpoint::Writer,
        )
    }));
    GatedApp {
        control: Control::new(link.clone(), Arc::default()),
        link,
        requests,
        arrived_rx,
        release,
    }
}

fn recorded_methods(requests: &Mutex<Vec<(String, Value)>>) -> Vec<String> {
    requests.lock().iter().map(|(m, _)| m.clone()).collect()
}

#[tokio::test]
async fn cancelling_request_help_in_flight_never_starts_wait_for_control() {
    let mut app = gated_app("requestHelp", json!({ "requestId": 1 }));
    let cancel = CancellationToken::new();
    let sess = session();
    let tool_args = args(json!({ "display_id": 7, "reason": "Sign in to example.com" }));

    let cancel_trigger = cancel.clone();
    let release = app.release.clone();
    let control = &app.control;
    let driver = async {
        let first = app.arrived_rx.recv().await.expect("requestHelp sent");
        assert_eq!(first, "requestHelp");
        cancel_trigger.cancel();
    };
    let (res, ()) = tokio::join!(
        run("request_help", &tool_args, &sess, control, cancel),
        driver
    );
    let err = res.err().expect("cancelled request_help must error");
    assert!(err.message.contains("cancelled"), "{err}");

    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(recorded_methods(&app.requests), ["requestHelp"]);
}

#[tokio::test]
async fn cancelling_request_control_in_flight_never_starts_wait_for_control() {
    let mut app = gated_app(
        "requestControl",
        json!({ "requested": true, "alreadyAsked": false }),
    );
    let cancel = CancellationToken::new();
    let sess = session();
    let tool_args = args(json!({ "display_id": 7, "reason": "Need display back" }));

    let cancel_trigger = cancel.clone();
    let release = app.release.clone();
    let control = &app.control;
    let driver = async {
        let first = app.arrived_rx.recv().await.expect("requestControl sent");
        assert_eq!(first, "requestControl");
        cancel_trigger.cancel();
    };
    let (res, ()) = tokio::join!(
        run("request_control", &tool_args, &sess, control, cancel),
        driver
    );
    let err = res.err().expect("cancelled request_control must error");
    assert!(err.message.contains("cancelled"), "{err}");

    release.notify_waiters();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(recorded_methods(&app.requests), ["requestControl"]);
}

#[tokio::test]
async fn cancelling_wait_for_control_sends_cancel_with_matching_wait_id() {
    let mut app = gated_app("waitForControl", json!({ "resolution": "handedBack" }));
    let cancel = CancellationToken::new();
    let sess = session();
    let tool_args = args(json!({ "display_id": 7, "timeout_seconds": 60 }));

    let cancel_trigger = cancel.clone();
    let control = &app.control;
    let started = Instant::now();
    let driver = async {
        let first = app.arrived_rx.recv().await.expect("waitForControl sent");
        assert_eq!(first, "waitForControl");
        cancel_trigger.cancel();
    };
    let (res, ()) = tokio::join!(
        run("wait_for_control", &tool_args, &sess, control, cancel),
        driver
    );
    let err = res.err().expect("cancelled wait_for_control must error");
    assert!(err.message.contains("cancelled"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(2));

    let calls = app.requests.lock();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert_eq!(calls[0].0, "waitForControl");
    assert_eq!(calls[1].0, "cancelWaitForControl");
    assert_eq!(calls[1].1["waitId"], calls[0].1["waitId"]);
    assert!(calls[0].1["waitId"].is_u64());
}

#[tokio::test]
async fn cancelling_computer_wait_returns_promptly_and_sends_no_input() {
    let app = gated_app("never", json!({}));
    let cancel = CancellationToken::new();
    let sess = session();
    let tool_args = args(json!({ "display_id": 7, "action": "wait", "duration": 30 }));

    let cancel_trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        cancel_trigger.cancel();
    });
    let started = Instant::now();
    let err = run("computer", &tool_args, &sess, &app.control, cancel)
        .await
        .err()
        .expect("cancelled wait must error");
    assert!(err.message.contains("cancelled"), "{err}");
    assert!(started.elapsed() < Duration::from_secs(2));
    let sent = app.requests.lock().clone();
    assert!(
        sent.iter().all(|(method, _)| method == "cursorPosition"),
        "{sent:?}"
    );
}

async fn cancel_at(tool: &str, request: Value, expected: &[&'static str], reply: Value) {
    let mut app = gated_app(expected.last().unwrap(), reply);
    let cancel = CancellationToken::new();
    let sess = session();
    let request = args(request);
    let driver = async {
        for &method in expected {
            assert_eq!(app.arrived_rx.recv().await.as_deref(), Some(method));
        }
        cancel.cancel();
    };
    let (result, ()) = tokio::join!(
        run(tool, &request, &sess, &app.control, cancel.clone()),
        driver
    );
    let err = result.err().expect("the tool must report cancellation");
    assert!(err.message.contains("cancelled"), "{err}");
    app.release.notify_one();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(recorded_methods(&app.requests), expected);
    assert!(
        app.control
            .last_tree(7, 8, agent_screen_model::tree::Scope::default())
            .is_none()
    );
}

#[tokio::test]
async fn cancelling_the_trailing_turn_does_not_publish_its_tree() {
    cancel_at(
        "act_on_element",
        json!({"display_id":7,"window_id":8,"element":1,"action":"press","turn":"done"}),
        &["elementAction", "settle", "windowState", "setDisposition"],
        json!({}),
    )
    .await;
}

#[tokio::test]
async fn cancelling_a_menu_picture_does_not_publish_its_tree() {
    cancel_at(
        "act_on_element",
        json!({"display_id":7,"window_id":8,"element":1,"action":"right_click","real_input":true}),
        &["elementAction", "windowState", "screenshot"],
        super::shot(),
    )
    .await;
}

#[tokio::test]
async fn cancelling_computer_action_in_flight_skips_screenshot_and_turn_update() {
    cancel_at(
        "computer",
        json!({"display_id":7,"action":"left_click","coordinate":[10,20],"turn":"done"}),
        &["click"],
        json!({"route":"background"}),
    )
    .await;
}

#[tokio::test]
async fn cancelling_launch_app_and_input_queue_returns_promptly() {
    for (tool, method, tool_args) in [
        (
            "launch_app",
            "launchApp",
            json!({ "display_id": 7, "app": "Safari" }),
        ),
        (
            "input_queue",
            "inputQueue",
            json!({ "display_id": 7, "action": "wait", "request_id": 42, "timeout_seconds": 60 }),
        ),
    ] {
        let mut app = gated_app(method, json!({}));
        let cancel = CancellationToken::new();
        let sess = session();
        let tool_args = args(tool_args);

        let cancel_trigger = cancel.clone();
        let control = &app.control;
        let started = Instant::now();
        let driver = async {
            let first = app.arrived_rx.recv().await.expect("method sent");
            assert_eq!(first, method);
            cancel_trigger.cancel();
        };
        let (res, ()) = tokio::join!(run(tool, &tool_args, &sess, control, cancel), driver);
        let err = res.err().expect("cancelled call must error");
        assert!(err.message.contains("cancelled"), "{tool}: {err}");
        assert!(started.elapsed() < Duration::from_secs(2), "{tool}");
        assert_eq!(recorded_methods(&app.requests), [method]);
    }
}

#[tokio::test]
async fn cancelling_request_help_during_wait_sends_cancel_without_withdrawing_help() {
    let mut app = gated_app("waitForControl", json!({ "resolution": "handedBack" }));
    let cancel = CancellationToken::new();
    let sess = session();
    let tool_args = args(json!({ "display_id": 7, "reason": "Complete 2FA" }));

    let cancel_trigger = cancel.clone();
    let control = &app.control;
    let driver = async {
        assert_eq!(app.arrived_rx.recv().await.as_deref(), Some("requestHelp"));
        assert_eq!(
            app.arrived_rx.recv().await.as_deref(),
            Some("waitForControl")
        );
        cancel_trigger.cancel();
    };
    let (res, ()) = tokio::join!(
        run("request_help", &tool_args, &sess, control, cancel),
        driver
    );
    let err = res.err().expect("cancelled request_help must error");
    assert!(err.message.contains("cancelled"), "{err}");

    let methods = recorded_methods(&app.requests);
    assert_eq!(
        methods,
        ["requestHelp", "waitForControl", "cancelWaitForControl"]
    );
    assert!(!methods.iter().any(|m| m == "withdrawHelp"));
}

#[tokio::test]
async fn cancelling_act_on_element_in_flight_skips_settle_state_and_turn() {
    cancel_at(
        "act_on_element",
        json!({"display_id":7,"window_id":8,"element":9,"action":"press","turn":"done"}),
        &["elementAction"],
        json!({}),
    )
    .await;
}

#[tokio::test]
async fn cancelling_place_window_and_use_display_returns_promptly_without_turn_update() {
    for (tool, method, tool_args) in [
        (
            "place_window",
            "placeWindow",
            json!({ "display_id": 7, "app": "Safari", "turn": "done" }),
        ),
        (
            "use_display",
            "useDisplay",
            json!({ "phone": "any", "reason": "test phone" }),
        ),
    ] {
        let mut app = gated_app(method, json!({}));
        let cancel = CancellationToken::new();
        let sess = session();
        let tool_args = args(tool_args);

        let cancel_trigger = cancel.clone();
        let release = app.release.clone();
        let control = &app.control;
        let driver = async {
            assert_eq!(app.arrived_rx.recv().await.as_deref(), Some(method));
            cancel_trigger.cancel();
        };
        let (res, ()) = tokio::join!(run(tool, &tool_args, &sess, control, cancel), driver);
        let err = res.err().expect("cancelled call must error");
        assert!(err.message.contains("cancelled"), "{tool}: {err}");

        release.notify_waiters();
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(recorded_methods(&app.requests), [method]);
    }
}
