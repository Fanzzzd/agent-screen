//! An app that hangs, or never says whether an action ran.

use super::*;
use std::time::Instant;

/// Ends before two calls could time out one after the other.
const PROMPTLY: Duration = Duration::from_millis(2800);

/// Do `what`, which must neither hang nor wait for one silent call after
/// another.
async fn promptly<T>(what: impl Future<Output = T>) -> T {
    tokio::time::timeout(PROMPTLY, what)
        .await
        .expect("still waiting")
}

impl Desk {
    fn ran(&self) -> Vec<&'static str> {
        self.world.pressed.lock().clone()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_without_a_clear_answer_never_clicks_too() {
    for hangs in [false, true] {
        let desk = Desk::open().await;
        let field = desk.number(FIRST, "Message").await;
        let link = desk.number(FIRST, "More").await;
        desk.world.press_may_end.add_permits(1);
        if hangs {
            *desk.world.stuck.lock() = &["DoAction"];
        } else {
            *desk.world.press_answer.lock() = Err("the handler failed");
        }
        let why = promptly(desk.act(FIRST, link, "press")).await.unwrap_err();
        assert_eq!(why.code, "failed", "{why}");
        assert!(why.message.contains("It may have run"), "{why}");
        assert_eq!(desk.ran(), ["/first/link"]);
        assert!(desk.clicks.lock().is_empty());
        // The press still counts as input that may have changed the view.
        refused(desk.type_in(FIRST, field).await);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_press_the_app_did_not_take_becomes_a_click() {
    let desk = Desk::open().await;
    *desk.world.press_answer.lock() = Ok(false);
    desk.world.press_may_end.add_permits(1);
    let link = desk.number(FIRST, "More").await;
    desk.act(FIRST, link, "press").await.unwrap();
    assert_eq!(desk.ran(), ["/first/link"]);
    assert_eq!(*desk.clicks.lock(), [(50.0, 510.0)]);

    desk.world.change("/first/link", |n| n.actions = 0);
    let link = desk.number(FIRST, "More").await;
    desk.act(FIRST, link, "press").await.unwrap();
    assert_eq!(desk.ran(), ["/first/link"]);
    assert_eq!(*desk.clicks.lock(), [(50.0, 510.0); 2]);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_app_that_hangs_holds_up_no_other_window() {
    let desk = Desk::open().await;
    let atspi = &desk.core.get_display(1).unwrap().env.atspi_address;
    let mut hung = app::hang_beside(atspi, &desk.app).await;
    let field = desk.number(FIRST, "Message").await;
    let began = Instant::now();
    desk.read(FIRST, None).await.unwrap();
    desk.type_in(FIRST, field).await.unwrap();
    // Not even one call to the hung app timed out.
    let took = began.elapsed();
    assert!(took < Duration::from_secs(1), "{took:?}");
    assert_eq!(desk.world.text("/first/field"), "hi ");

    // A window whose process the bus does not know is found by its app's
    // name. The hung app could be the one, so nobody else stands in for it.
    desk.tree.lock()["nodes"][0]["nodes"][0]["pid"] = json!(1);
    let state = promptly(desk.read(FIRST, None)).await.unwrap();
    let why = state["treeError"].as_str().unwrap();
    assert!(why.contains("did not answer"), "{why}");
    hung.kill().await.unwrap();
    let state = promptly(desk.read(FIRST, None)).await.unwrap();
    let tree = state["tree"].as_str().unwrap();
    assert!(tree.contains("Message"), "{tree}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_window_the_app_says_nothing_of_may_be_the_one_asked_for() {
    let desk = Desk::open().await;
    let link = desk.number(FIRST, "More").await;
    desk.world.press_may_end.add_permits(1);
    let refused = async || {
        let state = promptly(desk.read(FIRST, None)).await.unwrap();
        let why = state["treeError"].as_str().unwrap();
        assert!(why.contains("did not answer"), "{why}");
        promptly(desk.act(FIRST, link, "press")).await.unwrap_err();
        assert!(desk.ran().is_empty() && desk.clicks.lock().is_empty());
    };
    // The title of the first window matches, but the second's may too.
    *desk.world.stuck.lock() = &["/second"];
    refused().await;
    *desk.world.stuck.lock() = &[];
    // A third window that the app cannot name.
    let unlisted = desk.world.nodes.lock()["/second"].clone();
    desk.world.nodes.lock().insert(app::NOWHERE, unlisted);
    refused().await;
}

/// Ask an app that leaves `call` without an answer for `action`.
async fn ask_silent(
    (call, action, element): (&'static [&'static str], &str, &str),
) -> (Arc<Desk>, String) {
    let desk = Desk::open().await;
    let number = desk.number(FIRST, element).await;
    desk.world.press_may_end.add_permits(1);
    *desk.world.stuck.lock() = call;
    let why = promptly(desk.act(FIRST, number, action)).await.unwrap_err();
    assert_eq!(why.code, "failed", "{call:?}: {why}");
    assert!(desk.clicks.lock().is_empty(), "{call:?}");
    (desk, why.message)
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_on_a_silent_app_fails_soon() {
    // Before anything went out.
    for case in [
        (&["GetChildren"][..], "press", "More"),
        (&["GetRole"], "press", "More"),
        (&["CharacterCount"], "read_text", "Message"),
    ] {
        let (desk, why) = ask_silent(case).await;
        assert!(why.contains("did not answer"), "{case:?}: {why}");
        assert!(desk.ran().is_empty(), "{case:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_edit_a_silent_app_got_may_have_run() {
    for case in [
        (&["InsertText"][..], "insert_text", "Message"),
        (&["SetTextContents"], "set_value", "Message"),
        (&["GrabFocus"], "focus", "Message"),
    ] {
        let (_, why) = ask_silent(case).await;
        assert!(why.contains("It may have run"), "{case:?}: {why}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_of_a_silent_app_ends_soon() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;
    for call in [&["GetChildren"][..], &["GetRole"]] {
        *desk.world.stuck.lock() = call;
        let state = promptly(desk.read(FIRST, None)).await.unwrap();
        assert!(state["treeError"].is_string(), "{call:?}: {state:?}");
        // The follow-up picture of an action outlasts this error.
        let part = promptly(desk.read(FIRST, Some(field))).await.unwrap_err();
        assert_eq!(part.code, "tree_unavailable", "{call:?}: {part}");
    }
    *desk.world.stuck.lock() = &[];
    desk.read(FIRST, None).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_text_that_could_not_be_read_is_an_error() {
    let desk = Desk::open().await;
    let field = desk.number(FIRST, "Message").await;
    let read = async || promptly(desk.act(FIRST, field, "read_text")).await;
    assert_eq!(read().await.unwrap()["text"], "Message");
    *desk.world.stuck_next.lock() = Some(&["Name"]);
    let why = read().await.unwrap_err();
    assert!(why.message.contains("did not answer"), "{why}");
    *desk.world.stuck.lock() = &[];

    desk.world
        .change("/first/field", |n| n.text = "hi all".into());
    *desk.world.selection.lock() = Some((3, 6));
    let whole = read().await.unwrap();
    assert_eq!(whole["text"], "hi all");
    assert_eq!(whole["selected"], "all");
    for call in [
        "CharacterCount",
        "GetText",
        "GetNSelections",
        "GetSelection",
    ] {
        let calls: &'static [&'static str] = Vec::leak(vec![call]);
        *desk.world.broken.lock() = calls;
        let why = read().await.unwrap_err();
        assert!(why.message.contains("is broken"), "{call}: {why}");
        *desk.world.broken.lock() = &[];
        *desk.world.stuck.lock() = calls;
        let why = read().await.unwrap_err();
        assert!(why.message.contains("did not answer"), "{call}: {why}");
        *desk.world.stuck.lock() = &[];
    }

    // GTK 3 answers so for an element that has no text.
    *desk.world.broken.lock() = &["CharacterCount", "GetNSelections"];
    *desk.world.lacks.lock() = "org.a11y.atspi.Text";
    let named = read().await.unwrap();
    assert_eq!(named["text"], "Message");
    assert!(named.get("selected").is_none(), "{named:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_slow_tree_is_cut_short_and_says_so() {
    let desk = Desk::open().await;
    let frame = desk.number(FIRST, "First chat").await;
    // Three seconds for each element.
    *desk.world.stuck.lock() = &["GetState", "GetExtents"];
    let began = Instant::now();
    let (whole, part) = tokio::join!(desk.read(FIRST, None), desk.read(FIRST, Some(frame)));
    let took = began.elapsed();
    assert!(took < Duration::from_millis(6800), "{took:?}");
    for state in [whole.unwrap(), part.unwrap()] {
        let tree = state["tree"].as_str().unwrap();
        assert!(tree.contains("First chat"), "{tree}");
        assert!(!tree.contains("More"), "{tree}");
        assert_eq!(state["truncated"], true, "{state:?}");
        let reasons = state["truncationReasons"].as_array().unwrap();
        assert!(reasons.contains(&json!("time_budget")), "{state:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 1)]
async fn a_silent_compositor_does_not_hold_up_the_runtime() {
    for (method, params) in [
        ("listWindows", json!({})),
        ("placeWindow", json!({ "windowId": FIRST, "x": 10.0 })),
    ] {
        let desk = Desk::open().await;
        let mut sway = desk.stall_sway(0);
        let call = desk.start(method, params);
        let began = Instant::now();
        tokio::time::sleep(Duration::from_millis(100)).await;
        let took = began.elapsed();
        assert!(took < Duration::from_secs(1), "{method}: {took:?}");
        sway.asked.recv().await.unwrap();
        assert!(!call.is_finished(), "{method}");
        drop(sway);
        call.await.unwrap().ok();
    }
}
