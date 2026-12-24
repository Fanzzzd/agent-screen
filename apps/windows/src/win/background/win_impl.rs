use super::frame::{bounds_of, display_of, drag_to, framed, least_size, maximizes, room_for};
use super::front::UserFront;
use super::held_button::HeldState;
use super::hold::{Gesture, Hold, release_client, up_message, wait_until_read};
use super::keys::{post_key_chord, post_text};
use super::owner::{Owner, Owners};
use super::pace::{Read, let_it_read};
use super::parts::{Edges, Part, is_double, may_land, while_ready};
use super::reach::{
    Spot, contains, enabled, hit, is_hidden, leave_user_focus, on_display_of, own_control,
    process_of, shows, still_held, still_in, still_ready, window_over,
};
use super::scroll_bar::{drag_thumb, post_wheel, press_scroll_bar, scroll_message};
use super::{Gate, PostedInput, Press, Start, Step};
use crate::win::delivery::{Began, deliver};
use crate::win::input::{drag_waypoints, wheel_delta_units};
use crate::win::windows::{MouseButton, WindowError, pack_point_lparam};
use parking_lot::Mutex;
use std::cell::OnceCell;
use std::collections::BTreeMap;
use std::io;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, GCL_STYLE, GetClassLongW, IsWindow, IsZoomed, PostMessageW, SB_ENDSCROLL,
    SB_THUMBPOSITION, SB_THUMBTRACK, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_RESTORE,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN,
    WM_SYSCOMMAND,
};

const RESPONSE_TIMEOUT_MS: u32 = 500;

/// How long an answer of the app about what is under the pointer holds while the gate is asked.
pub(super) const FRESH: Duration = Duration::from_millis(100);
pub(super) const FRESH_TRIES: usize = 5;

/// The control that took the last press on each window, and the part of it.
static PRESSED: Mutex<BTreeMap<u64, (usize, Part)>> = Mutex::new(BTreeMap::new());

pub(super) fn live(raw: u64) -> Result<HWND, WindowError> {
    let hwnd = usize::try_from(raw).map_err(|_| WindowError::InvalidHandle(raw))? as HWND;
    // SAFETY: `IsWindow` accepts any value.
    if hwnd.is_null() || unsafe { IsWindow(hwnd) } == 0 {
        return Err(WindowError::InvalidHandle(raw));
    }
    Ok(hwnd)
}

pub(super) fn last_error() -> WindowError {
    WindowError::Io(io::Error::last_os_error())
}

pub(super) fn post(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Result<(), WindowError> {
    // SAFETY: posting to a window that has gone fails without touching memory.
    if unsafe { PostMessageW(hwnd, msg, wparam, lparam) } == 0 {
        return Err(last_error());
    }
    Ok(())
}

/// Post an event of an action, which has begun then.
pub(super) fn send(
    began: &Began,
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> Result<(), WindowError> {
    began.post(hwnd as usize as u64, || post(hwnd, msg, wparam, lparam))
}

/// How long an app may take to make room for a release.
pub(super) const ROOM: Duration = Duration::from_secs(2);

/// For what ends a press, which must not get lost: post again while the app has too many
/// messages to read. A window that has gone holds nothing, nor does one that got its number.
pub(super) fn post_when_room(
    hwnd: HWND,
    (msg, wparam, lparam): (u32, WPARAM, LPARAM),
) -> Result<(), WindowError> {
    let owner = Owner::of(hwnd);
    let still = || owner.is_some_and(Owner::still);
    post_by(hwnd, (msg, wparam, lparam), Instant::now() + ROOM, still).map(drop)
}

/// As `post_when_room`, but try no later than `by`, and only while the handle is `still` the
/// window that was pressed. Whether it went out.
pub(super) fn post_by(
    hwnd: HWND,
    (msg, wparam, lparam): (u32, WPARAM, LPARAM),
    by: Instant,
    still: impl Fn() -> bool,
) -> Result<bool, WindowError> {
    while still() {
        match post(hwnd, msg, wparam, lparam) {
            // SAFETY: only reads whether the handle is a window.
            Err(_) if unsafe { IsWindow(hwnd) } == 0 => break,
            Err(_) if Instant::now() < by => std::thread::sleep(ROOM / 40),
            sent => return sent.map(|()| true),
        }
    }
    Ok(false)
}

/// Ask `hwnd` and wait for its answer; `None` when it does not respond in time.
pub(super) fn ask(hwnd: HWND, msg: u32, lparam: LPARAM) -> Option<isize> {
    ask_with(hwnd, msg, 0, lparam)
}

pub(super) fn ask_with(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<isize> {
    let limit = Duration::from_millis(u64::from(RESPONSE_TIMEOUT_MS));
    ask_within(hwnd, (msg, wparam, lparam), Instant::now() + limit)
}

/// As `ask_with`, but wait no later than `by`.
pub(super) fn ask_within(
    hwnd: HWND,
    (msg, wparam, lparam): (u32, WPARAM, LPARAM),
    by: Instant,
) -> Option<isize> {
    let left = by.saturating_duration_since(Instant::now()).as_millis();
    let limit = u32::try_from(left).map_or(RESPONSE_TIMEOUT_MS, |left| {
        left.clamp(1, RESPONSE_TIMEOUT_MS)
    });
    let raw = hwnd as usize;
    let send = move || {
        let mut answer = 0usize;
        // SAFETY: the time-limited call writes only to `answer`.
        let ok = unsafe {
            SendMessageTimeoutW(
                raw as HWND,
                msg,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG,
                limit,
                &raw mut answer,
            )
        };
        (ok != 0).then_some(answer.cast_signed())
    };
    // Windows ignores the time limit on a thread attached to the target, so ask from a new
    // one. It ends within the limit, and `lparam` may point to memory until then.
    std::thread::scope(|scope| scope.spawn(send).join().ok().flatten())
}

fn client_lparam(hwnd: HWND, x: i32, y: i32) -> Result<LPARAM, WindowError> {
    let mut pt = POINT { x, y };
    // SAFETY: `pt` is valid writable memory.
    if unsafe { ScreenToClient(hwnd, &raw mut pt) } == 0 {
        return Err(last_error());
    }
    Ok(pack_point_lparam(pt.x, pt.y))
}

const fn held_flag(button: MouseButton) -> WPARAM {
    match button {
        MouseButton::Left => 0x0001,
        MouseButton::Right => 0x0002,
        MouseButton::Middle => 0x0010,
    }
}

fn wants_double(hwnd: HWND) -> bool {
    // SAFETY: reads the class style of a window handle.
    unsafe { GetClassLongW(hwnd, GCL_STYLE) & CS_DBLCLKS != 0 }
}

fn command(began: &Began, top: HWND, part: Part) -> Result<(), WindowError> {
    // SAFETY: read-only window state query.
    let zoomed = unsafe { IsZoomed(top) } != 0;
    let command = match part {
        Part::Close => SC_CLOSE,
        Part::Minimize => SC_MINIMIZE,
        Part::Maximize if zoomed => SC_RESTORE,
        Part::Maximize => SC_MAXIMIZE,
        _ => return Ok(()),
    };
    send(began, top, WM_SYSCOMMAND, command as usize, 0)
}

/// The control a press must reach.
#[derive(Clone, Copy)]
struct Within {
    control: HWND,
    /// The control draws the target itself, so no window inside it may take the press.
    itself: bool,
}

/// Asked right before a change.
type Act<'a> = &'a dyn Fn() -> Result<(), WindowError>;

/// Where a press goes, and what has to let it through.
struct Aim<'a> {
    within: Option<Within>,
    /// The top-level window that may have the point besides the one with the control.
    over: HWND,
    gate: Gate<'a>,
    act: Act<'a>,
    began: &'a Began,
}

/// The control under a point, once the app has seen the pointer arrive there. That may show,
/// move or disable a control.
fn arrive(raw: u64, top: HWND, at: (i32, i32), aim: &Aim<'_>) -> Result<Spot, WindowError> {
    let spot = hit(raw, at.0, at.1)?;
    let hwnd = spot.hwnd;
    // An aimed press has no time to wait for the app.
    if aim.within.is_some() || spot.part != Part::Client {
        return Ok(spot);
    }
    let ready = || {
        while_ready(
            || {
                still_ready(raw, top, hwnd)?;
                spot.still_at(raw, top, at)
            },
            || (aim.gate)(process_of(hwnd)),
        )
    };
    ready()?;
    let lparam = client_lparam(hwnd, at.0, at.1)?;
    send(aim.began, hwnd, WM_MOUSEMOVE, 0, lparam)?;
    if let_it_read(hwnd) == Read::No {
        return Err(WindowError::Unresponsive(raw));
    }
    ready()?;
    hit(raw, at.0, at.1)
}

/// Press as `gesture`, which ends if the press does not arrive.
fn press(
    gesture: Gesture,
    raw: u64,
    at: (i32, i32),
    button: MouseButton,
    nth: u8,
    aim: &Aim<'_>,
) -> Result<(), WindowError> {
    let pressed = begin_press(gesture, raw, at, button, nth, aim);
    if pressed.is_err() {
        gesture.cancel(aim.began);
    }
    pressed
}

fn begin_press(
    gesture: Gesture,
    raw: u64,
    (x, y): (i32, i32),
    button: MouseButton,
    nth: u8,
    aim: &Aim<'_>,
) -> Result<(), WindowError> {
    let top = leave_user_focus(raw)?;
    let owner = Owner::of(top).ok_or(WindowError::InvalidHandle(raw))?;
    (aim.gate)(process_of(top))?;
    if gesture.begin()? {
        aim.began.set();
    }
    let spot = arrive(raw, top, (x, y), aim)?;
    let Spot { hwnd, part, .. } = spot;
    let owners = Owners::new(raw, owner, hwnd)?;
    // Each wait gives the user time to take over.
    let reached =
        |within: Within| within.control == hwnd || !within.itself && contains(within.control, hwnd);
    let in_reach = || -> Result<(), WindowError> {
        gesture.ensure_current()?;
        owners.check(raw)?;
        still_ready(raw, top, hwnd)?;
        if !aim.within.is_none_or(reached) {
            return Err(WindowError::Covered(raw));
        }
        // Another window may have covered the point since the target was chosen.
        let over = window_over((x, y));
        if over != aim.over && over != top {
            return Err(WindowError::Covered(raw));
        }
        spot.still_at(raw, top, (x, y))
    };
    let ready = || while_ready(in_reach, || (aim.gate)(process_of(hwnd)));
    // `act` may wait on the app as well.
    let go = || (aim.act)().and_then(|()| ready());
    ready()?;
    // The press before may have put another control or part here, which gets a click of its own.
    let again = PRESSED.lock().remove(&raw) == Some((hwnd as usize, part));
    let mut state = None;
    let hold = match (part, button) {
        (Part::Client | Part::Through, _) => {
            let held = HeldState::of(hwnd, button, ready)?;
            let double = is_double(nth, again && wants_double(hwnd));
            let msg = match (button, double) {
                (MouseButton::Left, false) => WM_LBUTTONDOWN,
                (MouseButton::Left, true) => WM_LBUTTONDBLCLK,
                (MouseButton::Right, false) => WM_RBUTTONDOWN,
                (MouseButton::Right, true) => WM_RBUTTONDBLCLK,
                (MouseButton::Middle, false) => WM_MBUTTONDOWN,
                (MouseButton::Middle, true) => WM_MBUTTONDBLCLK,
            };
            if hit(raw, x, y)? != spot {
                return Err(WindowError::MovedAway(raw));
            }
            go()?;
            let lparam = client_lparam(hwnd, x, y)?;
            held.keep();
            state = Some(held);
            send(aim.began, hwnd, msg, held_flag(button), lparam)?;
            Hold::Client {
                window: hwnd as usize,
                button,
            }
        }
        (Part::Frame(Edges::ALL), MouseButton::Left)
            if again && nth % 2 == 1 && maximizes(framed(hwnd, top)) =>
        {
            Hold::Command {
                window: framed(hwnd, top) as usize,
                part: Part::Maximize,
                pressed: part,
                over: window_over((x, y)) as usize,
                at: (x, y),
            }
        }
        (Part::Frame(edges), MouseButton::Left) => {
            let window = framed(hwnd, top);
            // SAFETY: read-only window state query.
            if unsafe { IsZoomed(window) } != 0 {
                Hold::Done {
                    window: window as usize,
                }
            } else {
                let display = display_of(top)?;
                Hold::Frame {
                    window: window as usize,
                    edges,
                    from: bounds_of(window)?,
                    display,
                    area: room_for(window, display)?,
                    least: least_size(window),
                    at: (x, y),
                    moved: false,
                }
            }
        }
        (Part::Close | Part::Minimize | Part::Maximize, MouseButton::Left) => Hold::Command {
            window: framed(hwnd, top) as usize,
            part,
            pressed: part,
            over: window_over((x, y)) as usize,
            at: (x, y),
        },
        (Part::ScrollBar { vertical }, MouseButton::Left) => {
            go()?;
            press_scroll_bar(aim.began, hwnd, vertical, x, y)?
        }
        (Part::Outside, _) => return Err(WindowError::MovedAway(raw)),
        _ => return Err(WindowError::NeedsRealInput),
    };
    let owners = owners.holding(raw, hold.window())?;
    gesture.hold(aim.began, (hold, owners), state)?;
    let mut pressed = PRESSED.lock();
    pressed.retain(|window, _| live(*window).is_ok());
    pressed.insert(raw, (hwnd as usize, part));
    Ok(())
}

/// `gate` is asked with the app of the window when the turn of the move comes, so a cancelled
/// press or a Takeover either comes after its start or stops it.
fn drag_frame(
    began: &Began,
    hold: Hold,
    x: i32,
    y: i32,
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    let Hold::Frame {
        window,
        edges,
        from,
        display,
        area,
        least,
        at,
        moved,
    } = hold
    else {
        return Ok(());
    };
    // The app may have put its window elsewhere since the press, and a click leaves it there.
    if !moved && (x, y) == at {
        return Ok(());
    }
    let hwnd = window as HWND;
    // The display may have changed its size or place during the drag.
    if display_of(hwnd)? != display {
        return Err(WindowError::MovedAway(window as u64));
    }
    let to = if (x, y) == at {
        from
    } else {
        edges
            .apply(from, (x - at.0, y - at.1), least, area, display)
            .ok_or(WindowError::TooLarge(window as u64))?
    };
    let allowed = move |now| may_land(from, now, area, display);
    let may_start = || gate(process_of(hwnd));
    drag_to(began, hwnd, (from, to), may_start, allowed)
}

/// What `gesture` holds on `raw`, if it may still take input. Otherwise the press ends here.
fn held_on(
    began: &Began,
    raw: u64,
    gesture: Gesture,
    gate: Gate<'_>,
) -> Result<Option<Hold>, WindowError> {
    gesture.ensure_current()?;
    let held = gesture.held();
    if let Some(hwnd) = held.map(Hold::window)
        && let Err(refused) = while_ready(
            || {
                gesture.while_held(|| Ok(()))?;
                still_held(raw, hwnd)
            },
            || gate(process_of(hwnd)),
        )
    {
        gesture.cancel(began);
        return Err(refused);
    }
    Ok(held)
}

pub(super) fn move_to(
    began: &Began,
    raw: u64,
    gesture: Option<Gesture>,
    (x, y): (i32, i32),
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    live(raw)?;
    let Some(gesture) = gesture else {
        let spot = hit(raw, x, y)?;
        if spot.part != Part::Client {
            return Ok(());
        }
        let hwnd = spot.hwnd;
        let still_there = || {
            let top = live(raw)?;
            still_in(raw, top, hwnd)?;
            spot.still_at(raw, top, (x, y))
        };
        while_ready(still_there, || gate(process_of(hwnd)))?;
        return send(began, hwnd, WM_MOUSEMOVE, 0, client_lparam(hwnd, x, y)?);
    };
    gesture.follow((x, y));
    match held_on(began, raw, gesture, gate)? {
        Some(Hold::Client { window, button }) => {
            let hwnd = window as HWND;
            gesture.while_held(|| {
                let lparam = client_lparam(hwnd, x, y)?;
                send(began, hwnd, WM_MOUSEMOVE, held_flag(button), lparam)
            })
        }
        Some(hold @ Hold::Frame { .. }) => {
            let gate: Gate<'_> = &|app| {
                gate(app)?;
                gesture.while_held(|| Ok(()))
            };
            drag_frame(began, hold, x, y, gate)
        }
        Some(hold @ Hold::Thumb { .. }) => {
            gesture.while_held(|| drag_thumb(began, hold, (x, y), SB_THUMBTRACK))
        }
        Some(Hold::Command { .. } | Hold::Done { .. }) | None => Ok(()),
    }
}

fn click(
    gesture: Gesture,
    raw: u64,
    at: (i32, i32),
    button: MouseButton,
    nth: u8,
    aim: &Aim<'_>,
) -> Result<(), WindowError> {
    press(gesture, raw, at, button, nth, aim)?;
    let held = gesture.held();
    // A window button acts on release.
    let released = release(aim.began, raw, gesture, at, button, aim.gate, aim.act);
    // A control may close as soon as it is pressed, which is what the click did.
    let closed = |hold: Hold| {
        let control = hold.window();
        matches!(hold, Hold::Client { .. })
            && (live(control as usize as u64).is_err() || is_hidden(control))
    };
    match released {
        Err(WindowError::MovedAway(_) | WindowError::InvalidHandle(_))
            if live(raw).is_ok() && held.is_some_and(closed) =>
        {
            Ok(())
        }
        released => released,
    }
}

pub(super) fn release(
    began: &Began,
    raw: u64,
    gesture: Gesture,
    (x, y): (i32, i32),
    button: MouseButton,
    gate: Gate<'_>,
    act: Act<'_>,
) -> Result<(), WindowError> {
    // This waits for the app, so what allows the release is asked after it.
    let up = gesture.show_up();
    let held = held_on(began, raw, gesture, gate)?;
    // A window button acts on release, if the pointer is still on it.
    let still_on = match held {
        Some(Hold::Command {
            window,
            pressed,
            over,
            at,
            ..
        }) => {
            let uncovered = || {
                let now = window_over((x, y));
                if now as usize != over && now != live(raw)? {
                    return Err(WindowError::Covered(raw));
                }
                Ok(())
            };
            let on_button = || {
                let spot = hit(raw, x, y)?;
                let on = spot.part == pressed && framed(spot.hwnd, live(raw)?) as usize == window;
                on.then(|| uncovered().map(|()| spot)).transpose()
            };
            let stays_on = || -> Result<bool, WindowError> {
                match on_button()? {
                    Some(_) => {}
                    // The button went away under a pointer that stayed.
                    None if at == (x, y) => return Err(WindowError::MovedAway(raw)),
                    None => return Ok(false),
                }
                act()?;
                for _ in 0..FRESH_TRIES {
                    let spot = on_button()?.ok_or(WindowError::MovedAway(raw))?;
                    let answered = Instant::now();
                    held_on(began, raw, gesture, gate)?;
                    if answered.elapsed() < FRESH {
                        spot.still_at(raw, live(raw)?, (x, y))?;
                        uncovered()?;
                        return Ok(true);
                    }
                }
                Err(WindowError::Unresponsive(raw))
            };
            stays_on().inspect_err(|_| gesture.cancel(began))?
        }
        _ => false,
    };
    // Takeover may have ended the press since. What the press held goes with it. A release that
    // has to wait asks again, since the press can no longer be ended then.
    let gate: Gate<'_> = &|app| {
        gate(app)?;
        gesture.release_goes_on()
    };
    let released = gesture.end(began, |held| {
        let_up(began, raw, held, ((x, y), button, still_on), gate)
    });
    released.and(up)
}

/// Release what a press held, and wait until the app has read it. `gate` is asked before what
/// may only start after a wait.
pub(super) fn let_up(
    began: &Began,
    raw: u64,
    held: Option<Hold>,
    ((x, y), button, still_on): ((i32, i32), MouseButton, bool),
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    match held {
        Some(Hold::Client { window, .. }) => {
            let hwnd = window as HWND;
            let at = client_lparam(hwnd, x, y)?;
            release_client(began, raw, hwnd, up_message(button), at)
        }
        Some(Hold::Command { window, part, .. }) if still_on => {
            command(began, window as HWND, part)?;
            wait_until_read(raw, window as HWND, Instant::now() + ROOM);
            Ok(())
        }
        Some(
            hold @ Hold::Thumb {
                window, vertical, ..
            },
        ) => {
            drag_thumb(began, hold, (x, y), SB_THUMBPOSITION)?;
            scroll_message(began, window as HWND, vertical, SB_ENDSCROLL, 0)?;
            wait_until_read(raw, window as HWND, Instant::now() + ROOM);
            Ok(())
        }
        Some(hold @ Hold::Frame { .. }) => drag_frame(began, hold, x, y, gate),
        // What the press did may still be unread.
        Some(Hold::Done { window }) => {
            wait_until_read(raw, window as HWND, Instant::now() + ROOM);
            Ok(())
        }
        Some(Hold::Command { .. }) | None => Ok(()),
    }
}

pub fn post_input(raw: u64, input: &PostedInput<'_>, gate: Gate<'_>) -> Result<(), WindowError> {
    deliver(|began| send_input(began, raw, input, gate))
}

fn send_input(
    began: &Began,
    raw: u64,
    input: &PostedInput<'_>,
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    // Browsers ask Windows for the front when they are pressed or get keys, and Windows
    // agrees once the user has been idle for a while. A control may do so for the wheel or a
    // hover as well.
    let front = UserFront::guard(raw, None)?;
    let gate: Gate<'_> = &|app| {
        gate(app)?;
        front.reaches(app);
        Ok(())
    };
    // An app has only a moment to keep the front for a click, and may take longer to answer
    // before the press goes out.
    let clicking = OnceCell::new();
    let clicks = matches!(input, PostedInput::Click { .. });
    let aim = Aim {
        within: None,
        over: live(raw)?,
        gate,
        act: &|| {
            if clicks {
                clicking.get_or_init(|| front.click());
            }
            Ok(())
        },
        began,
    };
    match *input {
        PostedInput::Click { at, button, count } => (0..count.max(1))
            .try_for_each(|nth| click(Gesture::new(raw), raw, at, button, nth, &aim)),
        PostedInput::Button {
            at,
            button,
            down,
            press: number,
        } => {
            let gesture = Gesture::of(raw, number);
            if down {
                press(gesture, raw, at, button, 0, &aim)
            } else {
                release(began, raw, gesture, at, button, gate, aim.act)
            }
        }
        PostedInput::Move { at, held } => move_to(
            began,
            raw,
            held.map(|held| Gesture::of(raw, held)),
            at,
            gate,
        ),
        PostedInput::Scroll { at, delta, held } => scroll(began, raw, at, delta, held, gate),
        PostedInput::Drag { from, to } => drag(raw, from, to, &aim),
        PostedInput::Text(text) => post_text(began, raw, text, gate),
        PostedInput::Keys(chord) => post_key_chord(began, raw, chord, gate),
    }
}

/// Click `control`, or a part of it, inside `raw` and nothing that covers it. With `itself`
/// the target is something `control` draws, so another control inside it covers the target.
/// `start` only allows the press. `began` tells whether it went out.
pub(in crate::win) fn click_control(
    raw: u64,
    (control, itself): (u64, bool),
    at: (i32, i32),
    start: Start<'_>,
    began: &Began,
) -> Result<(), WindowError> {
    let gesture = Gesture::new(raw);
    let owner = process_of(live(raw)?);
    let gate = |pid| {
        if pid != owner {
            return Err(WindowError::ForeignControl(raw));
        }
        start(Step::Check)
            .then_some(())
            .ok_or(WindowError::Unresponsive(raw))
    };
    let act = || {
        start(Step::Press(gesture.press))
            .then_some(())
            .ok_or(WindowError::Unresponsive(raw))
    };
    let aim = Aim {
        within: Some(Within {
            control: own_control(raw, control)?,
            itself,
        }),
        over: window_over(at),
        gate: &gate,
        act: &act,
        began,
    };
    let clicked = click(gesture, raw, at, MouseButton::Left, 0, &aim);
    start(Step::LetGo);
    clicked
}

fn drag(raw: u64, from: (i32, i32), to: (i32, i32), aim: &Aim<'_>) -> Result<(), WindowError> {
    let gesture = Gesture::new(raw);
    press(gesture, raw, from, MouseButton::Left, 0, aim)?;
    let moved = drag_waypoints(from.0, from.1, to.0, to.1, 8)
        .into_iter()
        .try_for_each(|at| move_to(aim.began, raw, Some(gesture), at, aim.gate));
    if moved.is_err() {
        gesture.cancel(aim.began);
        return moved;
    }
    release(
        aim.began,
        raw,
        gesture,
        to,
        MouseButton::Left,
        aim.gate,
        aim.act,
    )
}

pub(super) fn scroll(
    began: &Began,
    raw: u64,
    (x, y): (i32, i32),
    (delta_x, delta_y): (f64, f64),
    held: Option<(u64, Press)>,
    gate: Gate<'_>,
) -> Result<(), WindowError> {
    let spot = hit(raw, x, y)?;
    let hwnd = spot.hwnd;
    if spot.part == Part::Outside {
        return Err(WindowError::MovedAway(raw));
    }
    let takes_it = || {
        let top = live(raw)?;
        still_in(raw, top, hwnd)?;
        enabled(raw, hwnd)?;
        spot.still_at(raw, top, (x, y))
    };
    takes_it()?;
    let held = held.and_then(|(window, press)| {
        let gesture = Gesture::of(window, press);
        let hold = gesture.held()?;
        // The app may have hidden the held window or its pressed control, or moved one to
        // another display. The core ends the press then, before its next input.
        let holder = live(window).ok()?;
        let here = gesture.while_held(|| Ok(())).is_ok()
            && still_held(window, hold.window()).is_ok()
            && shows(holder)
            && on_display_of(live(raw).ok()?, holder).ok()?;
        here.then_some((gesture, hold))
    });
    let (holder, keys) = match held {
        Some((gesture, Hold::Client { button, .. })) => (Some(gesture), held_flag(button)),
        _ => (None, 0),
    };
    let steps = [(WM_MOUSEWHEEL, delta_y), (WM_MOUSEHWHEEL, delta_x)]
        .map(|(msg, delta)| (msg, wheel_delta_units(delta)))
        .into_iter()
        .filter(|(_, units)| *units != 0)
        .map(|(msg, units)| (msg, usize::from(units.cast_unsigned()) << 16 | keys));
    // Wheel messages carry screen coordinates, unlike the other mouse messages.
    let lparam = pack_point_lparam(x, y);
    let steps: Vec<_> = steps.collect();
    // The app or the user may be quicker than the second axis.
    let allowed = || while_ready(takes_it, || gate(process_of(hwnd)));
    post_wheel(began, hwnd, &steps, lparam, holder, allowed)
}
