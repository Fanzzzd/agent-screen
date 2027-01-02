//! A Takeover that begins while an action asks to go out.

use super::*;
use crate::core::windows::Gate;
use agent_screen_model::numbers::Live;
use std::sync::atomic::Ordering;
use std::thread;

/// Long enough for a thread to reach the lock it waits for.
const REACHES: Duration = Duration::from_millis(200);

/// An edit of the first window's text field that is ready to go out.
async fn edit(desk: &Desk) -> (Gate, Live) {
    let element = desk.number(FIRST, "Message").await;
    let display = desk.core.get_display(1).unwrap();
    let (gate, _) = Gate::on(display, FIRST, element).unwrap();
    let now = Live {
        face: gate.stamp.face().clone(),
        title: Some("First chat".into()),
    };
    gate.open(&now, None).unwrap();
    (gate, now)
}

#[tokio::test(flavor = "multi_thread")]
async fn no_action_goes_out_once_the_user_has_the_display() {
    let desk = Desk::open().await;
    let (gate, now) = edit(&desk).await;
    let display = desk.core.get_display(1).unwrap();
    thread::scope(|scope| {
        let tables = display.elements.lock();
        let action = scope.spawn(|| gate.open(&now, None).is_ok());
        thread::sleep(REACHES);
        let takeover = scope.spawn(|| display.set_user_control(true));
        thread::sleep(REACHES);
        let user_has_it = takeover.is_finished();
        drop(tables);
        let went_out = action.join().unwrap();
        assert!(!(user_has_it && went_out));
        takeover.join().unwrap();
    });
    let why = gate.open(&now, None).err().unwrap();
    assert!(why.to_string().contains("took over"), "{why}");
}

#[tokio::test(flavor = "multi_thread")]
async fn an_action_waits_for_a_takeover_that_is_beginning() {
    let desk = Desk::open().await;
    let (gate, now) = edit(&desk).await;
    let display = desk.core.get_display(1).unwrap();
    thread::scope(|scope| {
        let state = display.takeover.lock();
        let action = scope.spawn(|| gate.open(&now, None).err());
        thread::sleep(REACHES);
        display.in_takeover.store(true, Ordering::Release);
        drop(state);
        let why = action.join().unwrap().expect("it went out");
        assert!(why.to_string().contains("took over"), "{why}");
    });
}

/// The number of a button with a name outlives a Takeover, so only the Takeover
/// itself can end the click that stands in for the button's own action.
#[tokio::test(flavor = "multi_thread")]
async fn a_press_never_clicks_a_named_button_though_the_user_already_handed_back() {
    let desk = Desk::open().await;
    let send = desk.number(SECOND, "Send").await;
    let display = desk.core.get_display(1).unwrap();
    *desk.world.undecided.lock() = Some("/second/send");
    let press = desk.start("elementAction", act(SECOND, send, "press"));
    desk.world.press_began.acquire().await.unwrap().forget();
    display.set_user_control(true);
    display.set_user_control(false);
    desk.world.press_may_end.add_permits(1);
    refused(press.await.unwrap());
    assert!(desk.clicks.lock().is_empty());

    desk.act(SECOND, send, "press").await.unwrap();
    assert_eq!(*desk.clicks.lock(), [(230.0, 330.0)]);
}
