//! Which keys and buttons an app sees as held while it reads background input.
use super::attach::tests::show;
use super::attach::{ACT_TIMEOUT, Attached, act_attached, edit_key_state};
use super::held_button::{HeldState, WATCH, tests::REFUSED};
use super::hold::tests::own_window_in;
use super::hold::{Gesture, Hold, release_client};
use super::keys::post_key_chord;
use super::modifiers::show_held;
use super::owner::tests::owners;
use super::pace::{Read, let_it_read};
use super::reach::thread_of;
use super::win_impl::{post, release};
use crate::win::delivery::Began;
use crate::win::uia::ACTION_TIMEOUT;
use crate::win::windows::{KeyChord, MouseButton, WindowError};
use std::cell::{Cell, RefCell};
use std::fmt::Debug;
use std::ptr::null_mut;
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, MoveWindow, PostThreadMessageW, WM_APP, WM_KEYDOWN,
    WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_SETFOCUS, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const LEFT: u16 = 0x01;
const SHIFT: u16 = 0x10;
const ALT: u16 = 0x12;
const F: u16 = 0x46;

/// A key or button message, and which of the asked keys its reader saw as down.
pub(super) type Told = (u32, WPARAM, Vec<u16>);

/// A thread with a window that tells of each key, left button and `WM_APP` message it reads, and
/// which of `keys` are down for it then. A posted `WM_SETFOCUS`, which Windows only ever sends,
/// has it take the focus of its thread, and it tells of that as well.
pub(super) fn telling_app(keys: &'static [u16]) -> (usize, Receiver<Told>) {
    let (made, window) = channel();
    let (tell, told) = channel();
    std::thread::spawn(move || {
        let hwnd = own_window_in(null_mut());
        show(hwnd);
        made.send(hwnd as usize).unwrap();
        loop {
            // SAFETY: `msg` is valid writable memory; the messages go to this thread.
            let msg = unsafe {
                let mut msg: MSG = std::mem::zeroed();
                GetMessageW(&raw mut msg, null_mut(), 0, 0);
                msg
            };
            let kinds = [
                WM_KEYDOWN,
                WM_KEYUP,
                WM_SYSKEYDOWN,
                WM_SYSKEYUP,
                WM_LBUTTONDOWN,
                WM_LBUTTONUP,
                WM_APP,
                WM_SETFOCUS,
            ];
            if msg.message == WM_SETFOCUS {
                // SAFETY: the window belongs to this thread.
                unsafe { SetFocus(hwnd) };
            }
            if !kinds.contains(&msg.message) {
                // SAFETY: hands the message to its window on this thread.
                unsafe { DispatchMessageW(&raw const msg) };
                continue;
            }
            // SAFETY: reads the key state of this thread.
            let down = |vk: &&u16| unsafe { GetKeyState(i32::from(**vk)) } < 0;
            let seen = keys.iter().filter(down).copied().collect();
            if tell.send((msg.message, msg.wParam, seen)).is_err() {
                return;
            }
        }
    });
    (window.recv().unwrap(), told)
}

/// Windows sets the keys of a thread anew when its window gains or loses the front, which
/// other tests on the desktop may cause at any time.
pub(super) fn in_some_try(works: impl Fn() -> Result<(), String>) {
    let failed: Vec<_> = (0..5).map_while(|_| works().err()).collect();
    assert!(failed.len() < 5, "{failed:#?}");
}

fn same<T: PartialEq + Debug>(seen: &T, expected: &T) -> Result<(), String> {
    (seen == expected)
        .then_some(())
        .ok_or_else(|| format!("saw {seen:?}, not {expected:?}"))
}

fn shown_left(window: usize) -> Gesture {
    let button = MouseButton::Left;
    let gesture = Gesture::new(window as u64);
    gesture.begin().unwrap();
    let state = HeldState::of(window as HWND, button, || Ok(())).unwrap();
    assert!(state.keep());
    let whose = owners(window as HWND, window as HWND);
    let hold = (Hold::Client { window, button }, whose);
    gesture.hold(&Began::default(), hold, Some(state)).unwrap();
    gesture
}

#[test]
fn an_app_sees_the_button_down_at_the_press_and_up_at_the_release() {
    for cancelled in [false, true] {
        in_some_try(|| {
            let (window, told) = telling_app(&[LEFT]);
            let hwnd = window as HWND;
            let gesture = shown_left(window);
            post(hwnd, WM_LBUTTONDOWN, 1, 0).unwrap();
            if cancelled {
                gesture.cancel(&Began::default());
            } else {
                gesture.show_up().unwrap();
                gesture
                    .end(&Began::default(), |_| {
                        release_client(&Began::default(), window as u64, hwnd, WM_LBUTTONUP, 0)
                    })
                    .unwrap();
            }
            let expected = vec![(WM_LBUTTONDOWN, 1, vec![LEFT]), (WM_LBUTTONUP, 0, vec![])];
            same(&told.try_iter().collect(), &expected)
        });
    }
}

/// Take the place of the shown button for `busy`. The app still sees the button as down, once
/// it has read a message while the button was shown.
fn replace(window: usize, busy: Duration) {
    let act = move |_: Option<&Attached>| std::thread::sleep(busy);
    let hwnd = window as HWND;
    act_attached(hwnd, busy + ACT_TIMEOUT, |_| Ok(()), |_| Ok(()), act, || ()).unwrap();
}

fn is_left_down(window: usize, told: &Receiver<Told>) -> bool {
    post(window as HWND, WM_APP, 0, 0).unwrap();
    assert!(let_it_read(window as HWND) == Read::Yes);
    !told.try_iter().last().unwrap().2.is_empty()
}

#[test]
fn a_button_comes_up_after_another_attachment_took_its_place() {
    for dropped in [false, true] {
        let (window, told) = telling_app(&[LEFT]);
        let gesture = shown_left(window);
        is_left_down(window, &told);
        replace(window, Duration::from_millis(50));
        if dropped {
            gesture.cancel(&Began::default());
        } else {
            gesture.show_up().unwrap();
        }
        assert!(!is_left_down(window, &told));
        gesture.cancel(&Began::default());
    }
}

#[test]
fn a_button_comes_up_even_when_what_took_its_place_lasts() {
    let (window, told) = telling_app(&[LEFT]);
    let gesture = shown_left(window);
    is_left_down(window, &told);
    let busy = ACT_TIMEOUT * 2;
    let replacing = std::thread::spawn(move || replace(window, busy));
    std::thread::sleep(ACT_TIMEOUT / 5);
    let start = Instant::now();
    gesture.show_up().unwrap();
    assert!(start.elapsed() > ACT_TIMEOUT);
    assert!(!is_left_down(window, &told));
    replacing.join().unwrap();
    gesture.cancel(&Began::default());
}

#[test]
fn a_release_whose_button_stays_shown_as_held_is_not_reported_as_done() {
    for replaced in [false, true] {
        let (window, told) = telling_app(&[LEFT]);
        let gesture = shown_left(window);
        is_left_down(window, &told);
        let thread = thread_of(window as HWND);
        let stays = if replaced {
            // What took its place lasts for longer than a release waits.
            let busy = ACTION_TIMEOUT * 3 / 2;
            let stays = std::thread::spawn(move || replace(window, busy));
            std::thread::sleep(ACT_TIMEOUT / 5);
            Some(stays)
        } else {
            REFUSED.lock().push(thread);
            None
        };
        let gate = |_| Ok(());
        let at = (5, 5);
        let released = release(
            &Began::default(),
            window as u64,
            gesture,
            at,
            MouseButton::Left,
            &gate,
            &|| Ok(()),
        );
        assert!(
            matches!(released, Err(WindowError::ButtonStuck(_))),
            "{replaced}: {released:?}"
        );
        // The release arrives all the same, and the button is cleared once that works.
        assert!(told.try_iter().any(|(msg, ..)| msg == WM_LBUTTONUP));
        assert!(gesture.held().is_none());
        REFUSED.lock().retain(|refused| *refused != thread);
        if let Some(stays) = stays {
            stays.join().unwrap();
        }
        let start = Instant::now();
        while is_left_down(window, &told) {
            assert!(start.elapsed() < ACTION_TIMEOUT, "{replaced}");
        }
    }
}

#[test]
fn a_replaced_button_comes_up_once_the_user_may_work_in_its_window() {
    in_some_try(|| {
        let (window, told) = telling_app(&[LEFT]);
        let gesture = shown_left(window);
        is_left_down(window, &told);
        replace(window, WATCH);
        std::thread::sleep(WATCH * 5);
        let stays = is_left_down(window, &told);
        // SAFETY: moves a window of this process off the display it was pressed on.
        unsafe { MoveWindow(window as HWND, -5000, 0, 50, 50, 0) };
        std::thread::sleep(WATCH * 10);
        let ends = !is_left_down(window, &told);
        gesture.cancel(&Began::default());
        same(&(stays, ends), &(true, true))
    });
}

#[test]
fn a_replaced_button_stays_down_when_another_thread_sets_keys() {
    in_some_try(|| {
        let (window, told) = telling_app(&[LEFT]);
        let gesture = shown_left(window);
        assert!(is_left_down(window, &told));
        replace(window, WATCH);
        std::thread::sleep(WATCH * 3);
        let (other, _other_told) = telling_app(&[SHIFT]);
        std::thread::spawn(move || {
            let attached = Attached::to(other as HWND).unwrap();
            assert!(edit_key_state(&attached, |keys| keys
                [usize::from(SHIFT)] |=
                0x80));
            assert!(edit_key_state(&attached, |keys| keys
                [usize::from(SHIFT)] &=
                0x7F));
        })
        .join()
        .unwrap();
        let stays = is_left_down(window, &told);
        gesture.cancel(&Began::default());
        let ends = !is_left_down(window, &told);
        same(&(stays, ends), &(true, true))
    });
}

#[test]
fn a_replaced_button_that_is_dropped_at_once_comes_up() {
    let (window, told) = telling_app(&[LEFT]);
    let state = HeldState::of(window as HWND, MouseButton::Left, || Ok(())).unwrap();
    is_left_down(window, &told);
    std::thread::scope(|scope| {
        scope.spawn(|| replace(window, WATCH));
        while state.keep() {
            std::thread::yield_now();
        }
        drop(state);
    });
    let start = Instant::now();
    while is_left_down(window, &told) {
        assert!(start.elapsed() < ACT_TIMEOUT * 4);
    }
}

#[test]
fn an_app_sees_each_modifier_as_held_from_its_press_to_its_release() {
    in_some_try(|| {
        let (window, told) = telling_app(&[SHIFT, ALT]);
        let (hwnd, raw) = (window as HWND, window as u64);
        let chord = KeyChord {
            modifiers: vec![SHIFT, ALT],
            key: F,
        };
        let key = |msg, vk: u16, held: &[u16]| (msg, usize::from(vk), held.to_vec());
        let all = [
            key(WM_KEYDOWN, SHIFT, &[SHIFT]),
            key(WM_SYSKEYDOWN, ALT, &[SHIFT, ALT]),
            key(WM_SYSKEYDOWN, F, &[SHIFT, ALT]),
            key(WM_SYSKEYUP, F, &[SHIFT, ALT]),
            key(WM_KEYUP, ALT, &[SHIFT]),
            key(WM_KEYUP, SHIFT, &[]),
        ];
        // The gate refuses from its call number `limit` on.
        let mut stopped = Vec::new();
        for limit in 0.. {
            let asked = Cell::new(0);
            let gate = |_| {
                asked.set(asked.get() + 1);
                (asked.get() <= limit)
                    .then_some(())
                    .ok_or(WindowError::AppInFront(raw))
            };
            let sent = post_key_chord(&Began::default(), raw, &chord, &gate);
            post(hwnd, WM_APP, 0, 0).unwrap();
            assert!(let_it_read(hwnd) == Read::Yes);
            let mut seen: Vec<_> = told.try_iter().collect();
            // Nothing stays shown.
            same(&seen.pop(), &Some((WM_APP, 0, vec![])))?;
            if sent.is_ok() {
                same(&seen, &all.to_vec())?;
                break;
            }
            let downs = seen.len() / 2;
            same(&seen, &[&all[..downs], &all[all.len() - downs..]].concat())?;
            stopped.push(downs);
        }
        let between = stopped.contains(&0) && stopped.contains(&1);
        between.then_some(()).ok_or_else(|| format!("{stopped:?}"))
    });
}

#[test]
fn modifiers_that_windows_refuses_to_clear_come_up_later() {
    // The shortcut may close its control, while the thread goes on with its other windows.
    for gone in [false, true] {
        let (window, told) = telling_app(&[SHIFT]);
        std::thread::spawn(move || {
            let hwnd = window as HWND;
            let attached = Attached::to(hwnd).unwrap();
            assert!(edit_key_state(&attached, |keys| keys
                [usize::from(SHIFT)] |=
                0x80));
            let thread = attached.thread();
            let down = || {
                // SAFETY: posts a message without pointers to a thread.
                unsafe { PostThreadMessageW(thread, WM_APP, 0, 0) };
                !told.recv().unwrap().2.is_empty()
            };
            assert!(down());
            let control = if gone { null_mut() } else { hwnd };
            assert!(!show_held(&attached, control, &Vec::new, |_| false));
            drop(attached);
            assert!(!down());
        })
        .join()
        .unwrap();
    }
}

#[test]
fn a_modifier_the_user_lets_go_of_is_not_shown_again() {
    let (window, _told) = telling_app(&[]);
    std::thread::spawn(move || {
        let hwnd = window as HWND;
        let attached = Attached::to(hwnd).unwrap();
        // They let go between the refused try and the next one.
        let tries = RefCell::new(Vec::new());
        let held = || match tries.borrow().len() {
            0 => vec![SHIFT],
            _ => Vec::new(),
        };
        assert!(show_held(&attached, hwnd, &held, |held| {
            tries.borrow_mut().push(held.to_vec());
            tries.borrow().len() > 1
        }));
        assert_eq!(tries.into_inner(), [vec![SHIFT], vec![]]);
    })
    .join()
    .unwrap();
}
