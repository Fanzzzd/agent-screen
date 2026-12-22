//! Hand-backs of focus to the user's window that failed and run again, and
//! a Takeover that starts and ends before they do.

use super::super::forwarder::Forwarder;
use super::super::hand_back::{Restore, TakenBy};
use crate::model::WindowTarget;
use agent_screen_model::takeover_end::Takeover;

/// A window of an app that doesn't answer: it names no process on this Mac.
const fn window(window_id: u32) -> WindowTarget {
    WindowTarget {
        pid: i32::MAX - 36,
        window_id,
    }
}

/// A window `by` took focus from, with its failed hand-backs.
const fn pending(window_id: u32, failures: u8, by: TakenBy) -> Restore {
    Restore {
        window: window(window_id),
        failures,
        by,
    }
}

/// What `display` still hands back, and whether a timer does.
async fn waiting(display: &Forwarder) -> (Vec<Restore>, bool) {
    display
        .run(|w| (w.restore.clone(), w.retry.is_some()))
        .await
        .unwrap()
}

/// `display`'s hand-back to a window `by` took focus from failed once more,
/// and a timer runs it again.
async fn fail_a_hand_back(display: &Forwarder, by: TakenBy) {
    display
        .run(move |w| w.restore = vec![pending(1, 1, by)])
        .await
        .unwrap();
    display.keys_done().await;
    assert_eq!(waiting(display).await, (vec![pending(1, 2, by)], true));
}

fn take_over_and_hand_back(display: &Forwarder) {
    display.takeover(Takeover { on: true, epoch: 1 });
    display.takeover(Takeover {
        on: false,
        epoch: 2,
    });
}

/// `display`'s timer fires while a Takeover comes and goes, before the
/// worker hears of it.
async fn retry_across_a_takeover(display: &Forwarder) -> Option<(Vec<Restore>, bool)> {
    let (due, wait) = std::sync::mpsc::channel::<()>();
    let mut pass = std::pin::pin!(display.run(move |w| {
        wait.recv().unwrap();
        let (_, stopped) = w.retry.clone().unwrap();
        w.restore_focus(&stopped);
        (w.restore.clone(), w.retry.is_some())
    }));
    assert!(futures::poll!(&mut pass).is_pending());
    take_over_and_hand_back(display);
    assert!(!display.agent_stopped());
    due.send(()).unwrap();
    pass.await
}

#[test]
fn a_scheduled_retry_that_comes_due_after_a_takeover_moves_no_focus() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(101);
        fail_a_hand_back(&display, TakenBy::Agent).await;
        // A pass that went on would have counted a third failure and let
        // the window go.
        assert_eq!(
            retry_across_a_takeover(&display).await,
            Some((vec![pending(1, 2, TakenBy::Agent)], false))
        );
    });
}

#[test]
fn the_users_own_retry_goes_on_after_a_takeover() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(103);
        fail_a_hand_back(&display, TakenBy::User).await;
        // The third failure lets the window go.
        assert_eq!(
            retry_across_a_takeover(&display).await,
            Some((Vec::new(), false))
        );
    });
}

#[test]
fn the_users_own_retry_waits_out_a_takeover() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(104);
        fail_a_hand_back(&display, TakenBy::User).await;
        display.takeover(Takeover { on: true, epoch: 1 });
        let kept = (vec![pending(1, 2, TakenBy::User)], true);
        assert_eq!(waiting(&display).await, kept);
        // The timer fires with the display still the user's.
        let due = display
            .run(|w| {
                let (_, stopped) = w.retry.clone().unwrap();
                w.restore_focus(&stopped);
                (w.restore.clone(), w.retry.is_some())
            })
            .await;
        assert_eq!(due, Some(kept));
    });
}

#[test]
fn each_takeover_drops_the_agents_hand_backs_and_keeps_the_users_own() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(102);
        fail_a_hand_back(&display, TakenBy::Agent).await;
        display.takeover(Takeover { on: true, epoch: 1 });
        assert_eq!(waiting(&display).await, (Vec::new(), false));
        // The user's keys in the Viewer took focus from another window.
        let users = pending(2, 0, TakenBy::User);
        display
            .run(move |w| w.remember(users.window, users.by))
            .await
            .unwrap();
        display.takeover(Takeover {
            on: false,
            epoch: 2,
        });
        assert_eq!(waiting(&display).await, (vec![users], false));
        // Then the agent's keys took it from a window of another app, and
        // the user takes over again before they leave the Viewer.
        let agents = Restore {
            window: WindowTarget {
                pid: window(3).pid - 1,
                window_id: 3,
            },
            failures: 0,
            by: TakenBy::Agent,
        };
        display.remember_window(agents.window).await;
        assert_eq!(waiting(&display).await, (vec![users, agents], false));
        display.takeover(Takeover { on: true, epoch: 3 });
        assert_eq!(waiting(&display).await, (vec![users], false));
        display.takeover(Takeover {
            on: false,
            epoch: 4,
        });
        assert_eq!(waiting(&display).await, (vec![users], false));
    });
}

#[test]
fn a_window_the_users_keys_took_focus_from_stays_theirs() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(105);
        let took = async |id, by| {
            display
                .run(move |w| w.remember(window(id), by))
                .await
                .unwrap();
            waiting(&display).await.0
        };
        let (agent, user) = (TakenBy::Agent, TakenBy::User);
        assert_eq!(took(1, agent).await, [pending(1, 0, agent)]);
        assert_eq!(took(1, user).await, [pending(1, 0, user)]);
        assert_eq!(took(1, agent).await, [pending(1, 0, user)]);
        // The user moved on to another window of the app since.
        assert_eq!(took(2, agent).await, [pending(2, 0, agent)]);
    });
}
