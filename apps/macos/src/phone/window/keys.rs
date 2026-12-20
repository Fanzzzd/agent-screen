//! Keys, typed text and menu commands for a phone's macOS window.

use super::guard::{Routed, focus_window, guard, still_background};
use super::post::Poster;
use crate::mac::ax;
use crate::model::{Rect, WindowTarget};
use objc2_application_services::AXUIElement;
use objc2_core_foundation::{CFNumber, CFRetained};
use objc2_core_graphics::{CGEvent, CGEventFlags, CGEventSource};
use std::thread;
use std::time::Duration;

/// Invoke an app's menu item matching `cmd_char` (e.g. `"1"`, `"2"`, `"3"`) and
/// `cmd_modifiers` (`0` = ⌘ only) via Accessibility `AXPress`.
///
/// Works completely in the background without stealing focus and works across
/// all macOS UI languages (since it matches the shortcut key, not localized text).
pub(super) fn press_menu_shortcut(
    target: WindowTarget,
    cmd_char: &str,
    cmd_modifiers: i64,
) -> bool {
    // A menu command acts on the app's key window: guard both front-app
    // ownership and focused-window identity so neither agent input nor a
    // Viewer click can fire a menu command on another window of the app.
    if let Err(reason) = guard(target) {
        tracing::debug!(
            "window_input: menu shortcut Cmd+{cmd_char} blocked for pid={} window={}: {reason}",
            target.pid,
            target.window_id
        );
        return false;
    }
    let app = ax::application(target.pid);
    let Some(menu_bar) = ax::element_attribute(&app, "AXMenuBar") else {
        tracing::warn!(
            "window_input: AXMenuBar unavailable for pid={} (Cmd+{cmd_char}); falling back to key_chord",
            target.pid
        );
        return false;
    };
    let mut matched_but_failed = false;
    for bar_item in ax::elements_attribute(&menu_bar, "AXChildren") {
        for menu in ax::elements_attribute(&bar_item, "AXChildren") {
            match press_matching_item_in_menu(&menu, cmd_char, cmd_modifiers, 0) {
                MenuPressOutcome::Pressed => return true,
                MenuPressOutcome::PressFailed => matched_but_failed = true,
                MenuPressOutcome::NotFound => {}
            }
        }
    }
    if matched_but_failed {
        tracing::warn!(
            "window_input: AXPress failed on menu shortcut Cmd+{cmd_char} (mods={cmd_modifiers}) for pid={}; falling back to key_chord",
            target.pid
        );
    } else {
        tracing::warn!(
            "window_input: menu shortcut Cmd+{cmd_char} (mods={cmd_modifiers}) not found in AXMenuBar for pid={}; falling back to key_chord",
            target.pid
        );
    }
    false
}

enum MenuPressOutcome {
    Pressed,
    PressFailed,
    NotFound,
}

fn press_matching_item_in_menu(
    menu: &AXUIElement,
    cmd_char: &str,
    cmd_modifiers: i64,
    depth: usize,
) -> MenuPressOutcome {
    if depth > 2 {
        return MenuPressOutcome::NotFound;
    }
    let mut press_failed = false;
    for item in ax::elements_attribute(menu, "AXChildren") {
        if let Some(ch) = ax::string_attribute(&item, "AXMenuItemCmdChar")
            && ch.eq_ignore_ascii_case(cmd_char)
        {
            let mods = ax::attribute(&item, "AXMenuItemCmdModifiers")
                .and_then(|v| v.downcast_ref::<CFNumber>().and_then(CFNumber::as_i64))
                .unwrap_or(0);
            if mods == cmd_modifiers {
                if ax::try_action(&item, "AXPress") {
                    return MenuPressOutcome::Pressed;
                }
                press_failed = true;
            }
        }
        // Recurse into submenus if present.
        for sub in ax::elements_attribute(&item, "AXChildren") {
            match press_matching_item_in_menu(&sub, cmd_char, cmd_modifiers, depth + 1) {
                MenuPressOutcome::Pressed => return MenuPressOutcome::Pressed,
                MenuPressOutcome::PressFailed => press_failed = true,
                MenuPressOutcome::NotFound => {}
            }
        }
    }
    if press_failed {
        MenuPressOutcome::PressFailed
    } else {
        MenuPressOutcome::NotFound
    }
}

fn post_key_chord(
    post: &Poster,
    keycode: u16,
    flags: CGEventFlags,
    hold: Duration,
) -> Result<(), String> {
    let down = CGEvent::new_keyboard_event(post.source(), keycode, true)
        .ok_or("could not create key-down CGEvent")?;
    CGEvent::set_flags(Some(&down), flags);
    post.key(&down);
    if !hold.is_zero() {
        thread::sleep(hold);
    }
    let up = CGEvent::new_keyboard_event(post.source(), keycode, false)
        .ok_or("could not create key-up CGEvent")?;
    CGEvent::set_flags(Some(&up), flags);
    post.key(&up);
    Ok(())
}

pub(super) fn key_chord(
    target: WindowTarget,
    window_bounds: Rect,
    keycode: u16,
    flags: CGEventFlags,
) -> Result<(), String> {
    focus_window(target, Routed::Keys)?;
    let post = Poster::fresh(target, window_bounds);
    post_key_chord(&post, keycode, flags, Duration::from_millis(20))
}

fn build_unicode_key_event(
    source: Option<&CGEventSource>,
    slice: &[u16],
    key_down: bool,
) -> Result<CFRetained<CGEvent>, String> {
    let event =
        CGEvent::new_keyboard_event(source, 0, key_down).ok_or("could not create text CGEvent")?;
    CGEvent::set_flags(Some(&event), CGEventFlags::empty());
    let len = slice.len().try_into().map_err(|_| "text chunk too long")?;
    // SAFETY: `slice` outlives the call and `len` is its exact length, so
    // CoreGraphics reads only valid UTF-16 units.
    unsafe {
        CGEvent::keyboard_set_unicode_string(Some(&event), len, slice.as_ptr());
    }
    Ok(event)
}

/// `CoreGraphics` `CGEventKeyboardSetUnicodeString` guarantees up to 20 UTF-16
/// code units per key event; batching 16 units per event (matching `trycua/cua`
/// `keyboard.rs`) avoids 1-char-at-a-time IPC while never splitting UTF-16
/// surrogate pairs.
const MAX_UNICODE_CHUNK_UTF16: usize = 16;

#[derive(Clone, Debug, PartialEq, Eq)]
enum TypeSegment {
    Unicode(Vec<u16>),
    ReturnKey,
}

fn segment_text_utf16(text: &str) -> Vec<TypeSegment> {
    let mut out = Vec::new();
    let mut buf = Vec::with_capacity(MAX_UNICODE_CHUNK_UTF16);
    for ch in text.chars() {
        if ch == '\n' {
            if !buf.is_empty() {
                out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
            }
            out.push(TypeSegment::ReturnKey);
            continue;
        }
        let need = ch.len_utf16();
        if buf.len() + need > MAX_UNICODE_CHUNK_UTF16 && !buf.is_empty() {
            out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
        }
        let mut utf16 = [0u16; 2];
        buf.extend_from_slice(ch.encode_utf16(&mut utf16));
        if buf.len() == MAX_UNICODE_CHUNK_UTF16 {
            out.push(TypeSegment::Unicode(std::mem::take(&mut buf)));
        }
    }
    if !buf.is_empty() {
        out.push(TypeSegment::Unicode(buf));
    }
    out
}

pub(super) fn type_text(
    target: WindowTarget,
    window_bounds: Rect,
    text: &str,
) -> Result<(), String> {
    focus_window(target, Routed::Keys)?;
    let post = Poster::fresh(target, window_bounds);
    let segments = segment_text_utf16(text);
    let total = segments.len();
    for (idx, seg) in segments.into_iter().enumerate() {
        // The user may bring the phone's app to the front mid-string.
        still_background(target.pid)?;
        match seg {
            TypeSegment::Unicode(chunk) => {
                let down = build_unicode_key_event(post.source(), &chunk, true)?;
                post.key(&down);
                let up = build_unicode_key_event(post.source(), &chunk, false)?;
                post.key(&up);
            }
            TypeSegment::ReturnKey => {
                post_key_chord(&post, 36, CGEventFlags::empty(), Duration::from_millis(8))?;
            }
        }
        if idx + 1 < total {
            thread::sleep(Duration::from_millis(8));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_key_events_explicitly_clear_modifier_flags() {
        let mut utf16 = [0u16; 2];
        let slice = 'a'.encode_utf16(&mut utf16);
        let key_down = build_unicode_key_event(None, slice, true).expect("unicode key down");
        let key_up = build_unicode_key_event(None, slice, false).expect("unicode key up");
        assert_eq!(CGEvent::flags(Some(&key_down)), CGEventFlags::empty());
        assert_eq!(CGEvent::flags(Some(&key_up)), CGEventFlags::empty());
    }

    #[test]
    fn utf16_batching_chunks_at_16_units_preserves_surrogate_pairs_and_splits_newlines() {
        // 35 ASCII chars -> 16 + 16 + 3.
        let ascii35 = "abcdefghijklmnopqrstuvwxyz123456789";
        let segs = segment_text_utf16(ascii35);
        assert_eq!(
            segs,
            vec![
                TypeSegment::Unicode("abcdefghijklmnop".encode_utf16().collect()),
                TypeSegment::Unicode("qrstuvwxyz123456".encode_utf16().collect()),
                TypeSegment::Unicode("789".encode_utf16().collect()),
            ]
        );

        // 15 BMP chars followed by a 2-unit emoji ('😀') must flush at 15 rather
        // than splitting the surrogate pair across the 16-unit boundary.
        let with_emoji = "123456789012345😀!";
        let segs_emoji = segment_text_utf16(with_emoji);
        assert_eq!(
            segs_emoji,
            vec![
                TypeSegment::Unicode("123456789012345".encode_utf16().collect()),
                TypeSegment::Unicode("😀!".encode_utf16().collect()),
            ]
        );

        // Inline newlines split surrounding Unicode chunks into ReturnKey steps.
        let multiline = "你好world\nsecond line\n";
        let segs_nl = segment_text_utf16(multiline);
        assert_eq!(
            segs_nl,
            vec![
                TypeSegment::Unicode("你好world".encode_utf16().collect()),
                TypeSegment::ReturnKey,
                TypeSegment::Unicode("second line".encode_utf16().collect()),
                TypeSegment::ReturnKey,
            ]
        );

        // Verify CGEvent retains all 16 UTF-16 units intact.
        let chunk16: Vec<u16> = "0123456789abcdef".encode_utf16().collect();
        assert_eq!(chunk16.len(), 16);
        let ev = build_unicode_key_event(None, &chunk16, true).expect("16-unit unicode event");
        let mut actual_len = 0;
        let mut read_back = [0u16; 20];
        // SAFETY: `read_back` is a live buffer of the length passed in, and
        // `actual_len` is a valid out-pointer.
        unsafe {
            CGEvent::keyboard_get_unicode_string(
                Some(&ev),
                read_back.len() as _,
                &raw mut actual_len,
                read_back.as_mut_ptr(),
            );
        }
        assert_eq!(actual_len, 16);
        assert_eq!(&read_back[..16], chunk16.as_slice());
    }
}
