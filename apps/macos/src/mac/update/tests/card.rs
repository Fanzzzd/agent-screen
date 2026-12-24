//! The Update card's buttons and what the user follows on it.

use super::*;

/// The user's Check for Updates…, up to the update the card offers.
fn follows(version: &str) {
    *CHANNEL.lock() = Some(Channel::Stable);
    refresh(Refresh::reset);
    PENDING.set(None);
    FETCH.lock().session_over();
    follow::change(|follow| *follow = Follow::default());
    follow::change(Follow::asks);
    offer(version, false);
}

fn stage() -> Option<&'static str> {
    follow::shown().map(|followed| followed.stage.as_str())
}

#[test]
fn update_on_the_card_shows_the_download_until_it_is_ready() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    assert_eq!(stage(), Some("available"));
    follow::accept();
    assert_eq!(stage(), Some("downloading"), "before Sparkle's first word");
    debug_ready("0.0.2".into());
    assert_eq!(stage(), None, "the ready card takes over");
    assert_eq!(pending().as_deref(), Some("0.0.2"), "the watch installs it");
    PENDING.set(None);
}

#[test]
fn a_session_that_ends_leaves_a_check_that_waits_for_it() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    follow::close();
    assert_eq!(stage(), None);
    follow::change(Follow::asks);
    follow::wait_for_tests();
    follow::session_over(false);
    assert_eq!(stage(), Some("checking"), "the user's check is next");
    follow::cancel();
    follow::check_once_free();
    follow::change(Follow::asks);
    follow::session_over(false);
    assert_eq!(stage(), None);
    follow::change(Follow::asks);
    follow::session_over(true);
    assert_eq!(stage(), Some("failed"), "a stuck installer gets an answer");
    follow::close();
}

#[test]
fn a_restart_that_agents_hold_up_takes_its_card_back() {
    let _shared = SHARED.lock();
    let turn = reading_the_feed_for(agents([1]));
    follow::change(|follow| follow.restarts("0.0.2".into()));
    set_agents_using(agents([1, 2]));
    peeked(turn, Channel::Stable, None);
    assert_eq!(stage(), None, "the ready card warns");
    PENDING.set(None);
    set_agents_using(agents([]));
}

#[test]
fn a_made_up_update_leaves_a_real_offer_alone() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    let replies = offer("0.0.2", false);
    // SAFETY: `+new` of NSObject takes no arguments. Nothing messages it here.
    let sparkle: Retained<AnyObject> = unsafe { msg_send![objc2::class!(NSObject), new] };
    UPDATER.set(Some(sparkle));
    debug_ready("0.2.0".into());
    follow::preview(Stage::Checking);
    UPDATER.set(None);
    assert_eq!(pending(), None);
    assert_eq!(stage(), Some("available"), "the card still asks");
    follow::close();
    assert_eq!(*replies.borrow(), [CHOICE_DISMISS], "and Sparkle hears");
}

#[test]
fn a_click_on_a_button_the_card_replaced_does_nothing() {
    let _shared = SHARED.lock();
    follows("0.0.2");
    let replies = offer("0.0.2", false);
    follow::cancel();
    assert_eq!(stage(), Some("available"), "Cancel came with the offer");
    follow::accept();
    follow::accept();
    assert_eq!(stage(), Some("downloading"), "a double click on Update");
    assert_eq!(*replies.borrow(), [CHOICE_INSTALL]);
    follow::change(|follow| follow.prepares("0.0.2".into()));
    follow::cancel();
    assert_eq!(stage(), Some("preparing"), "too late to cancel");
    follow::change(|follow| *follow = Follow::default());
    FETCH.lock().session_over();
}
