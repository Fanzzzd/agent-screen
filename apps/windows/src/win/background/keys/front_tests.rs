//! Shortcuts for an app that the user visits meanwhile.
use super::super::attach::tests::{front_window, go_to, show, with_front};
use super::super::frame::display_of;
use super::super::held_button::{WATCH, user_stays_out};
use super::super::hold::tests::{answer_sent, read_next, slow_app};
use super::super::reach::front;
use super::*;
use std::cell::Cell;
use std::sync::mpsc::TryRecvError;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{KEYEVENTF_KEYUP, keybd_event};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GWL_STYLE, MoveWindow, SW_SHOW, SetForegroundWindow, SetParent, SetWindowLongW,
    ShowWindow, WM_KEYDOWN, WS_CHILD,
};

/// Go from `users`, a window of this thread, to `target` of another thread until `seen`.
fn visit(target: HWND, users: HWND, seen: impl Fn() -> bool) {
    let start = Instant::now();
    while !seen() {
        assert!(start.elapsed() < ACT_TIMEOUT * 8);
        // Only the app in front may give the front away, and other tests may have taken it.
        go_to(users, || front() == users);
        // SAFETY: shows and activates a window of this process.
        unsafe {
            // Away from the windows that other tests click.
            MoveWindow(target, 400, 400, 50, 50, 0);
            ShowWindow(target, SW_SHOW);
            SetForegroundWindow(target);
        }
        let asked = Instant::now();
        while !seen() && asked.elapsed() < WATCH * 5 {
            answer_sent();
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[test]
fn a_shortcut_ends_once_its_app_had_the_front_while_a_modifier_was_shown() {
    with_front(|| {
        let (windows, _, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
        let (target, users) = (windows[0] as HWND, front_window());
        go_to(users, || front() == users);
        let (shown, visited) = (Cell::new(Vec::new()), Cell::new(false));
        let sent = while_in_background(
            target,
            |modifiers| {
                if !visited.replace(true) {
                    visit(target, users, || front() == target);
                }
                let held = modifiers();
                // The user is away again before the answer.
                go_to(users, || front() == users);
                shown.set(held);
                true
            },
            || Ok(()),
            |may_press, show| {
                show(&[VK_CONTROL])?;
                may_press()
            },
        );
        let Sent::Parted(rest) = sent else {
            panic!("the shortcut went on");
        };
        let done = rest.recv_timeout(ACT_TIMEOUT);
        assert!(matches!(
            done,
            Ok(Said::Done(Err(WindowError::AppInFront(_))))
        ));
        assert!(!shown.take().contains(&VK_CONTROL));
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(users) };
    });
}

#[test]
fn a_modifier_the_user_holds_elsewhere_is_not_left_in_the_app_they_visited() {
    /// Lets go of the key at the end.
    struct Pressed;
    impl Drop for Pressed {
        fn drop(&mut self) {
            // SAFETY: lets go of a key.
            unsafe { keybd_event(VK_RCONTROL.to_le_bytes()[0], 0, KEYEVENTF_KEYUP, 0) };
        }
    }
    for leaves_before in [true, false] {
        with_front(|| {
            let (windows, _, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
            let (target, users) = (windows[0] as HWND, front_window());
            go_to(users, || front() == users);
            let (shown, visited) = (Cell::new(Vec::new()), Cell::new(false));
            let pressed = Pressed;
            let sent = while_in_background(
                target,
                |modifiers| {
                    let first = !visited.replace(true);
                    if first {
                        visit(target, users, || front() == target);
                        // SAFETY: presses a key that does nothing alone.
                        unsafe { keybd_event(VK_RCONTROL.to_le_bytes()[0], 0, 0, 0) };
                        while !is_down(VK_RCONTROL) {
                            std::thread::yield_now();
                        }
                    }
                    if first && leaves_before {
                        // The app was in front once, which ends the shortcut.
                        modifiers();
                        go_to(users, || front() == users);
                    }
                    let held = modifiers();
                    assert!(!first || leaves_before || held == [VK_RCONTROL]);
                    if first && !leaves_before {
                        go_to(users, || front() == users);
                    }
                    shown.set(held);
                    true
                },
                || Ok(()),
                |_, show| show(&[VK_CONTROL]),
            );
            drop(pressed);
            assert!(matches!(sent, Sent::Parted(_)));
            assert!(shown.take().is_empty());
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(users) };
        });
    }
}

#[test]
fn a_permission_that_comes_after_the_user_was_in_the_app_presses_no_key() {
    with_front(|| {
        let (windows, _, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
        let (target, users) = (windows[0], front_window());
        go_to(users, || front() == users);
        let ((ask, asked), (permit, permitted)) = (channel(), channel());
        let sending = std::thread::spawn(move || {
            while_in_background(
                target as HWND,
                |modifiers| modifiers().is_empty(),
                move || {
                    ask.send(()).unwrap();
                    permitted.recv_timeout(ACT_TIMEOUT * 16).unwrap();
                    Ok(())
                },
                |may_press, _| may_press(),
            )
        });
        asked.recv_timeout(ACT_TIMEOUT).unwrap();
        visit(target as HWND, users, || sending.is_finished());
        // The user is away again before the permission.
        go_to(users, || front() == users);
        permit.send(()).unwrap();
        let Sent::Parted(rest) = sending.join().unwrap() else {
            panic!("the shortcut went on");
        };
        let done = rest.recv_timeout(ACT_TIMEOUT);
        assert!(matches!(
            done,
            Ok(Said::Done(Err(WindowError::AppInFront(_))))
        ));
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(users) };
    });
}

#[test]
fn an_app_with_a_control_in_the_window_in_front_gets_no_input_elsewhere() {
    with_front(|| {
        let users = front_window();
        let (parent, (made, windows), (go, going)) = (users as usize, channel(), channel::<()>());
        let app = std::thread::spawn(move || {
            let (target, control) = (front_window(), front_window());
            show(target);
            made.send(target as usize).unwrap();
            let mut inside = false;
            loop {
                match going.try_recv() {
                    // SAFETY: the control belongs to this thread.
                    Ok(()) if !inside => unsafe {
                        SetWindowLongW(control, GWL_STYLE, WS_CHILD.cast_signed());
                        SetParent(control, parent as HWND);
                        inside = true;
                        made.send(control as usize).unwrap();
                    },
                    Err(TryRecvError::Empty) => {}
                    _ => return,
                }
                read_next();
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        let target = windows.recv_timeout(ACT_TIMEOUT).unwrap() as HWND;
        let (thread, display) = (thread_of(target), display_of(target).unwrap());
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x41,
        };
        go_to(users, || front() == users);
        assert!(!in_front(thread) && user_stays_out(target, thread, display));
        go.send(()).unwrap();
        while windows.try_recv().is_err() {
            answer_sent();
        }
        go_to(users, || front() == users);
        assert_ne!(thread_of(users), thread);
        assert!(in_front(thread) && !user_stays_out(target, thread, display));
        let sent = post_key_chord(&Began::default(), target as u64, &chord, &|_| Ok(()));
        assert!(matches!(sent, Err(WindowError::AppInFront(_))));
        drop(go);
        while !app.is_finished() {
            answer_sent();
        }
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(users) };
    });
}
