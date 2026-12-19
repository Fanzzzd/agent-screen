use super::events::handle;

use super::{INJECTING, ROUTED, SCRIPT, SOURCE, STATE, window_at};
use super::{Script, TestKey};
use agent_screen_model::viewer_keys::Source;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSEventType, NSWindow};

/// Prepare an offscreen keyboard fixture. This does not exercise pointer routing.
#[cfg(debug_assertions)]
pub(crate) fn prepare_keyboard_fixture(
    display: u32,
    source: Option<Source>,
    key: bool,
    at: Option<(f64, f64)>,
) -> Result<(), String> {
    let (address, forwarder) = STATE
        .with_borrow(|s| {
            let (id, f) = s.display.as_ref()?;
            (*id == display && !s.blocked && s.content.is_some()).then(|| (s.window, f.clone()))
        })
        .ok_or("no Viewer picture")?;
    if key {
        let window = window_at(address).ok_or("no Viewer")?;
        window.resignKeyWindow();
        crate::mac::native::make_key(window);
    }
    SOURCE.set(source);
    super::ime_bridge::flush_before_click();
    super::commit_composition();
    STATE.with_borrow_mut(|s| s.gave_up = false);
    super::report_portal_input(display, true, false, at);
    super::inspect_for_input_method(&forwarder, display);
    SOURCE.set(None);
    Ok(())
}

pub(crate) fn inject_key(
    key: TestKey,
    source: Option<Source>,
    script: Option<&Script>,
    kinds: &[NSEventType],
) -> Result<&'static str, String> {
    let TestKey {
        code,
        shift,
        command,
        characters,
        repeat,
    } = key;
    let window = STATE.with(|s| s.borrow().window);
    let window = window_at(window).ok_or("no Viewer")?;
    let mut flags = objc2_app_kit::NSEventModifierFlags::empty();
    if shift {
        flags |= objc2_app_kit::NSEventModifierFlags::Shift;
    }
    if command {
        flags |= objc2_app_kit::NSEventModifierFlags::Command;
    }
    let characters = objc2_foundation::NSString::from_str(characters);
    let mut routed = "raw";
    for &kind in kinds {
        let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
            kind,
            objc2_foundation::NSPoint::new(0.0, 0.0),
            flags,
            0.0,
            window.windowNumber(),
            None,
            &characters,
            &characters,
            repeat && kind == NSEventType::KeyDown,
            code,
        )
        .ok_or("no event")?;
        SOURCE.with(|s| s.set(source));
        SCRIPT.with(|s| *s.borrow_mut() = script.cloned());
        ROUTED.with(|r| r.set(None));
        let injected = inject(&event);
        SOURCE.with(|s| s.set(None));
        SCRIPT.with(|s| s.borrow_mut().take());
        if kind == NSEventType::KeyDown {
            routed = ROUTED.with(std::cell::Cell::get).unwrap_or("raw");
        }
        injected?;
    }
    Ok(routed)
}

/// Tests: Shift pressed (`down`) or released in the Viewer, with `source`
/// standing in for the user's input source.
pub(crate) fn inject_shift(down: bool, source: Option<Source>) -> Result<(), String> {
    let window = STATE.with(|s| s.borrow().window);
    let window = window_at(window).ok_or("no Viewer")?;
    let flags = if down {
        objc2_app_kit::NSEventModifierFlags::Shift
    } else {
        objc2_app_kit::NSEventModifierFlags::empty()
    };
    let none = objc2_foundation::NSString::from_str("");
    let event = NSEvent::keyEventWithType_location_modifierFlags_timestamp_windowNumber_context_characters_charactersIgnoringModifiers_isARepeat_keyCode(
        NSEventType::FlagsChanged,
        objc2_foundation::NSPoint::new(0.0, 0.0),
        flags,
        0.0,
        window.windowNumber(),
        None,
        &none,
        &none,
        false,
        56,
    )
    .ok_or("no event")?;
    SOURCE.with(|s| s.set(source));
    let injected = inject(&event);
    SOURCE.with(|s| s.set(None));
    injected
}

/// Tests: an input method's call on the Viewer's view, as the user's makes
/// it while they compose. With `commit`, insertText: the composition ends
/// with `text`. Otherwise setMarkedText: `text` is marked, the caret at its
/// end. Calls AppKit's `NSTextInputClient` methods on the view, so GPUI's own
/// routing runs. Never from inside a GPUI update: the view calls back into
/// it.
pub(crate) fn inject_text_input(text: &str, commit: bool) -> Result<(), String> {
    let window = STATE.with(|s| s.borrow().window);
    text_input(window_at(window).ok_or("no Viewer")?, text, commit)
}

pub(super) fn text_input(window: &NSWindow, text: &str, commit: bool) -> Result<(), String> {
    use objc2::msg_send;
    use objc2_foundation::{NSNotFound, NSString};
    /// `NSRange` as GPUI's view declares it, `{NSRange=QQ}`, which
    /// objc2's checked sends tell apart from AppKit's `{_NSRange=QQ}`.
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct NSRange(usize, usize);
    // SAFETY: `NSRange` is `repr(C)` with two `usize` fields, and the encoding names exactly that struct.
    unsafe impl objc2::Encode for NSRange {
        const ENCODING: objc2::Encoding =
            objc2::Encoding::Struct("NSRange", &[usize::ENCODING, usize::ENCODING]);
    }
    let view = window
        .firstResponder()
        .ok_or("the Viewer has no first responder")?;
    let string = NSString::from_str(text);
    let none = NSRange(usize::try_from(NSNotFound).unwrap_or(usize::MAX), 0);
    if commit {
        // SAFETY: `view` is the Viewer's live first responder, retained here. GPUI's
        // view implements `insertText:replacementRange:` taking an NSString and a
        // `{NSRange=QQ}` struct, which `NSRange` encodes exactly.
        unsafe {
            let () = msg_send![&*view, insertText: &*string, replacementRange: none];
        }
    } else {
        let caret = NSRange(string.length(), 0);
        // SAFETY: `view` is the Viewer's live first responder, retained here. GPUI's
        // view implements `setMarkedText:selectedRange:replacementRange:` taking an
        // NSString, and two `{NSRange=QQ}` structs, which `NSRange` encodes exactly.
        unsafe {
            let () = msg_send![&*view, setMarkedText: &*string, selectedRange: caret, replacementRange: none];
        }
    }
    Ok(())
}

fn inject(event: &NSEvent) -> Result<(), String> {
    let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
    INJECTING.with(|i| i.set(true));
    let handled = handle(event, mtm);
    INJECTING.with(|i| i.set(false));
    handled
        .then_some(())
        .ok_or_else(|| "the Viewer let the event through".into())
}
