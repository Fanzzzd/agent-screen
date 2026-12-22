//! Hand-backs of focus to the user's window that failed and run again, and
//! a Takeover that starts and ends before they do.

use super::super::forwarder::Forwarder;
use crate::model::WindowTarget;
use agent_screen_model::takeover_end::Takeover;

/// A window of an app that doesn't answer: it names no process on this Mac.
const fn window(window_id: u32) -> WindowTarget {
    WindowTarget {
        pid: i32::MAX - 36,
        window_id,
    }
}

/// `display`'s hand-back failed once more, and a timer runs it again.
async fn fail_a_hand_back(display: &Forwarder) {
    display
        .run(|w| w.restore = vec![(window(1), 1)])
        .await
        .unwrap();
    display.keys_done().await;
    let scheduled = display
        .run(|w| (w.restore.clone(), w.retry.is_some()))
        .await;
    assert_eq!(scheduled, Some((vec![(window(1), 2)], true)));
}

fn take_over_and_hand_back(display: &Forwarder) {
    display.takeover(Takeover { on: true, epoch: 1 });
    display.takeover(Takeover {
        on: false,
        epoch: 2,
    });
}

#[test]
fn a_scheduled_retry_that_comes_due_after_a_takeover_moves_no_focus() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(101);
        fail_a_hand_back(&display).await;
        // The timer fires while the Takeover comes and goes, before the
        // worker hears of it.
        let (due, wait) = std::sync::mpsc::channel::<()>();
        let mut pass = std::pin::pin!(display.run(move |w| {
            wait.recv().unwrap();
            let (_, stopped) = w.retry.take().unwrap();
            w.restore_focus(&stopped);
            (w.restore.clone(), w.retry.is_some())
        }));
        assert!(futures::poll!(&mut pass).is_pending());
        take_over_and_hand_back(&display);
        assert!(!display.agent_stopped());
        due.send(()).unwrap();
        // A pass that went on would have counted a third failure and let
        // the window go.
        assert_eq!(pass.await, Some((vec![(window(1), 2)], false)));
    });
}

#[test]
fn a_takeover_drops_the_agents_hand_backs_and_keeps_the_users_own() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(102);
        fail_a_hand_back(&display).await;
        display.takeover(Takeover { on: true, epoch: 1 });
        let pending = display
            .run(|w| (w.restore.clone(), w.retry.is_some()))
            .await;
        assert_eq!(pending, Some((Vec::new(), false)));
        // The user's keys in the Viewer took focus from another window.
        display.run(|w| w.remember(window(2))).await.unwrap();
        display.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        let kept = display.run(|w| w.restore.clone()).await;
        assert_eq!(kept, Some(vec![(window(2), 0)]));
    });
}
