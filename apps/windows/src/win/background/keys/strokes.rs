//! The keys of a shortcut, each of which comes up again in the window it went down in.
use super::super::modifiers::{Check, Show, VK_LMENU, VK_MENU, VK_RMENU, with_side};
use super::super::owner::Owner;
use super::super::win_impl::{post_when_room, send};
use crate::win::delivery::Began;
use crate::win::windows::{KeyChord, WindowError, is_extended_vk, key_lparam};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::MapVirtualKeyW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    WM_KEYDOWN, WM_KEYUP, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

const MAPVK_VK_TO_VSC_EX: u32 = 4;

/// Press or let go of a key in the window `to`, whose identity was read before its first key. A
/// window that got its number since gets neither.
pub(super) fn post_key(
    began: &Began,
    to: Owner,
    vk: u16,
    up: bool,
    alt: bool,
) -> Result<(), WindowError> {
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
        if post_when_room(to, (msg, usize::from(vk), lparam))? {
            began.set();
        }
        Ok(())
    } else if to.still() {
        send(began, to.window(), msg, usize::from(vk), lparam)
    } else {
        Err(WindowError::InvalidHandle(to.window() as usize as u64))
    }
}

/// What each key of a shortcut waits for.
pub(super) struct Pacing<'a> {
    /// Asked before each press.
    pub(super) may_press: Check<'a>,
    /// Shows these modifiers as the ones held.
    pub(super) show: Show<'a>,
    /// Waits until the app has read the keys so far.
    pub(super) read: Check<'a>,
}

/// Post `chord` with the messages Windows sends for real keys, and wait until the app has read
/// them. It sees each modifier as held from its press to its release. Every key that went down
/// comes up again, also when a later one did not fit or was refused.
pub(super) fn post_keys(
    began: &Began,
    to: Owner,
    chord: &KeyChord,
    alt: bool,
    pacing: &Pacing<'_>,
) -> Result<(), WindowError> {
    // Another window at the same handle has read none of these keys.
    let read = || {
        if to.still() { (pacing.read)() } else { Ok(()) }
    };
    let is_alt = |vk| matches!(vk, VK_MENU | VK_LMENU | VK_RMENU);
    let mut held = false;
    let mut down = Vec::new();
    let mut press = || {
        for &vk in &chord.modifiers {
            (pacing.may_press)()?;
            (pacing.show)(&[&down[..], &[vk]].concat())?;
            (pacing.may_press)()?;
            let holds = held || alt && is_alt(vk);
            post_key(began, to, vk, false, holds)?;
            held = holds;
            down.push(vk);
            read()?;
        }
        (pacing.may_press)()?;
        post_key(began, to, chord.key, false, held)
    };
    let mut done = press();
    let mut reads = !matches!(done, Err(WindowError::Unresponsive(_)));
    if done.is_ok() {
        done = post_key(began, to, chord.key, true, held).and_then(|()| read());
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
            Err(_) if !to.still() => Ok(()),
            Err(WindowError::ModifiersRefused(raw)) => Err(WindowError::ModifiersStuck(raw)),
            shown => shown,
        };
        // After another key, Windows announces the end of Alt itself as `WM_KEYUP`.
        held &= !is_alt(vk);
        let up = post_key(began, to, vk, true, held);
        let read = if reads { read() } else { Ok(()) };
        reads = reads && read.is_ok();
        done = done.and(cleared).and(up).and(read);
    }
    done
}

#[cfg(test)]
mod tests {
    use super::super::super::hold::tests::{own_window, read_next};
    use super::super::super::modifiers::VK_CONTROL;
    use super::super::super::owner::tests::Replaced;
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn the_window_that_got_the_number_of_another_gets_none_of_its_keys_up() {
        let hwnd = own_window();
        let to = Owner::of(hwnd).unwrap();
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x41,
        };
        let other = RefCell::new(None);
        let pacing = Pacing {
            may_press: &|| Ok(()),
            show: &|_| Ok(()),
            // The app has read the modifier, and then its window goes.
            read: &|| {
                other.replace(Some(Replaced::new(hwnd)));
                Ok(())
            },
        };
        let began = Began::default();
        let sent = post_keys(&began, to, &chord, false, &pacing);
        assert!(matches!(sent, Err(WindowError::InvalidHandle(_))));
        assert!(began.get());
        assert_eq!(read_next(), Some(WM_KEYDOWN));
        assert_eq!(read_next(), None);
        // A key that goes up later is over as well, and nothing went out for it.
        let later = Began::default();
        post_key(&later, to, VK_CONTROL, true, false).unwrap();
        assert!(!later.get());
        assert_eq!(read_next(), None);
    }
}
