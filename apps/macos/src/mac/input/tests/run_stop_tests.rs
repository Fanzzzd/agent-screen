//! A queued action withdrawn, or its display taken over, while its run
//! prepares: no key, character or press of it goes out.

use super::super::focus::{
    KeyDelivery, LiveReach, Stops, WakeOutcome, deliver_guarded_key_with, deliver_wake_click_with,
};
use super::super::forwarder::{AgentStop, Forwarder, RunStop};
use super::super::stamping::{deliver_guarded, key_event};
use super::super::worker::Worker;
use super::super::{Button, FrontState};
use crate::keychord::Modifiers;
use crate::mac::app_turn;
use crate::model::WindowTarget;
use agent_screen_model::app_turn::What;
use agent_screen_model::key_window::PostGate;
use agent_screen_model::takeover_end::Takeover;
use objc2_core_graphics::{CGEventFlags, CGEventType};
use std::cell::Cell;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// What `sends` does for a run whose stop comes while another session has
/// the turn at `pid`, for a withdrawal and for a Takeover. It gets the
/// run's stop, and its thread is an input thread of display 74.
fn stopped_in_the_wait<T: Send + 'static>(pid: i32, sends: fn(i32, &AgentStop) -> T) -> [T; 2] {
    [false, true].map(|taken_over| {
        let display = Forwarder::for_display(74);
        let stop = RunStop::default();
        let run = display.clone().for_run(Some(&stop));
        let other = app_turn::hold(pid, 75, What::Keys).unwrap();
        let started = Instant::now();
        let sending = std::thread::spawn(move || {
            app_turn::bind(74);
            let sent = sends(pid, &run.stopped);
            assert_eq!(app_turn::job_done(), None, "a stop is not `app_busy`");
            sent
        });
        std::thread::sleep(Duration::from_millis(120));
        assert!(!sending.is_finished(), "the other session has the turn");
        if taken_over {
            display.takeover(Takeover { on: true, epoch: 1 });
        } else {
            stop.ended.store(true, Ordering::Release);
        }
        let sent = sending.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
        drop(other);
        sent
    })
}

#[test]
fn a_key_stopped_in_the_wait_for_the_turn_never_goes_down() {
    let sent = stopped_in_the_wait(i32::MAX - 24, |pid, stop| {
        let down = key_event(None, 36, true, CGEventFlags::empty(), true).unwrap();
        let mut released = false;
        let press = deliver_guarded_key_with(
            &mut released,
            PostGate::Background,
            &|| stop.is_set(),
            &|| false,
            &|| FrontState::Background,
            |_| LiveReach::Safe,
            |wait_allowed, post_allowed| {
                deliver_guarded(&down, pid, true, wait_allowed, post_allowed)
            },
            |released| *released = true,
        );
        (press, released)
    });
    assert_eq!(sent, [(KeyDelivery::Stopped, false); 2]);
}

#[test]
fn a_wake_click_stopped_in_the_wait_for_the_turn_neither_presses_nor_releases() {
    let sent = stopped_in_the_wait(i32::MAX - 25, |pid, stop| {
        let target = WindowTarget {
            pid,
            window_id: u32::MAX - 1,
        };
        let mut w = Worker::new();
        let group = w.next_group();
        let none = CGEventFlags::empty();
        let left = CGEventType::LeftMouseDown;
        let down = w
            .mouse_event(left, (0.0, 0.0), target, Button::Left, 1, group, none)
            .unwrap();
        let (woken, released) = (Cell::new(false), Cell::new(false));
        let woke = deliver_wake_click_with(
            &mut w,
            Stops::flag(&|| stop.is_set()),
            &|| false,
            &|| FrontState::Background,
            |_, _, _| {},
            |_, wait_allowed, post_allowed| {
                deliver_guarded(&down, pid, false, wait_allowed, post_allowed)
            },
            |_| woken.set(true),
            |_| released.set(true),
            || {},
        );
        (woke, woken.get(), released.get())
    });
    assert_eq!(sent, [(WakeOutcome::Stopped, false, false); 2]);
}

#[test]
fn a_run_withdrawn_or_taken_over_before_the_worker_gets_to_it_sends_nothing() {
    for taken_over in [false, true] {
        futures::executor::block_on(async {
            let display = Forwarder::for_display(73);
            let stop = RunStop::default();
            let run = display.clone().for_run(Some(&stop));
            let (resume, wait) = std::sync::mpsc::channel::<()>();
            display.send(move |_| wait.recv().unwrap());
            let nowhere = (-90_000.0, -90_000.0);
            let mut click = std::pin::pin!(run.click_in(
                nowhere,
                Button::Left,
                1,
                Modifiers::default(),
                None,
                false,
                None,
                None,
                None,
            ));
            assert!(futures::poll!(&mut click).is_pending());
            // The queue trips the run's stop at a withdrawal and at a Takeover,
            // and the user's hand-back leaves it tripped.
            stop.ended.store(true, Ordering::Release);
            if taken_over {
                display.takeover(Takeover { on: true, epoch: 1 });
                display.takeover(Takeover {
                    on: false,
                    epoch: 2,
                });
            }
            resume.send(()).unwrap();
            let clicked = click.await;
            assert!(clicked.stopped && clicked.hit.is_none());
            assert!(run.agent_stopped());
            // Another action on the display goes on. What follows input that
            // went out goes on after a withdrawal, and not after a Takeover.
            assert!(!display.agent_stopped());
            assert_eq!(run.once_sent().agent_stopped(), taken_over);
        });
    }
}
