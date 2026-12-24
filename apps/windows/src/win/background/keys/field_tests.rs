//! Keys and text for one of two fields of an app whose focus moves meanwhile.
use super::super::Press;
use super::super::attach::tests::{front_window, with_front};
use super::super::frame::bounds_of;
use super::super::held_in::held_in;
use super::super::hold::{
    Gesture, Hold,
    tests::{holding, own_window_in, read_next},
};
use super::super::key_state_tests::in_some_try;
use super::super::reach::{window_at, window_over};
use super::super::win_impl::{FRESH, click_control, move_to, scroll};
use super::*;
use crate::win::windows::{MouseButton, pack_point_lparam, read_class_name};
use cover::{is_covered, uncover};
use parking_lot::Mutex;
use std::cell::Cell;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicUsize, Ordering};
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::UI::Input::Ime::ImmGetDefaultIMEWnd;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GA_PARENT, GWL_STYLE,
    GWLP_HWNDPARENT, GWLP_WNDPROC, HTCLOSE, HWND_MESSAGE, HWND_TOPMOST, ICON_BIG, InSendMessage,
    IsWindowVisible, MSG, MoveWindow, PM_NOREMOVE, PM_REMOVE, PeekMessageW, SW_HIDE,
    SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SendMessageW,
    SetParent, SetWindowLongPtrW, SetWindowLongW, SetWindowPos, ShowWindow, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_SETFOCUS,
    WM_SETICON, WM_SYSCOMMAND, WS_CHILD, WS_POPUP, WS_VISIBLE, WindowFromPoint,
};

type Fields = [HWND; 2];

/// The window of the app, and its first field, which the input is for. A test must not look for
/// the field at its point: Windows keeps some windows above every other one, and a CI runner may
/// show such a window there.
#[derive(Clone, Copy)]
struct To {
    raw: u64,
    field: u64,
}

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
    /// What the desktop showed at first, to tell why a test failed.
    #[expect(dead_code, reason = "read in the messages of failed tests")]
    scene: String,
}

/// Input for the first of two fields of an app, which runs `asked` when the gate is asked for
/// the time it tells, and `read` to read one message. The app has a thread of its own, since a
/// thread that got the front from a window of another test would keep it for the next try.
fn input_to_fields(
    input: impl FnOnce(To, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
    asked: impl Fn(Fields, usize) + Send,
    read: impl Fn(Fields) -> Option<u32> + Send,
) -> Outcome {
    input_to_app(input, |_| (), asked, read)
}

/// The same for an app that first runs `starts`.
fn input_to_app(
    input: impl FnOnce(To, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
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

/// How the field takes the pointer at `IN_FIRST`: the part it names there, what it is in, and the
/// top-level window over it.
#[derive(Clone, Copy)]
struct Place {
    part: LRESULT,
    parent: HWND,
    over: HWND,
}

impl Place {
    fn of(field: HWND) -> Self {
        let at = pack_point_lparam(IN_FIRST.0, IN_FIRST.1);
        // SAFETY: the window belongs to this thread.
        unsafe {
            Self {
                part: SendMessageW(field, WM_NCHITTEST, 0, at),
                parent: GetAncestor(field, GA_PARENT),
                over: window_over(IN_FIRST),
            }
        }
    }

    /// Whether the field still takes input there, as the same part of the same control, and
    /// nothing has come over it.
    fn still(self, top: HWND, field: HWND) -> bool {
        // SAFETY: reads the state of window handles.
        let shows = unsafe { IsWindowVisible(field) != 0 && IsWindowEnabled(field) != 0 };
        let now = Self::of(field);
        shows
            && window_at(top, IN_FIRST.0, IN_FIRST.1) == field
            && (now.part, now.parent) == (self.part, self.parent)
            && (now.over == self.over || now.over == top)
    }
}

type Procedure = unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT;

/// A control of the calling thread that takes the pointer, inside `parent` or on the desktop.
fn control(style: u32, parent: HWND, (x, y): (i32, i32), (width, height): (i32, i32)) -> HWND {
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    let style = style | SS_NOTIFY;
    // SAFETY: the class name is nul-terminated and outlives the call.
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class.as_ptr(),
            null(),
            style,
            x,
            y,
            width,
            height,
            parent,
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!hwnd.is_null());
    hwnd
}

/// A hidden window at `AT`.
fn window_there() -> HWND {
    control(WS_POPUP, null_mut(), AT, (50, 50))
}

/// Show a window of the calling thread over whatever else the desktop shows there, as a console
/// window may.
fn over_all(hwnd: HWND) {
    let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW;
    // SAFETY: shows the window of a test.
    unsafe { SetWindowPos(hwnd, HWND_TOPMOST, 0, 0, 0, 0, flags) };
}

/// What the desktop shows at `IN_FIRST`, and where the test has its windows.
fn scene(windows: &[(&str, HWND)]) -> String {
    // SAFETY: takes any point.
    let at_point = unsafe {
        WindowFromPoint(POINT {
            x: IN_FIRST.0,
            y: IN_FIRST.1,
        })
    };
    let tell = |(name, hwnd): &(&str, HWND)| {
        let (class, process) = (read_class_name(*hwnd), process_of(*hwnd));
        format!(
            "{name}: {hwnd:?} {class} of {process} at {:?}",
            bounds_of(*hwnd)
        )
    };
    let all = [
        ("at the point", at_point),
        ("over it", window_over(IN_FIRST)),
    ];
    let all: Vec<_> = all.iter().chain(windows).map(tell).collect();
    all.join("; ")
}

fn run_app(
    input: impl FnOnce(To, Gate<'_>) -> Result<(), WindowError> + Send + 'static,
    starts: impl Fn(Fields),
    asked: impl Fn(Fields, usize),
    read: impl Fn(Fields) -> Option<u32>,
) -> Outcome {
    let top = window_there();
    // One field beside the other.
    let field = |x| control(WS_CHILD | WS_VISIBLE, top, (x, 0), (25, 50));
    let fields = [field(0), field(25)];
    over_all(top);
    // SAFETY: the window belongs to this thread.
    unsafe { SetFocus(fields[0]) };
    starts(fields);
    let place = Place::of(fields[0]);
    let scene = scene(&[("top", top), ("field", fields[0])]);
    let to = To {
        raw: top as u64,
        field: fields[0] as u64,
    };
    let ((ask, asks), (answer, answered)) = (channel(), channel());
    let sending = std::thread::spawn(move || {
        let gate = |_| {
            ask.send(()).unwrap();
            answered.recv_timeout(ACT_TIMEOUT).unwrap();
            Ok(())
        };
        input(to, &gate)
    });
    let (mut gates, mut arrived, mut changed_at) = (0, 0, None);
    let is_input = |message| {
        let pointer = [
            WM_MOUSEMOVE,
            WM_LBUTTONDOWN,
            WM_MOUSEWHEEL,
            WM_MOUSEHWHEEL,
            WM_SYSCOMMAND,
        ];
        matches!(message, Some(WM_CHAR | WM_KEYDOWN))
            || message.is_some_and(|m| pointer.contains(&m))
    };
    while !sending.is_finished() {
        if asks.try_recv().is_ok() {
            gates += 1;
            asked(fields, gates);
            if !place.still(top, fields[0]) {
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
    uncover();
    // SAFETY: the window belongs to this thread.
    unsafe { DestroyWindow(top) };
    Outcome {
        sent,
        gates,
        arrived,
        late: changed_at.map_or(0, |before| arrived - before),
        scene,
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

fn type_ab(to: To, gate: Gate<'_>) -> Result<(), WindowError> {
    post_text(&Began::default(), to.raw, "ab", gate)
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
        let input =
            |to: To, gate: Gate<'_>| post_text(&Began::default(), to.raw, "\u{1F600}b", gate);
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
            let input =
                move |to: To, gate: Gate<'_>| post_text(&Began::default(), to.raw, text, gate);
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
    let key = |to: To, gate: Gate<'_>| {
        let chord = KeyChord {
            modifiers: Vec::new(),
            key: 0x41,
        };
        post_key_chord(&Began::default(), to.raw, &chord, gate)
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
    let shortcut = |to: To, gate: Gate<'_>| {
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x5A,
        };
        post_key_chord(&Began::default(), to.raw, &chord, gate)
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
type Input = fn(To, Gate<'_>) -> Result<(), WindowError>;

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

fn click_first(to: To, gate: Gate<'_>) -> Result<(), WindowError> {
    let start = |_| gate(0).is_ok();
    let control = (to.field, false);
    click_control(to.raw, control, IN_FIRST, &start, &Began::default())
}

fn no_start(_: Fields) {}

fn runs([field, _]: Fields, procedure: Procedure) {
    // SAFETY: the window belongs to this thread, and the procedure fits it.
    unsafe { SetWindowLongPtrW(field, GWLP_WNDPROC, procedure as *const () as isize) };
}

#[test]
fn nothing_reaches_a_control_that_stopped_taking_input_while_the_gate_was_asked() {
    let keys: [(&str, Input); 2] = [
        ("text", type_ab),
        ("key", |to, gate| {
            let chord = KeyChord {
                modifiers: Vec::new(),
                key: 0x41,
            };
            post_key_chord(&Began::default(), to.raw, &chord, gate)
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
        ("hover", |to, gate| {
            move_to(&Began::default(), to.raw, None, IN_FIRST, gate)
        }),
        ("wheel", |to, gate| {
            scroll(&Began::default(), to.raw, IN_FIRST, (0.0, 1.0), None, gate)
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
                move |To { raw, .. }, gate| {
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
    let click_outer: Input = |to, gate| {
        // SAFETY: reads the relation of window handles.
        let outer = unsafe { GetAncestor(to.field as HWND, GA_PARENT) };
        let start = |_| gate(0).is_ok();
        let control = (outer as u64, false);
        click_control(to.raw, control, IN_FIRST, &start, &Began::default())
    };
    // The field stays at the point.
    let parts: Change = |field| {
        // SAFETY: the windows belong to this thread.
        unsafe { SetParent(field, GetAncestor(field, GA_ROOT)) };
    };
    nothing_arrives_after("click", click_outer, nests, parts);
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
mod button_tests;
mod cover;
mod held_tests;
mod text_tests;
