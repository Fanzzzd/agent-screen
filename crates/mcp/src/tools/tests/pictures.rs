//! Which picture a call tells the app its session has.

use super::super::run;
use super::cancellation::{GatedApp, gated_app};
use super::{args, session, shot};
use crate::control::{Control, SESSION_KEY};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

async fn computer(control: &Control, params: Value, cancel: CancellationToken) -> bool {
    let (session, params) = (session(), args(params));
    let call = run("computer", &params, &session, control, cancel);
    SESSION_KEY.scope(session.key.clone(), call).await.is_ok()
}

fn picture(id: u64) -> Value {
    let mut reply = shot();
    reply["shotId"] = json!(id);
    reply
}

fn click() -> Value {
    json!({"display_id":7,"action":"left_click","coordinate":[1,1],"screenshot":false})
}

fn said(app: &GatedApp, method: &str) -> Vec<Value> {
    let requests = app.requests.lock();
    let of = requests.iter().filter(|(m, _)| m == method);
    of.map(|(_, params)| params["sawShot"].clone()).collect()
}

const SCREENSHOT: &str = "screenshot";

#[tokio::test]
async fn a_picture_that_arrived_goes_with_the_next_call() {
    let app = gated_app(SCREENSHOT, picture(41));
    app.release.notify_one();
    let look = json!({"display_id":7,"action":"screenshot"});
    assert!(computer(&app.control, look, CancellationToken::new()).await);
    assert!(computer(&app.control, click(), CancellationToken::new()).await);
    assert_eq!(said(&app, SCREENSHOT), [json!(0)]);
    assert_eq!(said(&app, "click"), [json!(41)]);
}

#[tokio::test]
async fn a_cancelled_screenshot_is_never_said_to_have_arrived() {
    let mut app = gated_app(SCREENSHOT, picture(42));
    let cancel = CancellationToken::new();
    let look = json!({"display_id":7,"action":"screenshot"});
    let (done, ()) = tokio::join!(computer(&app.control, look, cancel.clone()), async {
        app.arrived_rx.recv().await.unwrap();
        cancel.cancel();
    });
    assert!(!done);
    // The app ends the capture and answers all the same.
    app.release.notify_one();
    assert!(computer(&app.control, click(), CancellationToken::new()).await);
    assert_eq!(said(&app, "click"), [Value::Null]);
}

#[tokio::test]
async fn a_call_cancelled_after_its_picture_came_does_not_claim_it() {
    let mut app = gated_app("setDisposition", json!({}));
    let cancel = CancellationToken::new();
    let look = json!({"display_id":7,"action":"screenshot","turn":"done"});
    tokio::join!(computer(&app.control, look, cancel.clone()), async {
        while app.arrived_rx.recv().await.unwrap() != "setDisposition" {}
        cancel.cancel();
    });
    app.release.notify_one();
    assert!(computer(&app.control, click(), CancellationToken::new()).await);
    assert_eq!(said(&app, "click"), [Value::Null]);
}

#[tokio::test]
async fn a_click_sent_beside_a_screenshot_does_not_claim_its_picture() {
    let mut app = gated_app(SCREENSHOT, picture(43));
    let look = json!({"display_id":7,"action":"screenshot"});
    let both = json!({"display_id":7,"action":"left_click","coordinate":[1,1],"screenshot":false,
        "then":[{"action":"wait","duration":0.3},{"action":"left_click","coordinate":[1,1]}]});
    let (shot, clicks, ()) = tokio::join!(
        computer(&app.control, look, CancellationToken::new()),
        computer(&app.control, both, CancellationToken::new()),
        async {
            while app.arrived_rx.recv().await.unwrap() != "click" {}
            app.release.notify_one();
        }
    );
    assert!(shot && clicks);
    assert_eq!(said(&app, "click"), [Value::Null, Value::Null]);
    assert!(computer(&app.control, click(), CancellationToken::new()).await);
    assert_eq!(said(&app, "click")[2], json!(43));
}
