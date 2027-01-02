//! Hand-backs of focus to the user's window that failed and run again, and
//! a Takeover that starts and ends before they do.

use super::super::forwarder::{AgentStop, Forwarder};
use super::super::hand_back::{Attempt, Restore, TakenBy};
use super::super::worker::Worker;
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
        owed: false,
    }
}

/// The same, which its last try asked the timer to hand back.
const fn owed(window_id: u32, failures: u8, by: TakenBy) -> Restore {
    Restore {
        owed: true,
        ..pending(window_id, failures, by)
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
    assert_eq!(waiting(display).await, (vec![owed(1, 2, by)], true));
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
        w.retry_hand_backs(&stopped);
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
        let kept = (vec![owed(1, 2, TakenBy::User)], true);
        assert_eq!(waiting(&display).await, kept);
        // The timer fires with the display still the user's.
        let due = display
            .run(|w| {
                let (_, stopped) = w.retry.clone().unwrap();
                w.retry_hand_backs(&stopped);
                (w.restore.clone(), w.retry.is_some())
            })
            .await;
        assert_eq!(due, Some(kept));
    });
}

#[test]
fn a_takeover_that_ends_right_after_it_cut_a_try_keeps_the_users_retry() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(106);
        fail_a_hand_back(&display, TakenBy::User).await;
        display.takeover(Takeover { on: true, epoch: 1 });
        let ending = display.clone();
        let after = display
            .run(move |w| {
                let (_, stopped) = w.retry.clone().unwrap();
                let cut = |w: &Worker, entry, stop: &AgentStop| {
                    let attempt = w.hand_back_to(entry, stop);
                    ending.takeover(Takeover {
                        on: false,
                        epoch: 2,
                    });
                    assert!(!stop.is_set());
                    assert_eq!(attempt, Attempt::Paused);
                    attempt
                };
                w.restore_with(&stopped, |r| r.owed, cut);
                (w.restore.clone(), w.retry.is_some())
            })
            .await;
        assert_eq!(after, Some((vec![owed(1, 2, TakenBy::User)], true)));
    });
}

/// A window of the user's own whose hand-back waits for them to leave the
/// Viewer, beside one of the agent's that the timer runs again. A try at
/// the user's would count another failure.
async fn only_the_agents_is_owed(display: &Forwarder) -> Restore {
    fail_a_hand_back(display, TakenBy::Agent).await;
    let users = Restore {
        window: WindowTarget {
            pid: window(2).pid - 1,
            window_id: 2,
        },
        ..pending(2, 1, TakenBy::User)
    };
    display.run(move |w| w.restore.push(users)).await.unwrap();
    users
}

#[test]
fn a_takeover_ends_the_agents_retry_beside_a_window_of_the_users_own() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(107);
        let users = only_the_agents_is_owed(&display).await;
        take_over_and_hand_back(&display);
        assert_eq!(waiting(&display).await, (vec![users], false));
    });
}

#[test]
fn the_agents_retry_leaves_a_window_of_the_users_own_alone() {
    futures::executor::block_on(async {
        let display = Forwarder::for_display(108);
        let users = only_the_agents_is_owed(&display).await;
        let after = display
            .run(|w| {
                let (_, stopped) = w.retry.clone().unwrap();
                w.retry_hand_backs(&stopped);
                (w.restore.clone(), w.retry.is_some())
            })
            .await;
        // The agent's third failure lets its window go.
        assert_eq!(after, Some((vec![users], false)));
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
            ..pending(3, 0, TakenBy::Agent)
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
        // So does the retry it is owed.
        display.run(|w| w.restore[0].owed = true).await.unwrap();
        assert_eq!(took(1, agent).await, [owed(1, 0, user)]);
        // The user moved on to another window of the app since.
        assert_eq!(took(2, agent).await, [pending(2, 0, agent)]);
    });
}
