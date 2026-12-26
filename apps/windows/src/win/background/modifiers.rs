//! The modifiers that an app sees as held while a shortcut reaches it in the background.
use super::attach::{ACT_TIMEOUT, Attached, is_down};
use super::held_button::{WATCH, owe_keys};
use super::reach::{in_front, thread_of};
use crate::win::windows::WindowError;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::HWND;

pub(super) const VK_SHIFT: u16 = 0x10;
pub(super) const VK_CONTROL: u16 = 0x11;
pub(super) const VK_MENU: u16 = 0x12;
pub(super) const VK_LSHIFT: u16 = 0xA0;
pub(super) const VK_RSHIFT: u16 = 0xA1;
pub(super) const VK_LCONTROL: u16 = 0xA2;
pub(super) const VK_RCONTROL: u16 = 0xA3;
pub(super) const VK_LMENU: u16 = 0xA4;
pub(super) const VK_RMENU: u16 = 0xA5;

pub(super) const MODIFIERS: [u16; 11] = [
    VK_SHIFT,
    VK_CONTROL,
    VK_MENU,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_LMENU,
    VK_RMENU,
    0x5B,
    0x5C,
];

/// How long to go on when Windows refuses to show modifiers, well within `ACT_TIMEOUT`.
const SHOWING: Duration = Duration::from_millis(100);
/// How often to restore the keys of a user who comes or goes meanwhile.
const RESTORES: usize = 5;

pub(super) fn with_modifiers(keys: &mut [u8; 256], modifiers: &[u16]) {
    for vk in MODIFIERS {
        keys[usize::from(vk)] &= 0x7F;
    }
    for vk in modifiers.iter().flat_map(|vk| with_side(*vk)) {
        if let Some(key) = keys.get_mut(usize::from(vk)) {
            *key |= 0x80;
        }
    }
}

/// The key states that change with `vk`: the modifier and one side of the keyboard, the left
/// one unless `vk` names the right.
pub(super) const fn with_side(vk: u16) -> [u16; 2] {
    match vk {
        VK_SHIFT | VK_LSHIFT => [VK_SHIFT, VK_LSHIFT],
        VK_RSHIFT => [VK_SHIFT, VK_RSHIFT],
        VK_CONTROL | VK_LCONTROL => [VK_CONTROL, VK_LCONTROL],
        VK_RCONTROL => [VK_CONTROL, VK_RCONTROL],
        VK_MENU | VK_LMENU => [VK_MENU, VK_LMENU],
        VK_RMENU => [VK_MENU, VK_RMENU],
        other => [other, other],
    }
}

/// The modifiers to show as held. Asked anew for each try, since the user's change meanwhile.
pub(super) type Modifiers<'a> = &'a dyn Fn() -> Vec<u16>;

/// Have `show` show `modifiers` as the ones held, which Windows may refuse for a moment. The
/// others are cleared later when it goes on refusing.
pub(super) fn show_held(
    attached: &Attached,
    hwnd: HWND,
    modifiers: Modifiers<'_>,
    show: impl Fn(&[u16]) -> bool,
) -> bool {
    let by = Instant::now() + SHOWING;
    loop {
        let held = modifiers();
        if show(&held) {
            return true;
        }
        if Instant::now() >= by {
            let held: Vec<u16> = held.into_iter().flat_map(with_side).collect();
            let others = MODIFIERS.into_iter().filter(|vk| !held.contains(vk));
            owe_keys(attached, hwnd, others);
            return false;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// The modifiers that the user holds, in whichever app.
fn physical() -> Vec<u16> {
    held_sides(is_down)
}

/// Each modifier by the side that is `down`. Windows also has Shift, Ctrl and Alt down for
/// either side.
fn held_sides(down: impl Fn(u16) -> bool) -> Vec<u16> {
    let sided = |vk: &u16| !matches!(*vk, VK_SHIFT | VK_CONTROL | VK_MENU);
    let sides = MODIFIERS.into_iter().filter(sided);
    sides.filter(|vk| down(*vk)).collect()
}

pub(super) type Check<'a> = &'a dyn Fn() -> Result<(), WindowError>;
pub(super) type Show<'a> = &'a dyn Fn(&[u16]) -> Result<(), WindowError>;

/// What the thread that sends the keys says to the attached one.
pub(super) enum Said {
    /// Show these modifiers as held, and answer whether they are.
    Show(Vec<u16>, Sender<bool>),
    Done(Result<(), WindowError>),
}

pub(super) enum Sent {
    Done(Result<(), WindowError>),
    /// A window of the thread came to the front first. The result follows.
    Parted(Receiver<Said>),
}

/// Wait for `keys` to reach `hwnd`, or until a window of its thread comes to the front:
/// what the user types there would get the modifiers too, and when the app brought it there,
/// the user's window can go back only once nothing is attached. What `keys` still has to let
/// go of then goes out without the modifiers.
/// `keys` gets a check to run before each press: whether a window of the thread has come, and
/// `allowed`. It also gets a way to have `show` run on this thread.
pub(super) fn while_in_background(
    hwnd: HWND,
    show: impl Fn(Modifiers<'_>) -> bool,
    allowed: impl Fn() -> Result<(), WindowError> + Send + 'static,
    keys: impl FnOnce(Check<'_>, Show<'_>) -> Result<(), WindowError> + Send + 'static,
) -> Sent {
    let thread = thread_of(hwnd);
    let came = move || in_front(thread);
    let raw = hwnd as u64;
    // Whether a window of the thread was in front once, also when the user is away again.
    let over = Arc::new(AtomicBool::new(false));
    let is_over = {
        let over = Arc::clone(&over);
        move || {
            if came() {
                over.store(true, Ordering::SeqCst);
            }
            over.load(Ordering::SeqCst)
        }
    };
    let ended = is_over.clone();
    let may_press = move || {
        allowed()?;
        // Last, since the answer takes a moment.
        if ended() {
            return Err(WindowError::AppInFront(raw));
        }
        Ok(())
    };
    // Windows sets the keys of the thread anew when the user comes or goes, so what was read
    // before that counts no more.
    let theirs = || if came() { physical() } else { Vec::new() };
    let restore = || {
        for _ in 0..RESTORES {
            let there = came();
            if !show(&theirs) || came() == there {
                return;
            }
        }
    };
    let (say, said) = channel();
    std::thread::spawn(move || {
        let parted = || WindowError::AppInFront(raw);
        let show = |modifiers: &[u16]| {
            let (answer, answered) = channel();
            say.send(Said::Show(modifiers.to_vec(), answer))
                .map_err(|_| parted())?;
            // Without an answer, nothing tells what the app sees as held.
            let shown = answered.recv_timeout(ACT_TIMEOUT).or_else(|e| match e {
                RecvTimeoutError::Timeout => Ok(false),
                RecvTimeoutError::Disconnected => Err(parted()),
            })?;
            shown
                .then_some(())
                .ok_or(WindowError::ModifiersRefused(raw))
        };
        let done = keys(&may_press, &show);
        say.send(Said::Done(done)).ok();
    });
    loop {
        let shows = match said.recv_timeout(WATCH) {
            Ok(Said::Done(done)) => return Sent::Done(done),
            Ok(Said::Show(modifiers, answer)) => Some((modifiers, answer)),
            Err(RecvTimeoutError::Disconnected) => return Sent::Parted(said),
            Err(RecvTimeoutError::Timeout) => None,
        };
        if is_over() {
            // The thread keeps what it was shown, and the user goes on there.
            restore();
            return Sent::Parted(said);
        }
        if let Some((modifiers, answer)) = shows {
            // The user may come while Windows refuses to show them, which sets the keys anew.
            // The shortcut is over then, also when they are away again.
            let now = || {
                if is_over() {
                    theirs()
                } else {
                    modifiers.clone()
                }
            };
            let shown = show(&now);
            if over.load(Ordering::SeqCst) {
                restore();
                return Sent::Parted(said);
            }
            answer.send(shown).ok();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::hold::tests::own_window;
    use super::*;
    use std::cell::Cell;
    use windows_sys::Win32::UI::WindowsAndMessaging::DestroyWindow;

    #[test]
    fn a_change_of_modifiers_that_is_not_confirmed_in_time_does_not_count_as_shown() {
        let hwnd = own_window();
        // Nobody shows the modifiers of the second change for a while.
        let shows = Cell::new(0);
        let show = |_: Modifiers<'_>| {
            shows.set(shows.get() + 1);
            if shows.get() == 2 {
                std::thread::sleep(ACT_TIMEOUT * 3 / 2);
            }
            true
        };
        let keys = |_: Check<'_>, show: Show<'_>| {
            show(&[VK_CONTROL])?;
            let late = show(&[]);
            // The next change still gets through.
            show(&[]).and(late)
        };
        let sent = while_in_background(hwnd, show, || Ok(()), keys);
        assert!(matches!(
            sent,
            Sent::Done(Err(WindowError::ModifiersRefused(_)))
        ));
        assert_eq!(shows.get(), 3);
        // SAFETY: the window belongs to this thread.
        unsafe { DestroyWindow(hwnd) };
    }

    #[test]
    fn the_modifiers_of_the_user_come_back_on_the_side_they_hold() {
        for (either, side) in [
            (VK_SHIFT, VK_LSHIFT),
            (VK_SHIFT, VK_RSHIFT),
            (VK_CONTROL, VK_LCONTROL),
            (VK_CONTROL, VK_RCONTROL),
            (VK_MENU, VK_LMENU),
            (VK_MENU, VK_RMENU),
            (0x5B, 0x5B),
        ] {
            let held = held_sides(|vk| vk == either || vk == side);
            // What the shortcut showed until then goes.
            let mut keys = [0; 256];
            with_modifiers(&mut keys, &MODIFIERS);
            with_modifiers(&mut keys, &held);
            let down = |vk: &u16| keys[usize::from(*vk)] & 0x80 != 0;
            let shown: Vec<u16> = MODIFIERS.into_iter().filter(down).collect();
            let mut both = vec![either, side];
            both.dedup();
            assert_eq!(shown, both);
        }
    }
}
