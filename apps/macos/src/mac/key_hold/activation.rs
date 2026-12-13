//! The hold of the user's input while an app an agent's input reached in
//! the background comes to the front (`activation_hold`).

use super::{
    ANNOTATED, End, KeyHold, NEXT, STATE, State, TAP, end_after, finish, install,
    install_annotated, lock, settle_tap,
};
use agent_screen_model::activation_hold::Watch;
use agent_screen_model::key_hold::{Kind, MAX_HOLD_MS};
use objc2_core_graphics::CGEvent;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// The apps an agent's input just reached in the background, whose coming
/// to the front holds the user's input (`activation_hold`).
pub(super) static WATCH: Mutex<Watch<Instant>> = Mutex::new(Watch::new());

/// An agent's key, click or element action is about to reach `app`: should
/// `app` come to the front within `activation_hold::ARMED_FOR`, the tap
/// holds the user's input from the first event it then sees until
/// `give_back_ended(app)`, or `MAX_HOLD_MS` at the latest. Nothing is held
/// while `app` stays in the background. Asks WindowServer: call it off the
/// main thread.
pub(crate) fn arm(app: i32) {
    let front = crate::mac::input::server_front();
    let own = i32::try_from(std::process::id()).unwrap_or(-1);
    // The HID tap queues fresh input behind a replay, as for other holds.
    if TAP.get_or_init(install).is_none() {
        return;
    }
    let Some(tap) = ANNOTATED.get_or_init(install_annotated).as_ref() else {
        return;
    };
    // Under the state's lock, as `settle_tap` is: an ending hold must not
    // turn the tap off between the arming and the enabling.
    let _state = STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if lock(&WATCH).arm(app, front, own, Instant::now()) {
        CGEvent::tap_enable(&tap.0, true);
        log::debug!("key hold: armed for pid {app} coming to the front over pid {front}");
    }
}

/// `launch_front` dealt with `app`'s coming to the front: it gave the front
/// back, or left `app` in front. Keys to `app` pass from now on, and a
/// hold the tap started for it ends, its input sent on
/// (`activation_hold::destination`). Blocking: it reads the front app's
/// focused window.
pub(crate) fn give_back_ended(app: i32) {
    lock(&WATCH).disarm(app);
    let id = match &*STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
    {
        State::Holding { id, came, .. } if *came == Some(app) => Some(*id),
        _ => None,
    };
    if let Some(id) = id {
        finish(id, End::HandedBack);
    }
}

/// The user's event, seen by the annotated tap while nothing is held,
/// starts a hold when WindowServer sends it to `target`, an armed app
/// (`activation_hold::Watch::trigger`). Turns the taps off once nothing is
/// armed. Runs on the annotated tap's thread.
pub(super) fn start_on_activation(state: &mut State, kind: Kind, target: i32) {
    let now = Instant::now();
    let mut watch = lock(&WATCH);
    if !watch.live(now) {
        drop(watch);
        settle_tap(state);
        return;
    }
    // Only a key shows the keyboard went to `target`: a click or drag in
    // a background window doesn't bring it to the front.
    if !matches!(kind, Kind::KeyDown | Kind::Modifiers) {
        return;
    }
    let Some((came, user)) = watch.trigger(target, now) else {
        return;
    };
    drop(watch);
    // macOS reports the front late: the app it names still is the one the
    // user was typing in, the arming's record up to `ARMED_FOR` older.
    let user = crate::mac::input::front()
        .filter(|&front| front != came && front > 0)
        .unwrap_or(user);
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    *state = State::Holding {
        id,
        hold: KeyHold::new(user).also(came).with_releases(),
        started: now,
        user: None,
        ending: false,
        // A press only asks: the give-back ends it.
        owned: true,
        asked: None,
        yielding: false,
        backstop: false,
        came: Some(came),
    };
    // Without its time limit, nothing would end a hold whose give-back
    // never comes.
    if !end_after(id, Duration::from_millis(MAX_HOLD_MS), End::TimedOut) {
        *state = State::Idle;
        return;
    }
    log::info!(
        "key hold: pid {came} came to the front after an agent's input to it; hold {id} holds the user's input for it and pid {user}"
    );
}
