//! What an app gets of presses that end early, late or while it is busy.
use super::super::attach::ACT_TIMEOUT;
use super::super::attach::tests::show;
use super::super::frame::{bounds_of, display_of};
use super::super::owner::Owner;
use super::super::owner::tests::{Replaced, owners, reused};
use super::super::scroll_bar::{post_wheel, press_part};
use super::super::win_impl::{let_up, move_to, post, release};
use super::*;
use crate::win::windows::move_in_order;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, TryRecvError, channel};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GWL_STYLE, GWLP_WNDPROC, HWND_MESSAGE, MSG,
    MoveWindow, PM_QS_SENDMESSAGE, PM_REMOVE, PeekMessageW, SB_LINEDOWN, SW_SHOWNOACTIVATE,
    SetParent, SetWindowLongPtrW, SetWindowLongW, ShowWindow, WM_GETICON, WM_LBUTTONDOWN,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_SETICON, WM_SYSCOMMAND, WM_VSCROLL, WS_CHILD,
};

fn pressed(hwnd: HWND) -> Gesture {
    let window = hwnd as usize;
    holding(hwnd, Hold::Done { window })
}

#[test]
fn a_press_cancelled_after_its_last_check_releases_nothing() {
    let hwnd = own_window();
    let gesture = pressed(hwnd);
    gesture.ensure_current().unwrap();
    cancel_press(hwnd as usize as u64, gesture.press);
    assert!(gesture.end(&Began::default(), |_| Ok(())).is_err());
}

#[test]
fn an_old_press_cannot_end_a_newer_one() {
    let hwnd = own_window();
    let (old, new) = (pressed(hwnd), pressed(hwnd));
    let began = Began::default();
    old.cancel(&began);
    assert!(old.end(&began, |_| Ok(())).is_err());
    assert!(!began.get());
    assert!(new.end(&Began::default(), |_| Ok(())).is_ok());
}

/// A window of this thread.
pub(in crate::win) fn own_window() -> HWND {
    own_window_in(HWND_MESSAGE)
}

pub(in super::super) fn own_window_in(parent: HWND) -> HWND {
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: the class name is nul-terminated and outlives the call.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            0,
            0,
            0,
            50,
            50,
            parent,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    hwnd
}

/// What reaches `hwnd` until `last` does.
pub(in super::super) fn read_until(hwnd: HWND, last: (u32, WPARAM)) -> Vec<(u32, WPARAM)> {
    let mut seen = Vec::new();
    let start = Instant::now();
    while seen.last() != Some(&last) && start.elapsed() < ROOM * 3 {
        // SAFETY: `msg` is valid writable memory, and the window is this thread's.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        // SAFETY: as above.
        if unsafe { PeekMessageW(&raw mut msg, hwnd, 0, 0, PM_REMOVE) } == 0 {
            std::thread::sleep(Duration::from_millis(5));
        } else if msg.message != WM_NULL {
            seen.push((msg.message, msg.wParam));
        }
    }
    seen
}

pub(in super::super) fn answer_sent() {
    // SAFETY: `msg` is valid writable memory. The filter takes nothing posted, and looking
    // lets sent messages in.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_QS_SENDMESSAGE);
    }
}

/// Take one posted message for any window of this thread and hand it to its window.
pub(in super::super) fn read_next() -> Option<u32> {
    // SAFETY: `msg` is valid writable memory; the messages go to this thread.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        if PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
            return None;
        }
        DispatchMessageW(&raw const msg);
        Some(msg.message)
    }
}

pub(in super::super) fn holding(hwnd: HWND, hold: Hold) -> Gesture {
    let gesture = Gesture::new(hwnd as usize as u64);
    gesture.begin().unwrap();
    let owners = owners(hwnd, hold.window());
    gesture
        .hold(&Began::default(), (hold, owners), None)
        .unwrap();
    gesture
}

#[test]
fn a_release_the_app_had_no_room_for_still_arrives() {
    let hwnd = own_window();
    while post(hwnd, WM_NULL, 0, 0).is_ok() {}
    let window = hwnd as usize;
    let button = MouseButton::Left;
    let gesture = holding(hwnd, Hold::Client { window, button });
    let release = std::thread::spawn(move || {
        gesture.end(&Began::default(), |_| {
            post(window as HWND, WM_LBUTTONUP, 0, 0)
        })
    });
    std::thread::sleep(ACT_TIMEOUT);
    let seen = read_until(hwnd, (WM_LBUTTONUP, 0));
    assert_eq!(seen, [(WM_CANCELMODE, 0), (WM_LBUTTONUP, 0)]);
    assert!(release.join().unwrap().is_err());
}

#[test]
fn the_window_that_got_the_number_of_a_pressed_one_does_not_get_its_release() {
    let hwnd = own_window();
    let (window, button) = (hwnd as usize, MouseButton::Left);
    let gesture = Gesture::new(window as u64);
    gesture.begin().unwrap();
    let hold = (Hold::Client { window, button }, reused(owners(hwnd, hwnd)));
    let began = Began::default();
    gesture.hold(&began, hold, None).unwrap();
    assert!(gesture.while_held(|| panic!("it got input")).is_err());
    assert!(
        gesture
            .end(&began, |_| panic!("it got the release"))
            .is_err()
    );
    assert!(!began.get());
    assert_eq!(read_next(), None);
}

#[test]
fn a_release_that_waits_for_room_is_dropped_once_its_window_is_another() {
    let hwnd = own_window();
    while post(hwnd, WM_NULL, 0, 0).is_ok() {}
    let asked = AtomicUsize::new(0);
    let still = || asked.fetch_add(1, Ordering::SeqCst) == 0;
    let up = (WM_LBUTTONUP, 0, 0);
    assert!(!post_by(hwnd, up, Instant::now() + ROOM, still).unwrap());
    assert_eq!(asked.load(Ordering::SeqCst), 2);
    while let Some(read) = read_next() {
        assert_eq!(read, WM_NULL);
    }
}

#[test]
fn a_control_that_moved_to_another_window_of_its_app_still_gets_the_release() {
    let (windows, ups, _stop) = slow_app(3, Duration::ZERO, WM_LBUTTONUP);
    let [first, second, control] = [windows[0], windows[1], windows[2]].map(|w| w as HWND);
    let moves_to = |top| {
        // SAFETY: moves a control of this test, whose app answers.
        unsafe {
            SetWindowLongW(control, GWL_STYLE, WS_CHILD.cast_signed());
            SetParent(control, top);
        }
    };
    moves_to(first);
    let (window, button) = (control as usize, MouseButton::Left);
    let gesture = holding(first, Hold::Client { window, button });
    moves_to(second);
    let began = Began::default();
    gesture.cancel(&began);
    assert!(began.get());
    assert_eq!(ups.load(Ordering::SeqCst), 1);
}

/// End a press on an app that reads nothing for 1.2 s. Whether it had read the release by
/// then, and how many it got.
/// Whether the app had read the release when `end` returned, and how many it read. The app
/// is busy for a while first, and `answers` says whether it takes sent messages meanwhile.
fn ended_while_busy(answers: bool, end: impl FnOnce(Gesture, HWND)) -> (bool, usize) {
    let read = Arc::new(AtomicBool::new(false));
    let (made, window) = channel();
    let (stop, stopped) = channel::<()>();
    let app = std::thread::spawn({
        let read = Arc::clone(&read);
        move || {
            let hwnd = own_window();
            made.send(hwnd as usize).unwrap();
            if answers {
                drop_marks(hwnd);
            }
            let busy = Instant::now();
            while busy.elapsed() < Duration::from_millis(1200) {
                std::thread::sleep(Duration::from_millis(1));
                if answers {
                    answer_sent();
                }
            }
            let mut ups = 0;
            while stopped.try_recv().is_err() {
                if read_next() == Some(WM_LBUTTONUP) {
                    ups += 1;
                    read.store(true, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
            ups
        }
    });
    let window = window.recv().unwrap();
    let button = MouseButton::Left;
    let hwnd = window as HWND;
    end(holding(hwnd, Hold::Client { window, button }), hwnd);
    let seen = read.load(Ordering::SeqCst);
    stop.send(()).unwrap();
    (seen, app.join().unwrap())
}

#[test]
fn a_press_is_over_only_when_a_busy_app_has_read_its_release() {
    assert_eq!(
        ended_while_busy(false, |press, _| press.cancel(&Began::default())),
        (true, 1)
    );
    let released = ended_while_busy(false, |press, hwnd| {
        press
            .end(&Began::default(), |_| {
                release_client(
                    &Began::default(),
                    hwnd as usize as u64,
                    hwnd,
                    WM_LBUTTONUP,
                    0,
                )
            })
            .unwrap();
    });
    assert_eq!(released, (true, 1));
}

#[test]
fn an_app_that_only_answers_sent_messages_has_not_read_the_release() {
    assert_eq!(
        ended_while_busy(true, |press, _| press.cancel(&Began::default())),
        (true, 1)
    );
}

#[test]
fn a_window_without_marks_borrows_one_from_its_thread() {
    // Windows gives a thread its input method window with the first window on the desktop.
    let hwnd = own_window_in(null_mut());
    drop_marks(hwnd);
    let start = Instant::now();
    let app = hwnd as usize;
    let asked = std::thread::spawn(move || let_it_read_by(app as HWND, start + ROOM) == Read::Yes);
    while !asked.is_finished() && start.elapsed() < ROOM {
        read_next();
    }
    assert!(asked.join().unwrap());
}

/// A thread that makes `count` windows without marks and for `busy` answers only sent
/// messages, then reads everything. It tells how many `counted` it has read.
pub(in super::super) fn slow_app(
    count: usize,
    busy: Duration,
    counted: u32,
) -> (Vec<usize>, Arc<AtomicUsize>, Sender<()>) {
    let read = Arc::new(AtomicUsize::new(0));
    let (made, windows) = channel();
    let (stop, stopped) = channel::<()>();
    std::thread::spawn({
        let read = Arc::clone(&read);
        move || {
            for _ in 0..count {
                let hwnd = own_window_in(null_mut());
                drop_marks(hwnd);
                made.send(hwnd as usize).unwrap();
            }
            drop(made);
            let start = Instant::now();
            while stopped.try_recv() == Err(TryRecvError::Empty) {
                if start.elapsed() < busy {
                    answer_sent();
                } else if read_next() == Some(counted) {
                    read.fetch_add(1, Ordering::SeqCst);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    });
    (windows.iter().collect(), read, stop)
}

#[test]
fn a_takeover_while_the_app_has_yet_to_read_the_press_ends_it_without_a_click() {
    let (windows, cancels, _stop) = slow_app(1, Duration::from_millis(900), WM_CANCELMODE);
    let (window, button) = (windows[0], MouseButton::Left);
    let gesture = Gesture::new(window as u64);
    gesture.begin().unwrap();
    show(window as HWND);
    let state = HeldState::of(window as HWND, button, || Ok(())).unwrap();
    assert!(state.keep());
    post(window as HWND, WM_LBUTTONDOWN, 1, 0).unwrap();
    let whose = owners(window as HWND, window as HWND);
    let hold = (Hold::Client { window, button }, whose);
    gesture.hold(&Began::default(), hold, Some(state)).unwrap();
    let start = Instant::now();
    let gate = |_| {
        (start.elapsed() < CATCH_UP / 2)
            .then_some(())
            .ok_or_else(|| WindowError::Refused("taken over".into()))
    };
    let began = Began::default();
    let released = release(
        &began,
        window as u64,
        gesture,
        (5, 5),
        button,
        &gate,
        &|| Ok(()),
    );
    assert!(matches!(released, Err(WindowError::Refused(_))));
    assert!(began.get(), "the app got the end of the press");
    assert_eq!(cancels.load(Ordering::SeqCst), 1);
}

#[test]
fn two_releases_on_one_thread_do_not_confirm_each_other() {
    let (windows, read, _stop) = slow_app(2, Duration::from_millis(900), WM_LBUTTONUP);
    std::thread::scope(|scope| {
        for (nth, &window) in windows.iter().enumerate() {
            let read = &read;
            scope.spawn(move || {
                if nth > 0 {
                    std::thread::sleep(Duration::from_millis(150));
                }
                let button = MouseButton::Left;
                holding(window as HWND, Hold::Client { window, button }).cancel(&Began::default());
                assert!(read.load(Ordering::SeqCst) > nth);
            });
        }
    });
}

#[test]
fn a_window_command_and_a_thumb_are_up_only_when_a_busy_app_has_read_them() {
    for (counted, thumb) in [(WM_SYSCOMMAND, false), (WM_VSCROLL, true)] {
        let (windows, read, _stop) = slow_app(1, Duration::from_millis(900), counted);
        let window = windows[0];
        let hwnd = window as HWND;
        let hold = if thumb {
            Hold::Thumb {
                window: hwnd as usize,
                vertical: true,
                track: Track {
                    length: 100,
                    arrow: 10,
                    thumb_start: 20,
                    thumb_end: 40,
                },
                at: 0,
                start: 0,
                range: (0, 100),
            }
        } else {
            Hold::Command {
                window,
                part: Part::Minimize,
                pressed: Part::Minimize,
                over: window,
                at: (0, 0),
            }
        };
        let (raw, began) = (window as u64, Began::default());
        let end = ((0, 0), MouseButton::Left, true);
        let held = Some((hold, owners(hwnd, hwnd)));
        let_up(&began, (raw, Gesture::new(raw)), held, end, &|_| Ok(())).unwrap();
        assert!(began.get());
        assert_eq!(read.load(Ordering::SeqCst), 1 + usize::from(thumb));
    }
}

#[test]
fn a_title_bar_that_was_not_dragged_leaves_its_window_where_the_app_put_it() {
    let (windows, _read, _stop) = slow_app(1, Duration::ZERO, WM_NULL);
    let window = windows[0];
    let (hwnd, raw, gate) = (window as HWND, window as u64, |_| Ok(()));
    // SAFETY: only shows and moves the window of this test.
    let put = |x| unsafe {
        MoveWindow(hwnd, x, 300, 200, 200, 0);
        bounds_of(hwnd).unwrap()
    };
    let from = put(100);
    // SAFETY: as above.
    unsafe { ShowWindow(hwnd, SW_SHOWNOACTIVATE) };
    let at = (150, 310);
    for (path, stays) in [(vec![at], true), (vec![(180, 310), at], false)] {
        put(100);
        let display = display_of(hwnd).unwrap();
        let gesture = holding(
            hwnd,
            Hold::Frame {
                window,
                edges: Edges::ALL,
                from,
                display,
                area: display,
                least: (0, 0),
                at,
                moved: false,
            },
        );
        for (nth, to) in path.into_iter().enumerate() {
            if nth == 0 && stays {
                put(140);
            }
            move_to(&Began::default(), raw, Some(gesture), to, &gate).unwrap();
        }
        release(
            &Began::default(),
            raw,
            gesture,
            at,
            MouseButton::Left,
            &gate,
            &|| Ok(()),
        )
        .unwrap();
        let x = if stays { 140 } else { 100 };
        assert_eq!(bounds_of(hwnd).unwrap().x, x);
    }
}

#[test]
fn a_release_that_still_waits_for_its_turn_moves_nothing_once_the_press_is_cancelled() {
    let (windows, _read, _stop) = slow_app(1, Duration::ZERO, WM_NULL);
    let (window, hwnd, raw) = (windows[0], windows[0] as HWND, windows[0] as u64);
    // SAFETY: only moves and shows the window of this test.
    unsafe {
        MoveWindow(hwnd, 100, 300, 200, 200, 0);
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    let from = bounds_of(hwnd).unwrap();
    let display = display_of(hwnd).unwrap();
    let hold = Hold::Frame {
        window,
        edges: Edges::ALL,
        from,
        display,
        area: display,
        least: (0, 0),
        at: (150, 310),
        moved: true,
    };
    let gesture = holding(hwnd, hold);
    let (go, until) = channel::<()>();
    let earlier = move || {
        until.recv().ok();
        Ok(())
    };
    move_in_order(raw, Duration::ZERO, earlier).unwrap();
    let began = Began::default();
    std::thread::scope(|scope| {
        let released = scope.spawn(|| {
            let end = ((180, 310), MouseButton::Left, false);
            let of = (raw, gesture);
            gesture.end(&began, |held| let_up(&began, of, held, end, &|_| Ok(())))
        });
        // The release has taken the press, so the Takeover finds nothing to let go of.
        while gesture.held().is_some() {
            std::thread::yield_now();
        }
        cancel_press(raw, gesture.press);
        drop(go);
        assert!(released.join().unwrap().is_err());
    });
    assert!(!began.get());
    wait_for_moves(hwnd, ROOM);
    assert_eq!(bounds_of(hwnd).unwrap(), from);
}

#[test]
fn a_move_whose_press_ends_while_it_is_checked_posts_nothing() {
    let (windows, moves, _stop) = slow_app(1, Duration::ZERO, WM_MOUSEMOVE);
    let (window, button) = (windows[0], MouseButton::Left);
    let gesture = holding(window as HWND, Hold::Client { window, button });
    let asked = AtomicBool::new(false);
    let gate = |_| {
        asked.store(true, Ordering::SeqCst);
        gesture.cancel(&Began::default());
        Ok(())
    };
    let began = Began::default();
    let moved = move_to(&began, window as u64, Some(gesture), (5, 5), &gate);
    assert!(asked.load(Ordering::SeqCst));
    assert!(matches!(moved, Err(WindowError::MovedAway(_))));
    assert!(!began.get());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(moves.load(Ordering::SeqCst), 0);
}

#[test]
fn a_wheel_step_whose_press_ends_first_does_not_claim_its_button() {
    let (windows, steps, _stop) = slow_app(1, Duration::ZERO, WM_MOUSEWHEEL);
    let (window, button) = (windows[0], MouseButton::Left);
    let gesture = holding(window as HWND, Hold::Client { window, button });
    let wheel = [(WM_MOUSEWHEEL, 0)];
    let [on_time, too_late] = [Began::default(), Began::default()];
    post_wheel(
        &on_time,
        window as HWND,
        &wheel,
        0,
        Some(gesture),
        || Ok(()),
    )
    .unwrap();
    assert!(on_time.get());
    gesture.cancel(&Began::default());
    let late = post_wheel(&too_late, window as HWND, &wheel, 0, Some(gesture), || {
        Ok(())
    });
    assert!(matches!(late, Err(WindowError::MovedAway(_))));
    assert!(!too_late.get());
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(steps.load(Ordering::SeqCst), 1);
}

#[test]
fn a_cancelled_scroll_bar_press_is_over_only_when_a_busy_app_has_read_it() {
    let (windows, read, _stop) = slow_app(1, Duration::from_millis(900), WM_VSCROLL);
    let (window, hwnd) = (windows[0], windows[0] as HWND);
    let began = Began::default();
    press_part(&began, Owner::of(hwnd).unwrap(), true, SB_LINEDOWN).unwrap();
    assert!(began.get());
    holding(hwnd, Hold::Done { window }).cancel(&Began::default());
    assert_eq!(read.load(Ordering::SeqCst), 2);
}

#[test]
fn a_release_waits_no_longer_than_its_limit() {
    let (windows, read, _stop) = slow_app(12, ROOM * 3, WM_LBUTTONUP);
    let start = Instant::now();
    let (window, button) = (windows[0], MouseButton::Left);
    holding(window as HWND, Hold::Client { window, button }).cancel(&Began::default());
    let took = start.elapsed();
    assert!(took >= ROOM && took < ROOM + ROOM / 4, "{took:?}");
    assert_eq!(read.load(Ordering::SeqCst), 0);
}

#[test]
fn the_window_that_got_the_number_of_a_scrolled_one_does_not_get_the_end_of_the_scroll() {
    let hwnd = own_window();
    let on = Owner::of(hwnd).unwrap();
    while post(hwnd, WM_NULL, 0, 0).is_ok() {}
    // Only the start of the scroll fits.
    assert_eq!(read_next(), Some(WM_NULL));
    let began = Began::default();
    let starts = began.clone();
    let press = std::thread::spawn(move || press_part(&starts, on, true, SB_LINEDOWN));
    while !began.get() {
        std::thread::yield_now();
    }
    let _other = Replaced::new(hwnd);
    // There is no room before the press gives up on the end.
    press.join().unwrap().unwrap();
    let seen: Vec<_> = std::iter::from_fn(read_next)
        .filter(|read| *read != WM_NULL)
        .collect();
    assert_eq!(seen, [WM_VSCROLL]);
    // Nor does it get a press that was meant for the first one.
    let late = press_part(&Began::default(), on, true, SB_LINEDOWN);
    assert!(matches!(late, Err(WindowError::MovedAway(_))));
    assert_eq!(read_next(), None);
}

fn drop_marks(hwnd: HWND) {
    let unmarked = unmarked as *const () as isize;
    // SAFETY: the window belongs to this thread, and the procedure has the right signature.
    unsafe { SetWindowLongPtrW(hwnd, GWLP_WNDPROC, unmarked) };
}

/// Keeps no icon, so the window takes no marks.
unsafe extern "system" fn unmarked(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if matches!(message, WM_GETICON | WM_SETICON) {
        return 0;
    }
    // SAFETY: passes on what Windows gave this window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

#[test]
fn a_cancelled_thumb_drag_ends_its_scroll() {
    let hwnd = own_window();
    while post(hwnd, WM_NULL, 0, 0).is_ok() {}
    let thumb = Hold::Thumb {
        window: hwnd as usize,
        vertical: true,
        track: Track {
            length: 100,
            arrow: 10,
            thumb_start: 20,
            thumb_end: 40,
        },
        at: 0,
        start: 0,
        range: (0, 100),
    };
    let gesture = holding(hwnd, thumb);
    let cancel = std::thread::spawn(move || gesture.cancel(&Began::default()));
    std::thread::sleep(ACT_TIMEOUT);
    let seen = read_until(hwnd, (WM_VSCROLL, 8));
    assert_eq!(seen, [(WM_VSCROLL, 8)]);
    cancel.join().unwrap();
}

#[test]
fn a_press_on_an_arrow_ends_its_scroll_when_only_the_start_fits() {
    let hwnd = own_window();
    while post(hwnd, WM_NULL, 0, 0).is_ok() {}
    // SAFETY: `msg` is valid writable memory, and the window is this thread's.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&raw mut msg, hwnd, 0, 0, PM_REMOVE);
    }
    let on = Owner::of(hwnd).unwrap();
    let press = std::thread::spawn(move || press_part(&Began::default(), on, true, SB_LINEDOWN));
    std::thread::sleep(ACT_TIMEOUT);
    let seen = read_until(hwnd, (WM_VSCROLL, 8));
    assert_eq!(seen, [(WM_VSCROLL, 1), (WM_VSCROLL, 8)]);
    press.join().unwrap().unwrap();
}
