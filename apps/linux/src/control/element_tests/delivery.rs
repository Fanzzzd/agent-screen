//! Input that fails, stalls or is cancelled on its way out.

use super::*;
use std::time::Instant;

/// Well under what a click waits for an app that does not answer.
const SOON: Duration = Duration::from_secs(1);

async fn soon<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(SOON, what).await.expect("still busy")
}

fn at_fields() -> Value {
    json!({ "x": FIELDS.0, "y": FIELDS.1 })
}

impl Desk {
    fn cancel_input(&self) {
        self.core.get_display(1).unwrap().input.cancel_all();
    }

    /// Sway answers nobody until what this gives is dropped.
    async fn stall_sway(&self) -> mpsc::Sender<()> {
        let (answer, until) = mpsc::channel();
        let tree = self.tree.clone();
        let (stopped, stops) = tokio::sync::oneshot::channel();
        std::thread::spawn(move || {
            let _tree = tree.lock();
            stopped.send(()).unwrap();
            until.recv().ok();
        });
        stops.await.unwrap();
        answer
    }

    /// Start a click on the second window's tile, which no longer says
    /// where it is, and wait until the click asks.
    async fn stalled_click(self: &Arc<Self>) -> JoinHandle<Reply> {
        let tile = self.number(SECOND, "Tile").await;
        *self.world.silent.lock() = Some("/second/tile");
        let press = self.start("elementAction", act(SECOND, tile, "press"));
        self.world.asked.acquire().await.unwrap().forget();
        press
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_gives_up_on_an_app_that_stopped_answering() {
    let desk = Desk::open().await;
    let field = desk.number(SECOND, "Message").await;
    let press = desk.stalled_click().await;
    let began = Instant::now();
    let why = press.await.unwrap().unwrap_err();
    assert_eq!(why.code, "failed", "{why}");
    assert!(began.elapsed() < Duration::from_secs(5), "{why}");

    // It sent nothing, and the next input finds the input thread free.
    desk.type_in(SECOND, field).await.unwrap();
    soon(desk.call("click", at_fields())).await.unwrap();
    assert_eq!(*desk.clicks.lock(), [FIELDS]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_click_makes_way_once_its_caller_is_gone() {
    let desk = Desk::open().await;
    let press = desk.stalled_click().await;
    press.abort();
    soon(desk.call("click", at_fields())).await.unwrap();
    assert_eq!(*desk.clicks.lock(), [FIELDS]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_click_never_holds_up_a_release() {
    let desk = Desk::open().await;
    let press = desk.stalled_click().await;
    assert_eq!(desk.releases.available_permits(), 0);
    desk.cancel_input();
    // Once as the click ends, and once for the release itself.
    soon(desk.releases.acquire_many(2)).await.unwrap().forget();
    soon(press).await.unwrap().unwrap_err();
    soon(desk.call("click", at_fields())).await.unwrap();
    assert_eq!(*desk.clicks.lock(), [FIELDS]);
}

/// A click on an element whose look at the windows Sway does not answer
/// leaves nothing behind, whether `cancel` ends it or it gives up.
async fn look_at_a_stalled_compositor(cancel: bool) {
    let desk = Desk::open().await;
    let tile = desk.number(SECOND, "Tile").await;
    let display = desk.core.get_display(1).unwrap();
    let holders = Arc::strong_count(&display);
    let go = desk.hold_input();
    let before = desk.start("type", json!({ "text": "draft" }));
    desk.input_began().await;
    let press = desk.start("elementAction", act(SECOND, tile, "press"));
    // Long enough for the press to wait behind the text.
    tokio::time::sleep(Duration::from_millis(400)).await;
    let stalled = desk.stall_sway().await;
    go.send(()).unwrap();
    before.await.unwrap().unwrap();
    // Long enough for the press to ask the compositor.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(!press.is_finished());
    if cancel {
        desk.cancel_input();
        soon(desk.releases.acquire_many(2)).await.unwrap().forget();
        soon(press).await.unwrap().unwrap_err();
    } else {
        let why = press.await.unwrap().unwrap_err();
        assert_eq!(why.code, "failed", "{why}");
    }
    assert!(display.compositor.try_lock().is_some());
    assert_eq!(Arc::strong_count(&display), holders);
    assert!(desk.clicks.lock().is_empty());
    soon(desk.call("type", json!({ "text": "draft" })))
        .await
        .unwrap();
    drop(stalled);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_look_at_the_windows_leaves_nothing_behind() {
    look_at_a_stalled_compositor(true).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_look_at_the_windows_that_gives_up_leaves_nothing_behind() {
    look_at_a_stalled_compositor(false).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_stalled_compositor_never_holds_up_a_release() {
    for method in ["click", "mouseDown", "mouseUp"] {
        let desk = Desk::open().await;
        let field = desk.number(FIRST, "Message").await;
        let stalled = desk.stall_sway().await;
        let input = desk.start(method, at_fields());
        // Long enough for the input to ask the compositor.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!input.is_finished(), "{method}");
        desk.cancel_input();
        soon(desk.releases.acquire_many(2)).await.unwrap().forget();
        soon(input).await.unwrap().unwrap_err();
        assert!(desk.clicks.lock().is_empty());
        soon(desk.call("type", json!({ "text": "draft" })))
            .await
            .unwrap();
        // It sent nothing, so the numbers still hold.
        drop(stalled);
        desk.type_in(FIRST, field).await.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_click_goes_out_though_the_compositor_does_not_answer() {
    let desk = Desk::open().await;
    let behind = desk.number(FIRST, "Message").await;
    let front = desk.number(SECOND, "Message").await;
    let stalled = desk.stall_sway().await;
    let began = Instant::now();
    desk.call("click", at_fields()).await.unwrap();
    assert!(began.elapsed() < Duration::from_secs(2));
    drop(stalled);
    assert_eq!(*desk.clicks.lock(), [FIELDS]);
    // Nobody knows which window it landed in.
    refused(desk.type_in(FIRST, behind).await);
    refused(desk.type_in(SECOND, front).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_input_that_went_out_retires_the_numbers() {
    let desk = Desk::open().await;
    let tile = desk.number(SECOND, "Tile").await;
    let inputs = [
        ("click", at_fields()),
        ("mouseDown", at_fields()),
        ("mouseUp", at_fields()),
        (
            "drag",
            json!({ "fromX": 200, "fromY": 170, "toX": 260, "toY": 170 }),
        ),
        ("type", json!({ "text": "sent\n" })),
        ("key", json!({ "keys": "Return" })),
        ("key", json!({ "keys": "alt+Left" })),
        ("holdKey", json!({ "keys": "Down", "seconds": 0.1 })),
        ("elementAction", act(SECOND, tile, "press")),
    ];
    for (method, params) in inputs {
        for when in [Failure::BeforeFirstEvent, Failure::PartWay] {
            let field = desk.number(FIRST, "Message").await;
            desk.number(SECOND, "Tile").await;
            *desk.fail.lock() = Some(when);
            let why = desk.call(method, params.clone()).await.unwrap_err();
            assert!(why.message.contains("the device failed"), "{method}: {why}");
            let edit = desk.type_in(FIRST, field).await.map_err(|e| e.code);
            match when {
                Failure::BeforeFirstEvent => assert!(edit.is_ok(), "{method} {params}: {edit:?}"),
                Failure::PartWay => {
                    assert_eq!(edit, Err("stale_element"), "{method} {params}");
                }
            }
        }
    }
    assert!(desk.clicks.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn input_cancelled_before_it_went_out_keeps_the_numbers() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;
    let go = desk.hold_input();
    let key = desk.start("key", json!({ "keys": "Return" }));
    desk.input_began().await;
    key.abort();
    assert!(key.await.unwrap_err().is_cancelled());
    go.send(()).unwrap();
    soon(desk.releases.acquire()).await.unwrap().forget();
    // The command after it finds the numbers settled.
    desk.call("type", json!({ "text": "draft" })).await.unwrap();
    desk.type_in(FIRST, field).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_command_that_let_go_of_a_button_retires_the_numbers() {
    let desk = Desk::open().await;
    desk.call("mouseDown", at_fields()).await.unwrap();
    let field = desk.number(FIRST, "Message").await;
    let go = desk.hold_input();
    let up = desk.start("mouseUp", at_fields());
    desk.input_began().await;
    up.abort();
    assert!(up.await.unwrap_err().is_cancelled());
    go.send(()).unwrap();
    soon(desk.releases.acquire()).await.unwrap().forget();
    desk.call("type", json!({ "text": "draft" })).await.unwrap();
    refused(desk.type_in(FIRST, field).await);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_pc_clipboard_keeps_a_field_and_going_back_does_not() {
    let desk = Desk::open().await;
    for (keys, holds) in [
        ("ctrl+a", true),
        ("ctrl+c", true),
        ("ctrl+x", true),
        ("ctrl+v", true),
        ("ctrl+shift+v", true),
        ("ctrl+a BackSpace", true),
        ("ctrl+a Return", false),
        ("ctrl+shift+c", false),
        ("ctrl+alt+v", false),
        ("alt+Left", false),
        ("alt+Right", false),
        ("super+v", false),
    ] {
        let field = desk.number(FIRST, "Message").await;
        desk.call("key", json!({ "keys": keys })).await.unwrap();
        let edit = desk.type_in(FIRST, field).await;
        assert_eq!(edit.is_ok(), holds, "{keys}");
    }
}
