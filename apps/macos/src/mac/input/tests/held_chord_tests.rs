use super::super::Forwarder;
use super::super::focus::KeyDelivery;
use super::super::stamping::key_event;
use crate::mac::app_turn;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::app_turn::What;
use objc2_core_graphics::CGEventFlags;
use std::cell::Cell;
use std::time::Instant;

/// A hosted panel's service and its host app, neither a real process.
fn panel(service: i32, host: i32) -> (WindowTarget, WindowTarget) {
    (
        WindowTarget {
            pid: service,
            window_id: 0,
        },
        WindowTarget {
            pid: host,
            window_id: 0,
        },
    )
}

/// Hold W in `keys_to` as `hold_chord` does once a window is picked, the
/// press itself answered with `press`.
async fn hold(
    forwarder: &Forwarder,
    keys_to: (WindowTarget, WindowTarget),
    press: KeyDelivery,
) -> Result<super::super::held_chord::HeldChord, KeyDelivery> {
    let on_worker = forwarder.clone();
    forwarder
        .run(move |w| {
            let up = key_event(None, 13, false, CGEventFlags::empty(), true).unwrap();
            on_worker.hold_pressed(w, keys_to, up, &|| false, |_| press)
        })
        .await
        .unwrap()
}

/// Whether display `by` would get `pid`'s turn at its third look.
fn gets_turn(pid: i32, by: DisplayId) -> bool {
    let looks = Cell::new(0);
    app_turn::hold_while(pid, by, What::Keys, Instant::now(), || {
        looks.set(looks.get() + 1);
        looks.get() < 3
    })
    .is_ok()
}

#[test]
fn a_chord_held_in_a_hosted_panel_keeps_both_turns_until_its_release() {
    futures::executor::block_on(async {
        // The service's pid sorts before its host's, then after it.
        for (service, host) in [
            (i32::MAX - 41, i32::MAX - 40),
            (i32::MAX - 42, i32::MAX - 43),
        ] {
            let forwarder = Forwarder::for_display(101);
            let held = hold(&forwarder, panel(service, host), KeyDelivery::Sent)
                .await
                .unwrap_or_else(|why| panic!("not held: {why:?}"));
            // The press's job is over, and another one after it too.
            forwarder.run(|_| ()).await;
            for pid in [service, host] {
                assert!(!gets_turn(pid, 102), "another display got {pid}'s turn");
            }
            assert!(held.release().await);
            for pid in [service, host] {
                assert!(gets_turn(pid, 102), "{pid}'s turn outlived the release");
            }
        }
    });
}

#[test]
fn a_held_chords_release_goes_out_before_its_turns_end_and_only_once() {
    futures::executor::block_on(async {
        let (service, host) = (i32::MAX - 44, i32::MAX - 45);
        let forwarder = Forwarder::for_display(103);
        let mut held = hold(&forwarder, panel(service, host), KeyDelivery::Sent)
            .await
            .unwrap_or_else(|why| panic!("not held: {why:?}"));
        let id = held.id.take().unwrap();
        let posted = forwarder
            .run(move |w| {
                let mut posted = Vec::new();
                for _ in 0..2 {
                    w.release_key_with(id, |_, pid| {
                        posted.push((pid, app_turn::holder(service), app_turn::holder(host)));
                    });
                }
                posted
            })
            .await;
        assert_eq!(posted, Some(vec![(service, Some(103), Some(103))]));
        assert_eq!(
            (app_turn::holder(service), app_turn::holder(host)),
            (None, None)
        );
    });
}

#[test]
fn a_held_chord_dropped_with_its_call_is_released() {
    futures::executor::block_on(async {
        let (service, host) = (i32::MAX - 46, i32::MAX - 47);
        let forwarder = Forwarder::for_display(104);
        drop(hold(&forwarder, panel(service, host), KeyDelivery::Sent).await);
        assert_eq!(forwarder.run(|w| w.held_keys.is_empty()).await, Some(true));
        assert_eq!(
            (app_turn::holder(service), app_turn::holder(host)),
            (None, None)
        );
    });
}

#[test]
fn a_chord_that_never_went_down_owes_no_release_and_keeps_no_turn() {
    futures::executor::block_on(async {
        let (service, host) = (i32::MAX - 48, i32::MAX - 49);
        let forwarder = Forwarder::for_display(105);
        let refused = hold(&forwarder, panel(service, host), KeyDelivery::Regate).await;
        assert_eq!(refused.err(), Some(KeyDelivery::Regate));
        assert_eq!(forwarder.run(|w| w.held_keys.is_empty()).await, Some(true));
        assert_eq!(
            (app_turn::holder(service), app_turn::holder(host)),
            (None, None)
        );
    });
}
