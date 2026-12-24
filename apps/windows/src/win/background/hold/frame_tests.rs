//! A frame move that its caller allowed, before the thread that makes it gets to run.
use super::super::attach::tests::with_front;
use super::super::frame::{bounds_of, display_of};
use super::super::owner::tests::Replaced;
use super::super::win_impl::{move_to, release};
use super::tests::{holding, slow_app};
use super::*;
use crate::win::windows::{pause_next, stop_moves};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GWL_STYLE, HWND_MESSAGE, MoveWindow, SW_SHOWNOACTIVATE, SetParent, SetWindowLongW, ShowWindow,
    WM_NULL, WS_CHILD, WS_VISIBLE,
};

const AT: (i32, i32) = (150, 310);
const TO: (i32, i32) = (180, 310);

/// Run `drag` for the frame of a window, or of one inside it, and `meanwhile` once the move is
/// allowed. Whether the move began, and whether the frame went anywhere after that.
fn drags<T>(
    inside: bool,
    drag: impl Fn(&Began, u64, Gesture) -> Result<(), WindowError> + Sync,
    meanwhile: impl FnOnce(HWND, HWND, Gesture) -> T,
) -> (Result<(), WindowError>, bool, bool) {
    let (windows, _read, _stop) = slow_app(2, Duration::ZERO, WM_NULL);
    let [top, child] = [windows[0], windows[1]].map(|window| window as HWND);
    let frame = if inside { child } else { top };
    // SAFETY: only moves and shows the windows of this test.
    unsafe {
        MoveWindow(top, 100, 300, 200, 200, 0);
        SetWindowLongW(child, GWL_STYLE, (WS_CHILD | WS_VISIBLE).cast_signed());
        SetParent(child, top);
        MoveWindow(child, 0, 0, 100, 100, 0);
        ShowWindow(top, SW_SHOWNOACTIVATE);
    }
    let display = display_of(top).unwrap();
    let hold = Hold::Frame {
        window: frame as usize,
        edges: Edges::ALL,
        from: bounds_of(frame).unwrap(),
        display,
        area: display,
        least: (0, 0),
        at: AT,
        moved: true,
    };
    let (raw, gesture) = (top as u64, holding(top, hold));
    let (began, pause) = (Began::default(), pause_next(frame as u64));
    let (result, before) = std::thread::scope(|scope| {
        let dragged = scope.spawn(|| drag(&began, raw, gesture));
        pause.wait();
        assert!(!began.get(), "it was only allowed to start");
        let _meanwhile = meanwhile(top, frame, gesture);
        let before = bounds_of(frame).unwrap();
        drop(pause);
        (dragged.join().unwrap(), before)
    });
    wait_for_moves(frame, ROOM);
    let moved = bounds_of(frame).unwrap() != before;
    gesture.cancel(&Began::default());
    (result, began.get(), moved)
}

type Drag = fn(&Began, u64, Gesture) -> Result<(), WindowError>;

const DRAGS: [(&str, Drag); 2] = [
    ("move", |began, raw, gesture| {
        move_to(began, raw, Some(gesture), TO, &|_| Ok(()))
    }),
    ("release", |began, raw, gesture| {
        let left = MouseButton::Left;
        release(began, raw, gesture, TO, left, &|_| Ok(()), &|| Ok(()))
    }),
];

fn never_starts<T>(name: &str, inside: bool, meanwhile: fn(HWND, HWND, Gesture) -> T) {
    for (how, drag) in DRAGS {
        let (result, began, moved) = drags(inside, drag, meanwhile);
        assert!(result.is_err(), "{how}, {name}");
        assert!(!began && !moved, "{how}, {name}: {began} {moved}");
    }
}

#[test]
fn an_allowed_move_goes_through_when_nothing_happens_meanwhile() {
    with_front(|| {
        for ((how, drag), inside) in DRAGS.into_iter().zip([true, false]) {
            let (result, began, moved) = drags(inside, drag, |_, _, _| ());
            assert!(result.is_ok() && began && moved, "{how}: {result:?}");
        }
    });
}

#[test]
fn an_allowed_move_never_starts_after_a_takeover_or_a_cancellation() {
    with_front(|| {
        never_starts("taken over", false, |top, _, _| stop_moves(top as u64));
        never_starts("cancelled", false, |top, _, gesture| {
            // Letting go waits for the move, which is still held up here.
            let (raw, held) = (top as u64, gesture.held().is_some());
            let cancels = std::thread::spawn(move || cancel_press(raw, gesture.press));
            if held {
                while gesture.held().is_some() {
                    std::thread::yield_now();
                }
            } else {
                cancels.join().unwrap();
            }
        });
    });
}

#[test]
fn an_allowed_move_does_not_reach_a_window_that_got_the_number() {
    with_front(|| {
        for inside in [true, false] {
            never_starts("the frame is another", inside, |_, frame, _| {
                Replaced::new(frame)
            });
        }
        never_starts("its window is another", true, |top, _, _| {
            Replaced::new(top)
        });
        never_starts("it left its window", true, |_, frame, _| {
            // SAFETY: only moves a window of this test, whose app answers.
            unsafe { SetParent(frame, HWND_MESSAGE) };
        });
    });
}
