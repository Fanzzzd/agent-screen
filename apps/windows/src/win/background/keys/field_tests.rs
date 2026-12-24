//! Keys and text for one of two fields of an app whose focus moves meanwhile.
use super::super::Press;
use super::super::attach::tests::{front_window, with_front};
use super::super::held_in::held_in;
use super::super::hold::{
    Gesture, Hold,
    tests::{holding, own_window_in, read_next},
};
use super::super::key_state_tests::in_some_try;
use super::super::win_impl::{FRESH, click_control, move_to, scroll};
use super::*;
use crate::win::windows::{MouseButton, pack_point_lparam};
use parking_lot::Mutex;
use std::cell::Cell;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GA_PARENT, GWL_STYLE, GWLP_HWNDPARENT,
    GWLP_WNDPROC, HTCLOSE, HWND_MESSAGE, ICON_BIG, InSendMessage, IsWindowVisible, MSG, MoveWindow,
    PM_NOREMOVE, PM_REMOVE, PeekMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SendMessageW, SetParent,
    SetWindowLongPtrW, SetWindowLongW, ShowWindow, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_NCHITTEST, WM_SETFOCUS, WM_SETICON, WM_SYSCOMMAND, WS_CHILD, WS_POPUP, WS_VISIBLE,
    WindowFromPoint,
};

type Fields = [HWND; 2];

const AT: (i32, i32) = (500, 300);
/// A point in the first field.
const IN_FIRST: (i32, i32) = (AT.0 + 10, AT.1 + 10);
/// Static controls let the pointer through without it.
const SS_NOTIFY: u32 = 0x100;

/// What came of the input, and how often the app was asked and got a key or character.
#[derive(Debug)]
struct Outcome {
    sent: Result<(), WindowError>,
    gates: usize,
    arrived: usize,
    /// How much of it arrived after the first field was disabled or left the window.
    late: usize,
}

/// Input for the first of two fields of an app, which runs `asked` when the gate is asked for
/// the time it tells, and `read` to read one message. The app has a thread of its own, since a
/// thread that got the front from a window of another test would keep it for the next try.
fn input_to_fields(
    input: impl FnOnce(u64, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
    asked: impl Fn(Fields, usize) + Send,
    read: impl Fn(Fields) -> Option<u32> + Send,
) -> Outcome {
    input_to_app(input, |_| (), asked, read)
}

/// The same for an app that first runs `starts`.
fn input_to_app(
    input: impl FnOnce(u64, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
    starts: impl Fn(Fields) + Send,
    asked: impl Fn(Fields, usize) + Send,
    read: impl Fn(Fields) -> Option<u32> + Send,
) -> Outcome {
    let mut outcome = None;
    with_front(|| {
        outcome = Some(std::thread::scope(|scope| {
            scope
                .spawn(|| run_app(input, starts, asked, read))
                .join()
                .unwrap()
        }));
    });
    outcome.unwrap()
}

/// What the field names the part of it at `IN_FIRST`, and what it is in.
fn place_of(field: HWND) -> (LRESULT, HWND) {
    // SAFETY: the window belongs to this thread.
    let part = unsafe {
        SendMessageW(
            field,
            WM_NCHITTEST,
            0,
            pack_point_lparam(IN_FIRST.0, IN_FIRST.1),
        )
    };
    // SAFETY: as above.
    (part, unsafe { GetAncestor(field, GA_PARENT) })
}

/// Whether the field still takes input at `IN_FIRST`, and as the same part of the same control.
fn takes_input(field: HWND, place: (LRESULT, HWND)) -> bool {
    let (x, y) = IN_FIRST;
    // SAFETY: reads the state and place of window handles.
    let there = unsafe { IsWindowEnabled(field) != 0 && WindowFromPoint(POINT { x, y }) == field };
    there && place_of(field) == place
}

type Procedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// The field draws a close button.
unsafe extern "system" fn close_button(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return isize::try_from(HTCLOSE).unwrap_or(0);
    }
    // SAFETY: passes on what Windows sent.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn run_app(
    input: impl FnOnce(u64, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
    starts: impl Fn(Fields),
    asked: impl Fn(Fields, usize),
    read: impl Fn(Fields) -> Option<u32>,
) -> Outcome {
    let top = front_window();
    let fields = [front_window(), front_window()];
    // SAFETY: the windows belong to this thread.
    unsafe {
        // Away from the windows of other tests, one field beside the other.
        MoveWindow(top, AT.0, AT.1, 50, 50, 0);
        for (x, field) in [0, 25].into_iter().zip(fields) {
            SetWindowLongW(field, GWL_STYLE, (WS_CHILD | SS_NOTIFY).cast_signed());
            SetParent(field, top);
            MoveWindow(field, x, 0, 25, 50, 0);
            ShowWindow(field, SW_SHOWNOACTIVATE);
        }
        ShowWindow(top, SW_SHOWNOACTIVATE);
        SetFocus(fields[0]);
    }
    starts(fields);
    let part = place_of(fields[0]);
    let (raw, (ask, asks), (answer, answered)) = (top as u64, channel(), channel());
    let sending = std::thread::spawn(move || {
        let gate = |_| {
            ask.send(()).unwrap();
            answered.recv_timeout(ACT_TIMEOUT).unwrap();
            Ok(())
        };
        input(raw, &gate)
    });
    let (mut gates, mut arrived, mut changed_at) = (0, 0, None);
    let is_input = |message| {
        let pointer = [WM_MOUSEMOVE, WM_LBUTTONDOWN, WM_MOUSEWHEEL, WM_SYSCOMMAND];
        matches!(message, Some(WM_CHAR | WM_KEYDOWN))
            || message.is_some_and(|m| pointer.contains(&m))
    };
    while !sending.is_finished() {
        if asks.try_recv().is_ok() {
            gates += 1;
            asked(fields, gates);
            if !takes_input(fields[0], part) {
                changed_at.get_or_insert(arrived);
            }
            answer.send(()).unwrap();
        }
        arrived += usize::from(is_input(read(fields)));
        std::thread::sleep(Duration::from_millis(1));
    }
    let sent = sending.join().unwrap();
    while let Some(message) = read_next() {
        arrived += usize::from(is_input(Some(message)));
    }
    // SAFETY: as above.
    unsafe { DestroyWindow(top) };
    Outcome {
        sent,
        gates,
        arrived,
        late: changed_at.map_or(0, |before| arrived - before),
    }
}

/// The thread may lose its focus to the windows of other tests, so a try may go wrong.
fn right(outcome: &Outcome, is: impl Fn(&Outcome) -> bool) -> Result<(), String> {
    if is(outcome) {
        return Ok(());
    }
    Err(format!("{outcome:?}"))
}

const fn moved(outcome: &Outcome) -> bool {
    matches!(outcome.sent, Err(WindowError::FocusMoved(_)))
}

fn type_ab(raw: u64, gate: Gate<'_>) -> Result<(), WindowError> {
    post_text(&Began::default(), raw, "ab", gate)
}

/// Give the second field the focus.
fn pass_on([_, next]: Fields) {
    // SAFETY: the window belongs to this thread.
    unsafe { SetFocus(next) };
}

/// Neither window of the thread that could take a mark does so any more.
fn drop_marks([field, _]: Fields) {
    // SAFETY: both windows belong to this thread, which gives them icons of its own.
    unsafe {
        for hwnd in [field, ImmGetDefaultIMEWnd(field)] {
            SendMessageW(hwnd, WM_SETICON, ICON_BIG as usize, 1);
        }
    }
}

#[test]
fn text_does_not_follow_the_focus_before_its_first_character() {
    // The gate is asked before the app's queue, and again right before the character.
    for moves_at in [1, 2] {
        in_some_try(|| {
            let asked = |fields, nth| {
                if nth == moves_at {
                    pass_on(fields);
                }
            };
            let outcome = input_to_fields(type_ab, asked, |_| read_next());
            right(&outcome, |o| moved(o) && o.arrived == 0)
        });
    }
}

#[test]
fn text_does_not_follow_the_focus_of_an_app_that_may_not_have_read_it() {
    in_some_try(|| {
        let asked = |fields, nth| {
            if nth == 2 {
                drop_marks(fields);
            }
        };
        let read = |fields| {
            let message = read_next();
            if message == Some(WM_CHAR) {
                pass_on(fields);
            }
            message
        };
        let outcome = input_to_fields(type_ab, asked, read);
        right(&outcome, |o| moved(o) && o.arrived == 1)
    });
}

#[test]
fn both_halves_of_a_character_go_to_one_field() {
    in_some_try(|| {
        let got = Mutex::new(Vec::new());
        let read = |fields: Fields| {
            // SAFETY: `msg` is valid writable memory, and the messages go to this thread.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                if PeekMessageW(&raw mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
                    return None;
                }
                if msg.message == WM_CHAR {
                    // The field passes the focus on after each message it gets.
                    pass_on(fields);
                    got.lock().push((msg.hwnd == fields[0], msg.wParam));
                }
                DispatchMessageW(&raw const msg);
                Some(msg.message)
            }
        };
        let input = |raw, gate: Gate<'_>| post_text(&Began::default(), raw, "\u{1F600}b", gate);
        let outcome = input_to_fields(input, |_, _| (), read);
        let expected = [(true, 0xD83D), (true, 0xDE00), (false, 0x62)];
        let got = got.into_inner();
        right(&outcome, |o| o.sent.is_ok() && got == expected).map_err(|o| format!("{o} {got:?}"))
    });
}

#[test]
fn text_stops_when_its_field_goes_before_reading_it() {
    // Also when it goes with the last character.
    for text in ["ab", "a"] {
        in_some_try(|| {
            let input = move |raw, gate: Gate<'_>| post_text(&Began::default(), raw, text, gate);
            let read = |fields: Fields| {
                // SAFETY: `msg` is valid writable memory, and the windows belong to this thread.
                unsafe {
                    let mut msg: MSG = std::mem::zeroed();
                    let field = fields[0];
                    if PeekMessageW(&raw mut msg, field, WM_CHAR, WM_CHAR, PM_NOREMOVE) != 0 {
                        pass_on(fields);
                        DestroyWindow(field);
                        return None;
                    }
                }
                read_next()
            };
            let outcome = input_to_fields(input, |_, _| (), read);
            right(&outcome, |o| moved(o) && o.arrived == 0)
        });
    }
}

#[test]
fn a_key_does_not_go_to_a_field_that_lost_the_focus() {
    const LAST: usize = 8;
    let key = |raw, gate: Gate<'_>| {
        let chord = KeyChord {
            modifiers: Vec::new(),
            key: 0x41,
        };
        post_key_chord(&Began::default(), raw, &chord, gate)
    };
    // The focus moves at each time the gate is asked. The last round has none left, so the key
    // arrives.
    for moves_at in 1..=LAST {
        in_some_try(|| {
            let asked = |fields, nth| {
                if nth == moves_at {
                    pass_on(fields);
                }
            };
            let outcome = input_to_fields(key, asked, |_| read_next());
            right(&outcome, |o| {
                if o.gates < moves_at {
                    return o.sent.is_ok() && o.arrived == 1;
                }
                moves_at < LAST && moved(o) && o.arrived == 0
            })
        });
    }
}

#[test]
fn a_shortcut_goes_no_further_in_an_app_that_may_not_have_read_it() {
    let shortcut = |raw, gate: Gate<'_>| {
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x5A,
        };
        post_key_chord(&Began::default(), raw, &chord, gate)
    };
    in_some_try(|| {
        // Whether the app takes marks is asked right after the first gate.
        let asked = |fields, nth| {
            if nth == 2 {
                drop_marks(fields);
            }
        };
        let outcome = input_to_fields(shortcut, asked, |_| read_next());
        right(&outcome, |o| {
            matches!(o.sent, Err(WindowError::Unresponsive(_))) && o.arrived == 1
        })
    });
}

/// What an app does to its field.
type Change = fn(HWND);
type Input = fn(u64, Gate<'_>) -> Result<(), WindowError>;

/// Let `change` happen to the first field at each call of the gate in turn. Nothing may reach
/// the app after it.
fn nothing_arrives_after(name: &str, input: Input, starts: fn(Fields), change: Change) {
    let mut changes_at = 1;
    let over = Cell::new(false);
    while !over.get() {
        assert!(changes_at < 20, "{name}");
        in_some_try(|| {
            let asked = |[field, _]: Fields, nth| {
                if nth == changes_at {
                    change(field);
                }
            };
            let outcome = input_to_app(input, starts, asked, |_| read_next());
            right(&outcome, |o| {
                if o.gates < changes_at {
                    return o.sent.is_ok() && o.arrived > 0;
                }
                o.late == 0 && (o.sent.is_err() || o.arrived > 0)
            })
            .map_err(|o| format!("{name}, gate {changes_at}: {o}"))?;
            over.set(outcome.gates < changes_at);
            Ok(())
        });
        changes_at += 1;
    }
}

/// Changes to a field that belongs to the calling thread.
fn leaves(field: HWND) {
    // SAFETY: as above.
    unsafe { SetParent(field, HWND_MESSAGE) };
}

fn is_disabled(field: HWND) {
    // SAFETY: as above.
    unsafe { EnableWindow(field, 0) };
}

fn hides(field: HWND) {
    // SAFETY: as above.
    unsafe { ShowWindow(field, SW_HIDE) };
}

fn moves_aside(field: HWND) {
    // SAFETY: as above.
    unsafe { MoveWindow(field, 25, 0, 25, 50, 0) };
}

fn is_covered(_: HWND) {
    let cover = front_window();
    // SAFETY: the new window belongs to this thread.
    unsafe {
        MoveWindow(cover, AT.0, AT.1, 50, 50, 0);
        ShowWindow(cover, SW_SHOWNOACTIVATE);
    }
}

/// The control that shows at `IN_FIRST`.
fn at_point() -> u64 {
    let (x, y) = IN_FIRST;
    // SAFETY: takes any point.
    unsafe { WindowFromPoint(POINT { x, y }) as u64 }
}

fn click_first(raw: u64, gate: Gate<'_>) -> Result<(), WindowError> {
    click_control(raw, (at_point(), false), IN_FIRST, &|_| gate(0).is_ok())
}

fn no_start(_: Fields) {}

fn draws_close_button(fields: Fields) {
    runs(fields, close_button);
}

fn runs([field, _]: Fields, procedure: Procedure) {
    // SAFETY: the window belongs to this thread, and the procedure fits it.
    unsafe { SetWindowLongPtrW(field, GWLP_WNDPROC, procedure as *const () as isize) };
}

#[test]
fn nothing_reaches_a_control_that_stopped_taking_input_while_the_gate_was_asked() {
    let keys: [(&str, Input); 2] = [
        ("text", type_ab),
        ("key", |raw, gate| {
            let chord = KeyChord {
                modifiers: Vec::new(),
                key: 0x41,
            };
            post_key_chord(&Began::default(), raw, &chord, gate)
        }),
    ];
    for (name, input) in keys {
        nothing_arrives_after(name, input, no_start, leaves);
        nothing_arrives_after(name, input, no_start, is_disabled);
    }
    nothing_arrives_after("click", click_first, no_start, is_disabled);
}

#[test]
fn nothing_reaches_a_control_that_left_the_point_while_the_gate_was_asked() {
    // The wheel and the pointer also pass over a control that is disabled.
    let pointer: [(&str, Input); 3] = [
        ("click", click_first),
        ("hover", |raw, gate| {
            move_to(&Began::default(), raw, None, IN_FIRST, gate)
        }),
        ("wheel", |raw, gate| {
            scroll(&Began::default(), raw, IN_FIRST, (0.0, 1.0), None, gate)
        }),
    ];
    for (name, input) in pointer {
        for (how, change) in [
            ("leaves", leaves as Change),
            ("hides", hides),
            ("moves", moves_aside),
        ] {
            nothing_arrives_after(&format!("{name} {how}"), input, no_start, change);
        }
    }
}

#[test]
fn a_window_button_does_nothing_once_the_pointer_is_not_on_it() {
    let changes: [(&str, Change); 4] = [
        ("covered", is_covered),
        ("leaves", leaves),
        ("hides", hides),
        ("moves", moves_aside),
    ];
    for (how, change) in changes {
        nothing_arrives_after(how, click_first, draws_close_button, change);
    }
}

#[test]
fn a_window_button_that_became_something_else_does_nothing() {
    // The first call comes before the press knows what it is on. The fifth is the last before
    // the command, and takes too long for the answer before it to hold.
    for changes_at in 2..=5 {
        in_some_try(|| {
            let asked = |[field, _]: Fields, nth| {
                if nth == changes_at {
                    if nth == 5 {
                        std::thread::sleep(FRESH);
                    }
                    // SAFETY: the window belongs to this thread, and the procedure fits it.
                    unsafe {
                        let plain = DefWindowProcW as *const () as isize;
                        SetWindowLongPtrW(field, GWLP_WNDPROC, plain)
                    };
                }
            };
            let outcome = input_to_app(click_first, draws_close_button, asked, |_| read_next());
            right(&outcome, |o| {
                o.gates >= changes_at && o.sent.is_err() && o.arrived == 0
            })
            .map_err(|o| format!("gate {changes_at}: {o}"))
        });
    }
}

#[test]
fn a_window_button_does_nothing_once_the_user_took_over_during_an_answer() {
    /// How often another thread asked what is under the pointer, and when the user takes over.
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    static TAKEN_AT: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn counts(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: argument-free query.
        if msg == WM_NCHITTEST && unsafe { InSendMessage() } != 0 {
            ASKED.fetch_add(1, Ordering::SeqCst);
        }
        // SAFETY: passes on what Windows sent.
        unsafe { close_button(hwnd, msg, wparam, lparam) }
    }
    let click = |raw, gate: Gate<'_>| {
        click_first(raw, &|app| {
            gate(app)?;
            if ASKED.load(Ordering::SeqCst) >= TAKEN_AT.load(Ordering::SeqCst) {
                return Err(WindowError::Unresponsive(raw));
            }
            Ok(())
        })
    };
    let run = |taken_at| {
        ASKED.store(0, Ordering::SeqCst);
        TAKEN_AT.store(taken_at, Ordering::SeqCst);
        input_to_app(
            click,
            |fields| runs(fields, counts),
            |_, _| (),
            |_| read_next(),
        )
    };
    in_some_try(|| {
        let outcome = run(usize::MAX);
        right(&outcome, |o| o.sent.is_ok() && o.arrived == 1)
    });
    let answers = ASKED.load(Ordering::SeqCst);
    assert!(answers > 1);
    for taken_at in 1..=answers {
        in_some_try(|| {
            right(&run(taken_at), |o| o.sent.is_err() && o.arrived == 0)
                .map_err(|o| format!("answer {taken_at} of {answers}: {o}"))
        });
    }
}

#[test]
fn a_window_button_that_moves_during_its_answer_is_not_pressed() {
    unsafe extern "system" fn moves(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: argument-free query.
        if msg == WM_NCHITTEST && unsafe { InSendMessage() } != 0 {
            // SAFETY: the window belongs to this thread. It still covers the point.
            unsafe { MoveWindow(hwnd, 2, 0, 25, 50, 0) };
        }
        // SAFETY: passes on what Windows sent.
        unsafe { close_button(hwnd, msg, wparam, lparam) }
    }
    in_some_try(|| {
        let outcome = input_to_app(
            click_first,
            |fields| runs(fields, moves),
            |_, _| (),
            |_| read_next(),
        );
        right(&outcome, |o| {
            matches!(o.sent, Err(WindowError::MovedAway(_))) && o.arrived == 0
        })
    });
}

#[test]
fn the_wheel_tells_of_no_button_held_on_a_window_that_left_the_display() {
    /// The buttons that the wheel message said were down.
    static KEYS: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn reads(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_MOUSEWHEEL {
            KEYS.store(wparam & 0xffff, Ordering::SeqCst);
            return 0;
        }
        // SAFETY: passes on what Windows sent. The field takes the pointer.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
    let nothing: Change = |_| ();
    let window_leaves: Change = |control| {
        // SAFETY: the windows belong to this thread.
        unsafe { MoveWindow(GetAncestor(control, GA_ROOT), -30_000, 0, 50, 50, 0) };
    };
    // The held window or only the pressed control in it leaves.
    for (change, stays, drags) in [
        (nothing, true, true),
        (window_leaves, false, true),
        (leaves, false, false),
        (hides, false, false),
    ] {
        in_some_try(|| {
            let outcome = input_to_app(
                move |raw, gate| {
                    let other = front_window();
                    // SAFETY: the window belongs to this thread, below the point.
                    unsafe {
                        MoveWindow(other, AT.0, AT.1 + 100, 50, 50, 0);
                        ShowWindow(other, SW_SHOWNOACTIVATE);
                    }
                    let control = own_window_in(other);
                    // SAFETY: the control belongs to this thread.
                    unsafe {
                        SetWindowLongW(control, GWL_STYLE, WS_CHILD.cast_signed());
                        SetParent(control, other);
                        ShowWindow(control, SW_SHOWNOACTIVATE);
                    }
                    change(control);
                    let (window, button) = (control as usize, MouseButton::Left);
                    let gesture = holding(other, Hold::Client { window, button });
                    let held = Some((other as u64, gesture.press));
                    let sent = scroll(&Began::default(), raw, IN_FIRST, (0.0, 1.0), held, gate);
                    // The core asks whether the window is still on the display.
                    let dragged = move_to(
                        &Began::default(),
                        other as u64,
                        Some(gesture),
                        IN_FIRST,
                        &|_| Ok(()),
                    );
                    let sent = sent.and(match dragged {
                        Ok(()) if !drags => Err(WindowError::Unresponsive(raw)),
                        Err(refused) if drags => Err(refused),
                        _ => Ok(()),
                    });
                    gesture.cancel(&Began::default());
                    // SAFETY: as above.
                    unsafe {
                        DestroyWindow(control);
                        DestroyWindow(other);
                    }
                    sent
                },
                |fields| runs(fields, reads),
                |_, _| (),
                |_| read_next(),
            );
            let said = KEYS.load(Ordering::SeqCst) == 1;
            right(&outcome, |o| {
                o.sent.is_ok() && o.arrived == 1 && said == stays
            })
        });
    }
}

#[test]
fn keys_for_a_dialog_that_hides_while_the_gate_is_asked_do_not_arrive() {
    for hides_at in [1, 2] {
        in_some_try(|| {
            let shows = |[_, dialog]: Fields| {
                // SAFETY: all windows belong to this thread.
                unsafe {
                    let top = GetAncestor(dialog, GA_ROOT);
                    SetParent(dialog, null_mut());
                    SetWindowLongW(dialog, GWL_STYLE, (WS_POPUP | WS_VISIBLE).cast_signed());
                    SetWindowLongPtrW(dialog, GWLP_HWNDPARENT, top as isize);
                    MoveWindow(dialog, AT.0, AT.1 + 100, 50, 50, 0);
                    ShowWindow(dialog, SW_SHOWNOACTIVATE);
                    SetFocus(dialog);
                    EnableWindow(top, 0);
                }
            };
            let asked = |[_, dialog]: Fields, nth| {
                if nth == hides_at {
                    // SAFETY: as above.
                    unsafe { ShowWindow(dialog, SW_HIDE) };
                }
            };
            let outcome = input_to_app(type_ab, shows, asked, |_| read_next());
            right(&outcome, |o| {
                o.gates >= hides_at && o.sent.is_err() && o.arrived == 0
            })
            .map_err(|o| format!("gate {hides_at}: {o}"))
        });
    }
}

/// Put the first field into the second, which covers the point too.
fn nests([field, outer]: Fields) {
    // SAFETY: both windows belong to this thread.
    unsafe {
        MoveWindow(outer, 0, 0, 50, 50, 0);
        SetParent(field, outer);
    }
}

#[test]
fn a_click_for_a_control_does_not_reach_one_that_left_it() {
    let click_outer: Input = |raw, gate| {
        // SAFETY: reads the relation of window handles.
        let outer = unsafe { GetAncestor(at_point() as HWND, GA_PARENT) };
        click_control(raw, (outer as u64, false), IN_FIRST, &|_| gate(0).is_ok())
    };
    // The field stays at the point.
    let parts: Change = |field| {
        // SAFETY: the windows belong to this thread.
        unsafe { SetParent(field, GetAncestor(field, GA_ROOT)) };
    };
    nothing_arrives_after("click", click_outer, nests, parts);
}

#[test]
fn a_held_control_that_moves_to_another_window_is_held_there() {
    let [first, second] = [front_window(), front_window()];
    let (button, press) = (MouseButton::Left, Press::next());
    let field = own_window_in(first);
    let gesture = Gesture::of(first as u64, press);
    gesture.begin().unwrap();
    let window = field as usize;
    gesture
        .hold(&Began::default(), Hold::Client { window, button }, None)
        .unwrap();
    for top in [first, second] {
        // SAFETY: the windows belong to this thread.
        unsafe {
            SetWindowLongW(field, GWL_STYLE, WS_CHILD.cast_signed());
            SetParent(field, top);
        }
        assert_eq!(held_in(first as u64, press), Some(top as u64));
    }
    assert_eq!(held_in(first as u64, Press::next()), None);
    // Its release is still on the way.
    gesture
        .end(&Began::default(), |_| {
            assert_eq!(held_in(first as u64, press), Some(second as u64));
            Ok(())
        })
        .unwrap();
    assert_eq!(held_in(first as u64, press), None);
    for hwnd in [first, second] {
        // SAFETY: as above.
        unsafe { DestroyWindow(hwnd) };
    }
}

/// The field closes as soon as it is pressed.
unsafe extern "system" fn closes(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if msg == WM_LBUTTONDOWN {
        hides(hwnd);
    }
    // SAFETY: passes on what Windows sent.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

#[test]
fn a_click_that_closes_its_control_has_arrived() {
    in_some_try(|| {
        let starts = |fields| runs(fields, closes);
        let outcome = input_to_app(click_first, starts, |_, _| {}, |_| read_next());
        right(&outcome, |o| o.sent.is_ok() && o.arrived > 0)
    });
}

mod began_tests;
mod text_tests;
