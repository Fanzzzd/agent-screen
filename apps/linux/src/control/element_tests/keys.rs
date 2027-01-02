//! Keys for a window that an agent names.

use super::*;

#[tokio::test(flavor = "multi_thread")]
async fn text_for_two_windows_at_once_reaches_each() {
    let desk = Desk::open().await;
    let go = desk.hold_input();
    let before = desk.start("type", json!({ "text": "draft" }));
    desk.input_began().await;
    let first = desk.start("type", json!({ "windowId": FIRST, "text": "one" }));
    let second = desk.start("type", json!({ "windowId": SECOND, "text": "two" }));
    // Long enough for both to wait behind the draft.
    tokio::time::sleep(Duration::from_millis(400)).await;
    go.send(()).unwrap();
    for typing in [before, first, second] {
        typing.await.unwrap().unwrap();
    }
    let typed = desk.typed.lock().clone();
    assert_eq!(typed[0], (SECOND, "draft".into()));
    assert!(typed.contains(&(FIRST, "one".into())), "{typed:?}");
    assert!(typed.contains(&(SECOND, "two".into())), "{typed:?}");

    let gone = desk.call("type", json!({ "windowId": 9, "text": "lost" }));
    let why = gone.await.unwrap_err();
    assert!(why.message.contains("nothing was sent"), "{why}");
    assert_eq!(desk.typed.lock().len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_window_that_got_the_keys_is_listed_first() {
    let desk = Desk::open().await;
    let first = async || {
        let listed = desk.call("listWindows", json!({})).await.unwrap();
        listed["windows"][0]["windowId"].as_i64()
    };
    assert_eq!(first().await, Some(SECOND));
    let typing = desk.call("type", json!({ "windowId": FIRST, "text": "one" }));
    typing.await.unwrap();
    assert_eq!(first().await, Some(FIRST));
}
