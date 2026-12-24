//! Keys and text for the control with keyboard focus, and the focus itself.
use super::attach::{ACT_TIMEOUT, Attached, act_attached, edit_key_state, is_down};
use super::modifiers::{
    Check, MODIFIERS, Modifiers, Said, Sent, Show, VK_CONTROL, VK_LMENU, VK_MENU, VK_RCONTROL,
    VK_RMENU, show_held, while_in_background, with_modifiers, with_side,
};
use super::pace::{Read, let_it_read, marks_its_queue};
use super::parts::{typed, while_ready};
use super::reach::{
    in_front, input_of, leave_user_focus, own_control, process_of, still_beside, still_ready,
    thread_of,
};
use super::win_impl::{ask, live, post_when_room, send};
use super::{Gate, Start, Step};
use crate::win::delivery::Began;
use crate::win::windows::{KeyChord, WindowError, is_extended_vk, key_lparam};
use std::sync::mpsc::{Sender, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    IsWindowEnabled, MapVirtualKeyW, SetActiveWindow, SetFocus,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GA_ROOT, GetAncestor, GetLastActivePopup, IsWindowVisible, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
    WM_NULL, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// How long an app gets to read the keys of one chord.
const READ_LIMIT: Duration = Duration::from_secs(3);
/// How many characters wait until the app has read the one before, so text can follow the
/// focus through short fields.
const PACED: usize = 32;
const MAPVK_VK_TO_VSC_EX: u32 = 4;

/// The window with keyboard focus on the thread of `top`.
fn thread_focus(top: HWND) -> Option<HWND> {
    input_of(thread_of(top))
        .map(|input| input.hwndFocus)
        .filter(|at| !at.is_null())
}

fn focus_in(top: HWND) -> Option<HWND> {
    // SAFETY: reads the relation of window handles.
    thread_focus(top).filter(|at| unsafe { GetAncestor(*at, GA_ROOT) } == top)
}

/// Whether another control than `hwnd` has the focus of the thread. An app that came to the
/// front with its focus has none once the user's window is back there, and `hwnd` still takes
/// the keys, unless it was the control that gave the focus up by hiding.
fn focus_left(top: HWND, hwnd: HWND) -> bool {
    // SAFETY: reads the state of a window handle.
    let hidden = || hwnd != top && unsafe { IsWindowVisible(hwnd) } == 0;
    thread_focus(top).map_or_else(hidden, |at| at != hwnd)
}

/// The control in `top` that keys go to.
fn focused(top: HWND) -> HWND {
    focus_in(top).unwrap_or(top)
}

/// The control in `raw` that keys go to, and the window it is in: `raw` or a dialog of it. A window that never had focus gets it inside its
/// own thread, which leaves the user's foreground window alone.
fn key_target(began: &Began, raw: u64, gate: Gate<'_>) -> Result<(HWND, HWND), WindowError> {
    let mut top = leave_user_focus(raw)?;
    // SAFETY: reads window relations; a dialog disables its owner.
    if unsafe { IsWindowEnabled(top) } == 0 {
        // SAFETY: as above.
        let popup = unsafe { GetLastActivePopup(top) };
        // SAFETY: reads window state; a null handle is not enabled.
        let takes_keys = unsafe { IsWindowEnabled(popup) } != 0;
        let ours = takes_keys && popup != top && still_beside(raw, popup)?;
        if !ours {
            return Err(WindowError::BlockedByDialog(raw));
        }
        // The dialog may live on another thread than its owner.
        top = leave_user_focus(popup as usize as u64)?;
    }
    if let Some(focus) = focus_in(top) {
        return Ok((top, focus));
    }
    ask(top, WM_NULL, 0).ok_or(WindowError::Unresponsive(raw))?;
    let window = top as usize;
    let check = |step| {
        while_ready(|| still_ready(raw, top, top), || gate(process_of(top)))?;
        if step == Step::Act {
            began.set();
        }
        Ok(())
    };
    act_attached(
        top,
        ACT_TIMEOUT,
        check,
        |_| Ok(()),
        // SAFETY: `window` belongs to the attached thread.
        move |_| unsafe {
            SetActiveWindow(window as HWND);
        },
        || (),
    )?;
    Ok((top, focused(top)))
}

/// Give `control` the keyboard focus inside its own app, which stays in the background.
pub(in crate::win) fn focus_control(
    raw: u64,
    control: u64,
    start: Start<'_>,
) -> Result<(), WindowError> {
    let top = leave_user_focus(raw)?;
    let control = own_control(raw, control)?;
    ask(top, WM_NULL, 0).ok_or(WindowError::Unresponsive(raw))?;
    let window = control as usize;
    let check = |step| {
        let starts = || start(step).then_some(());
        while_ready(
            || still_ready(raw, top, control),
            || starts().ok_or(WindowError::Unresponsive(raw)),
        )
    };
    act_attached(
        control,
        ACT_TIMEOUT,
        check,
        |_| Ok(()),
        // SAFETY: `window` belongs to the attached thread.
        move |_| unsafe {
            SetFocus(window as HWND);
        },
        || (),
    )?;
    if focus_in(top) == Some(control) {
        Ok(())
    } else {
        Err(WindowError::FocusRefused(raw))
    }
}

pub(super) fn post_text(
    began: &Began,
    raw: u64,
    text: &str,
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    let (top, mut hwnd) = key_target(began, raw, gate)?;
    let ready = |hwnd| while_ready(|| still_ready(raw, top, hwnd), || gate(process_of(hwnd)));
    ready(hwnd)?;
    // Text follows the focus only while the app is known to have read each character.
    let mut follows = marks_its_queue(hwnd);
    for (nth, letter) in typed(text).chars().enumerate() {
        if focus_left(top, hwnd) {
            // A field that got a character may pass the focus on, as one for a code does.
            hwnd = focus_in(top)
                .filter(|_| follows && (1..=PACED).contains(&nth))
                .ok_or(WindowError::FocusMoved(raw))?;
        }
        ready(hwnd)?;
        // The focus may move while the gate is asked.
        if focus_left(top, hwnd) {
            return Err(WindowError::FocusMoved(raw));
        }
        // One field gets both halves of a character that takes two.
        for unit in letter.encode_utf16(&mut [0; 2]) {
            send(began, hwnd, WM_CHAR, usize::from(*unit), 1)?;
        }
        if follows && nth < PACED {
            follows = match let_it_read(hwnd) {
                Read::Yes => true,
                Read::Perhaps => false,
                Read::Gone => return Err(WindowError::FocusMoved(raw)),
                Read::No => return Err(WindowError::Unresponsive(raw)),
            };
        }
    }
    Ok(())
}

fn post_key(began: &Began, hwnd: HWND, vk: u16, up: bool, alt: bool) -> Result<(), WindowError> {
    // SAFETY: pure lookup in the active keyboard layout.
    let raw_scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
    let scan = u8::try_from(raw_scan & 0xFF).unwrap_or(0);
    let extended = is_extended_vk(vk) || matches!((raw_scan >> 8) & 0xFF, 0xE0 | 0xE1);
    let context = if alt { 1isize << 29 } else { 0 };
    let msg = match (alt, up) {
        (false, false) => WM_KEYDOWN,
        (false, true) => WM_KEYUP,
        (true, false) => WM_SYSKEYDOWN,
        (true, true) => WM_SYSKEYUP,
    };
    let lparam = key_lparam(scan, extended, up) | context;
    // Only the scan code and the extended bit tell the sides of the keyboard apart.
    let vk = with_side(vk)[0];
    if up {
        post_when_room(hwnd, (msg, usize::from(vk), lparam))?;
        began.set();
        Ok(())
    } else {
        send(began, hwnd, msg, usize::from(vk), lparam)
    }
}

/// What each key of a shortcut waits for.
struct Pacing<'a> {
    /// Asked before each press.
    may_press: Check<'a>,
    /// Shows these modifiers as the ones held.
    show: Show<'a>,
    /// Waits until the app has read the keys so far.
    read: Check<'a>,
}

/// Post `chord` with the messages Windows sends for real keys, and wait until the app has read
/// them. It sees each modifier as held from its press to its release. Every key that went down
/// comes up again, also when a later one did not fit or was refused.
fn post_keys(
    began: &Began,
    hwnd: HWND,
    chord: &KeyChord,
    alt: bool,
    pacing: &Pacing<'_>,
) -> Result<(), WindowError> {
    let is_alt = |vk| matches!(vk, VK_MENU | VK_LMENU | VK_RMENU);
    let mut held = false;
    let mut down = Vec::new();
    let mut press = || {
        for &vk in &chord.modifiers {
            (pacing.may_press)()?;
            (pacing.show)(&[&down[..], &[vk]].concat())?;
            (pacing.may_press)()?;
            let holds = held || alt && is_alt(vk);
            post_key(began, hwnd, vk, false, holds)?;
            held = holds;
            down.push(vk);
            (pacing.read)()?;
        }
        (pacing.may_press)()?;
        post_key(began, hwnd, chord.key, false, held)
    };
    let mut done = press();
    let mut reads = !matches!(done, Err(WindowError::Unresponsive(_)));
    if done.is_ok() {
        done = post_key(began, hwnd, chord.key, true, held).and_then(|()| (pacing.read)());
        reads = done.is_ok();
    } else if !chord.modifiers.is_empty() {
        // The refused modifier may show already.
        (pacing.show)(&down).ok();
    }
    while let Some(vk) = down.pop() {
        let cleared = match (pacing.show)(&down) {
            // The user came to the app and has their own keys there, or the shortcut closed the
            // window. Both end the modifiers as well.
            Err(WindowError::AppInFront(_)) => Ok(()),
            Err(_) if live(hwnd as u64).is_err() => Ok(()),
            Err(WindowError::ModifiersRefused(raw)) => Err(WindowError::ModifiersStuck(raw)),
            shown => shown,
        };
        // After another key, Windows announces the end of Alt itself as `WM_KEYUP`.
        held &= !is_alt(vk);
        let up = post_key(began, hwnd, vk, true, held);
        let read = if reads { (pacing.read)() } else { Ok(()) };
        reads = reads && read.is_ok();
        done = done.and(cleared).and(up).and(read);
    }
    done
}

pub(super) fn post_key_chord(
    began: &Began,
    raw: u64,
    chord: &KeyChord,
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    let (top, hwnd) = key_target(began, raw, gate)?;
    let check = |_| {
        while_ready(|| still_ready(raw, top, hwnd), || gate(process_of(hwnd)))?;
        // The focus may move while the gate is asked.
        if focus_left(top, hwnd) {
            return Err(WindowError::FocusMoved(raw));
        }
        Ok(())
    };
    ask(hwnd, WM_NULL, 0).ok_or(WindowError::Unresponsive(raw))?;
    check(Step::Check)?;
    if !chord.modifiers.is_empty() && !marks_its_queue(hwnd) {
        return Err(WindowError::ModifiersRefused(raw));
    }
    let ctrl = chord
        .modifiers
        .iter()
        .any(|vk| matches!(*vk, VK_CONTROL | VK_RCONTROL));
    let alt = !ctrl
        && chord
            .modifiers
            .iter()
            .any(|vk| matches!(*vk, VK_MENU | VK_RMENU));
    let thread = thread_of(hwnd);
    if in_front(thread) {
        // The user may type there, and their keys would get the modifiers too.
        let alone = || {
            check(Step::Act)?;
            let clean = chord.modifiers.is_empty() && !MODIFIERS.into_iter().any(is_down);
            clean.then_some(()).ok_or(WindowError::AppInFront(raw))
        };
        let pacing = Pacing {
            may_press: &alone,
            show: &|_| Ok(()),
            read: &|| all_read(raw, hwnd),
        };
        return post_keys(began, hwnd, chord, alt, &pacing);
    }
    let (window, chord) = (hwnd as usize, chord.clone());
    let sends = began.clone();
    let show = |attached: Option<&Attached>, modifiers: &[u16]| {
        attached.is_some_and(|attached| {
            edit_key_state(attached, |keys| with_modifiers(keys, modifiers))
        })
    };
    let alone = chord.modifiers.is_empty();
    let prepare = move |attached: Option<&Attached>| {
        if in_front(thread) {
            Err(WindowError::AppInFront(raw))
        } else if show(attached, &[]) || alone {
            Ok(())
        } else {
            Err(WindowError::ModifiersRefused(raw))
        }
    };
    let (ask, asked) = channel::<Sender<Result<(), WindowError>>>();
    let act = move |attached: Option<&Attached>| {
        // Only the caller's thread can ask the gate.
        let allowed = move || {
            let (answer, answered) = channel();
            let gone = WindowError::Unresponsive;
            ask.send(answer).map_err(|_| gone(raw))?;
            answered
                .recv_timeout(ACT_TIMEOUT)
                .unwrap_or_else(|_| Err(gone(raw)))
        };
        let shown = |modifiers: Modifiers<'_>| {
            attached.is_some_and(|attached| {
                show_held(attached, window as HWND, modifiers, |held| {
                    show(Some(attached), held)
                })
            })
        };
        while_in_background(window as HWND, shown, allowed, move |may_press, show| {
            let hwnd = window as HWND;
            let read = || {
                if alone {
                    all_read(raw, hwnd)
                } else {
                    surely_read(raw, hwnd)
                }
            };
            let pacing = Pacing {
                may_press,
                show,
                read: &read,
            };
            post_keys(&sends, hwnd, &chord, alt, &pacing)
        })
    };
    let serve = || {
        for answer in asked.try_iter() {
            answer.send(check(Step::Check)).ok();
        }
    };
    let sent = act_attached(hwnd, READ_LIMIT, check, prepare, act, serve).inspect_err(|why| {
        // A key may be on its way.
        if matches!(why, WindowError::StillActing(_)) {
            began.set();
        }
    })?;
    match sent {
        Sent::Done(done) => done,
        // A shortcut that opens a window has been read, and says so soon.
        Sent::Parted(rest) => {
            let by = Instant::now() + ACT_TIMEOUT;
            loop {
                match rest.recv_timeout(by.saturating_duration_since(Instant::now())) {
                    Ok(Said::Done(done)) => return done,
                    // Nothing shows the modifiers any more.
                    Ok(Said::Show(..)) => {}
                    Err(_) => return Err(WindowError::AppInFront(raw)),
                }
            }
        }
    }
}

fn all_read(raw: u64, hwnd: HWND) -> Result<(), WindowError> {
    if let_it_read(hwnd) == Read::No {
        return Err(WindowError::Unresponsive(raw));
    }
    Ok(())
}

/// Keys that the app reads after its modifiers are cleared would mean something else, so an app
/// that takes no marks for a while keeps them until it has surely read the keys.
fn surely_read(raw: u64, hwnd: HWND) -> Result<(), WindowError> {
    let by = Instant::now() + ACT_TIMEOUT;
    loop {
        match let_it_read(hwnd) {
            Read::Yes | Read::Gone => return Ok(()),
            Read::Perhaps if Instant::now() < by => {}
            Read::Perhaps | Read::No => return Err(WindowError::Unresponsive(raw)),
        }
    }
}

#[cfg(test)]
mod field_tests;
#[cfg(test)]
mod front_tests;

#[cfg(test)]
mod tests {
    use super::super::attach::tests::{front_window, go_to, with_front};
    use super::super::held_button::WATCH;
    use super::super::hold::tests::{answer_sent, own_window, read_until, slow_app};
    use super::super::{
        modifiers::{VK_RSHIFT, VK_SHIFT},
        reach::front,
        win_impl::post,
    };
    use super::*;
    use std::cell::Cell;
    use std::ptr::null_mut;
    use std::sync::atomic::Ordering;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DestroyWindow, GWL_STYLE, MoveWindow, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
        SetForegroundWindow, SetParent, SetWindowLongW, ShowWindow, WS_CHILD,
    };

    #[test]
    fn a_shortcut_parts_from_its_app_when_a_window_of_it_comes_to_the_front() {
        // The user goes to another window of the app, or the app brings the target there. With
        // a full queue, the keys do not even come up.
        for (full, itself) in [(false, false), (true, false), (false, true)] {
            with_front(|| {
                // This thread is the app: it answers sent messages and leaves posted ones.
                let (target, other) = (front_window(), front_window());
                let (raw, window) = (target as u64, target as usize);
                while full && post(target, WM_NULL, 0, 0).is_ok() {}
                let waiting = std::thread::spawn(move || {
                    while_in_background(
                        window as HWND,
                        |_| true,
                        || Ok(()),
                        move |_, _| {
                            let hwnd = window as HWND;
                            post_key(&Began::default(), hwnd, VK_CONTROL, true, false)?;
                            all_read(raw, hwnd)
                        },
                    )
                });
                let start = Instant::now();
                while start.elapsed() < WATCH * 5 {
                    answer_sent();
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(!waiting.is_finished());
                go_to(if itself { target } else { other }, || {
                    waiting.is_finished()
                });
                assert!(matches!(waiting.join().unwrap(), Sent::Parted(_)));
                // The key still comes up.
                let up = (WM_KEYUP, usize::from(VK_CONTROL));
                assert_eq!(read_until(target, up).last(), Some(&up));
                for hwnd in [target, other] {
                    // SAFETY: the window belongs to this thread.
                    unsafe { DestroyWindow(hwnd) };
                }
            });
        }
    }

    #[test]
    fn a_shortcut_stops_at_a_modifier_that_windows_refuses_to_show() {
        let (windows, downs, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
        let window = windows[0];
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL, VK_SHIFT],
            key: 0x5A,
        };
        let sent = while_in_background(
            window as HWND,
            |modifiers| !modifiers().contains(&VK_SHIFT),
            || Ok(()),
            move |may_press, show| {
                let hwnd = window as HWND;
                let pacing = Pacing {
                    may_press,
                    show,
                    read: &|| all_read(window as u64, hwnd),
                };
                post_keys(&Began::default(), hwnd, &chord, false, &pacing)
            },
        );
        assert!(matches!(
            sent,
            Sent::Done(Err(WindowError::ModifiersRefused(_)))
        ));
        assert_eq!(downs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_shortcut_sends_nothing_once_the_user_has_come_to_its_app() {
        with_front(|| {
            let (target, users) = (front_window(), front_window());
            let sent = Cell::new(None);
            go_to(users, || {
                // The user comes after the last check, and before the first key.
                if front() == users {
                    sent.set(Some(while_in_background(
                        target,
                        |_| true,
                        || Ok(()),
                        |may_press, _| may_press(),
                    )));
                }
                matches!(
                    sent.take(),
                    Some(Sent::Done(Err(WindowError::AppInFront(_))))
                )
            });
            for hwnd in [target, users] {
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        });
    }

    #[test]
    fn a_window_in_front_gets_no_modifiers() {
        with_front(|| {
            let (windows, downs, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
            let target = windows[0] as HWND;
            let send = |modifiers: &[u16]| {
                let modifiers = modifiers.to_vec();
                let chord = KeyChord {
                    modifiers,
                    key: 0x41,
                };
                let before = downs.load(Ordering::SeqCst);
                let sent = post_key_chord(&Began::default(), target as u64, &chord, &|_| Ok(()));
                (sent, downs.load(Ordering::SeqCst) - before)
            };
            // The front goes to a window of the app itself, as when the user clicks there. Input
            // of other tests may give it back meanwhile.
            let users = front_window();
            let start = Instant::now();
            loop {
                assert!(start.elapsed() < ACT_TIMEOUT * 20);
                // Only the app in front may give the front away.
                go_to(users, || front() == users);
                // SAFETY: shows and activates a window of this process.
                unsafe {
                    MoveWindow(target, 400, 400, 50, 50, 0);
                    ShowWindow(target, SW_SHOW);
                    SetForegroundWindow(target);
                }
                let asked = Instant::now();
                while front() != target && asked.elapsed() < WATCH * 5 {
                    answer_sent();
                    std::thread::sleep(Duration::from_millis(1));
                }
                if let (Err(WindowError::AppInFront(_)), pressed) = send(&[VK_CONTROL]) {
                    assert_eq!(pressed, 0);
                    break;
                }
            }
            assert!(matches!(send(&[]), (Ok(()), 1)));
            // SAFETY: the window belongs to this thread.
            unsafe { DestroyWindow(users) };
        });
    }

    #[test]
    fn a_control_that_hides_no_longer_takes_the_keys() {
        let (top, field) = (front_window(), front_window());
        // SAFETY: both windows belong to this thread.
        unsafe {
            SetWindowLongW(field, GWL_STYLE, WS_CHILD.cast_signed());
            SetParent(field, top);
            ShowWindow(top, SW_SHOWNOACTIVATE);
            ShowWindow(field, SW_SHOWNOACTIVATE);
            SetFocus(null_mut());
        }
        assert!(!focus_left(top, field));
        // SAFETY: as above.
        unsafe { ShowWindow(field, SW_HIDE) };
        assert!(focus_left(top, field));
        assert!(!focus_left(top, top));
        // SAFETY: as above.
        unsafe { DestroyWindow(top) };
    }

    #[test]
    fn a_shortcut_presses_no_key_after_its_permission_ends() {
        let (windows, downs, _stop) = slow_app(1, Duration::ZERO, WM_KEYDOWN);
        let raw = windows[0] as u64;
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x41,
        };
        // How many keys go down when the gate refuses from its call number `limit` on, and
        // whether it did. Nothing when a window of another test gave this one the front.
        let pressed = |limit: usize| {
            let (before, asked) = (downs.load(Ordering::SeqCst), Cell::new(0));
            let gate = |_| {
                asked.set(asked.get() + 1);
                if asked.get() > limit {
                    return Err(WindowError::AppInFront(raw));
                }
                Ok(())
            };
            let sent = post_key_chord(&Began::default(), raw, &chord, &gate);
            let refused = asked.get() > limit;
            if !refused && matches!(sent, Err(WindowError::AppInFront(_))) {
                return None;
            }
            assert_eq!(sent.is_err(), refused, "{sent:?}");
            assert!(let_it_read(raw as HWND) == Read::Yes);
            Some((downs.load(Ordering::SeqCst) - before, refused))
        };
        // A call that first gives the window its focus asks more often, so one round may miss
        // the check between the two keys.
        let stops_between = || {
            let mut between = false;
            for limit in 0.. {
                match pressed(limit) {
                    None => return false,
                    Some((2, false)) => break,
                    Some((downs, refused)) => {
                        assert!(refused && downs < 2);
                        between |= downs == 1;
                    }
                }
            }
            between
        };
        with_front(|| assert!((0..5).any(|_| stops_between())));
    }

    /// For a window of the thread that sends the keys, which reads them later.
    fn at_once(may_press: Check<'_>) -> Pacing<'_> {
        Pacing {
            may_press,
            show: &|_| Ok(()),
            read: &|| Ok(()),
        }
    }

    #[test]
    fn a_shortcut_stopped_before_alt_lets_go_without_it() {
        let hwnd = own_window();
        let chord = KeyChord {
            modifiers: vec![VK_SHIFT, VK_MENU],
            key: 0x46,
        };
        let asked = Cell::new(0);
        let may_press = || {
            asked.set(asked.get() + 1);
            if asked.get() > 2 {
                return Err(WindowError::AppInFront(0));
            }
            Ok(())
        };
        post_keys(&Began::default(), hwnd, &chord, true, &at_once(&may_press)).unwrap_err();
        let shift = usize::from(VK_SHIFT);
        let seen = read_until(hwnd, (WM_KEYUP, shift));
        assert_eq!(seen, [(WM_KEYDOWN, shift), (WM_KEYUP, shift)]);
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn a_shortcut_that_is_stopped_lets_go_of_what_it_pressed() {
        let hwnd = own_window();
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL, VK_SHIFT],
            key: 0x41,
        };
        let asked = Cell::new(0);
        let may_press = || {
            asked.set(asked.get() + 1);
            if asked.get() > 4 {
                return Err(WindowError::AppInFront(0));
            }
            Ok(())
        };
        let stopped = post_keys(&Began::default(), hwnd, &chord, false, &at_once(&may_press));
        assert!(matches!(stopped, Err(WindowError::AppInFront(_))));
        let (ctrl, shift) = (usize::from(VK_CONTROL), usize::from(VK_SHIFT));
        let seen = read_until(hwnd, (WM_KEYUP, ctrl));
        let all = [
            (WM_KEYDOWN, ctrl),
            (WM_KEYDOWN, shift),
            (WM_KEYUP, shift),
            (WM_KEYUP, ctrl),
        ];
        assert_eq!(seen, all);
    }

    #[test]
    fn a_shortcut_whose_modifiers_do_not_come_up_is_not_reported_as_done() {
        type Fails = fn() -> Result<(), WindowError>;

        let (ctrl, shift) = (usize::from(VK_CONTROL), usize::from(VK_SHIFT));
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL, VK_SHIFT],
            key: 0x41,
        };
        // The releases come after two shows, and after four reads: two modifiers, and the key.
        let refused: Fails = || Err(WindowError::ModifiersRefused(1));
        let came: Fails = || Err(WindowError::AppInFront(1));
        let stuck: Fails = || Err(WindowError::Unresponsive(1));
        let fine: Fails = || Ok(());
        for (show, read, closes, reported) in [
            (refused, fine, false, true),
            (fine, stuck, false, true),
            (came, fine, false, false),
            (refused, fine, true, false),
            (fine, fine, false, false),
        ] {
            for fails_at in [1, 2] {
                let hwnd = own_window();
                let (shows, reads) = (Cell::new(0), Cell::new(0));
                let nth = |count: &Cell<usize>| {
                    count.set(count.get() + 1);
                    count.get()
                };
                let pacing = Pacing {
                    may_press: &|| Ok(()),
                    show: &|_| {
                        if nth(&shows) != 2 + fails_at {
                            return Ok(());
                        }
                        if closes {
                            // SAFETY: the window belongs to this thread.
                            unsafe { DestroyWindow(hwnd) };
                        }
                        show()
                    },
                    read: &|| {
                        if nth(&reads) == 3 + fails_at {
                            read()
                        } else {
                            Ok(())
                        }
                    },
                };
                let sent = post_keys(&Began::default(), hwnd, &chord, false, &pacing);
                let case = format!("{fails_at}: {sent:?}");
                assert_eq!(sent.is_err(), reported, "{case}");
                if closes {
                    continue;
                }
                // Every key comes up all the same.
                let seen = read_until(hwnd, (WM_KEYUP, ctrl));
                let ups = [(WM_KEYUP, 0x41), (WM_KEYUP, shift), (WM_KEYUP, ctrl)];
                assert!(seen.ends_with(&ups), "{case}");
                // SAFETY: the window belongs to this thread.
                unsafe { DestroyWindow(hwnd) };
            }
        }
    }

    /// Real keys on Windows 11 arrive as 104, 104, 105 and 101 for Alt+F.
    #[test]
    fn alt_shortcuts_arrive_as_they_do_from_a_keyboard() {
        const F: u16 = 0x46;
        let sent = |modifiers: &[u16]| {
            let hwnd = own_window();
            let modifiers = modifiers.to_vec();
            let chord = KeyChord { modifiers, key: F };
            post_keys(&Began::default(), hwnd, &chord, true, &at_once(&|| Ok(()))).unwrap();
            read_until(hwnd, (WM_KEYUP, usize::from(chord.modifiers[0])))
        };
        let (alt, shift, f) = (usize::from(VK_MENU), usize::from(VK_SHIFT), usize::from(F));
        let alone = [
            (WM_SYSKEYDOWN, alt),
            (WM_SYSKEYDOWN, f),
            (WM_SYSKEYUP, f),
            (WM_KEYUP, alt),
        ];
        assert_eq!(sent(&[VK_MENU]), alone);
        let with_shift = [
            (WM_SYSKEYDOWN, alt),
            (WM_SYSKEYDOWN, shift),
            (WM_SYSKEYDOWN, f),
            (WM_SYSKEYUP, f),
            (WM_SYSKEYUP, shift),
            (WM_KEYUP, alt),
        ];
        assert_eq!(sent(&[VK_MENU, VK_SHIFT]), with_shift);
        assert_eq!(sent(&[VK_MENU, VK_RSHIFT]), with_shift);
    }
}
