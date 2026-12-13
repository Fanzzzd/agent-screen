use super::events::handle;

use super::{INJECTING, ROUTED, SCRIPT, SOURCE, STATE, TAKE_KEY, window_at};
use super::{Script, TestKey};
use agent_screen_model::viewer_keys::Source;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSEvent, NSEventType, NSWindow};

/// Tests: a click at a point of the display image, given as fractions of
/// its width and height, handled as if the user made it. With `key`, the
/// Viewer first gives up the keyboard and the click takes it back, as the
/// user's click on a Viewer behind another window does.
pub(crate) fn inject_click(
    x: f64,
    y: f64,
    key: bool,
    source: Option<Source>,
) -> Result<(), String> {
    SOURCE.with(|s| s.set(source));
    let clicked = inject_click_now(x, y, key);
    SOURCE.with(|s| s.set(None));
    clicked
}

fn inject_click_now(x: f64, y: f64, key: bool) -> Result<(), String> {
    if key {
        let window = STATE.with(|s| s.borrow().window);
        window_at(window).ok_or("no Viewer")?.resignKeyWindow();
        TAKE_KEY.with(|k| k.set(true));
    }
    let down = inject_mouse(NSEventType::LeftMouseDown, x, y);
    TAKE_KEY.with(|k| k.set(false));
    down?;
    inject_mouse(NSEventType::LeftMouseUp, x, y)
}

/// Tests: one left-button event at a point of the display image, given as
/// fractions of its width and height, handled as if the user made it.
pub(crate) fn inject_mouse(kind: NSEventType, x: f64, y: f64) -> Result<(), String> {
    let (window, content) = STATE.with(|s| {
        let s = s.borrow();
        (s.window, s.content)
    });
    let [cx, cy, cw, ch] = content.ok_or("the Viewer shows no display")?;
    let window = window_at(window).ok_or("no Viewer")?;
    let height = window.contentView().ok_or("no Viewer")?.frame().size.height;
    let at = objc2_foundation::NSPoint::new(cx + x * cw, height - (cy + y * ch));
    let event = NSEvent::mouseEventWithType_location_modifierFlags_timestamp_windowNumber_context_eventNumber_clickCount_pressure(
        kind,
        at,
        objc2_app_kit::NSEventModifierFlags::empty(),
        0.0,
        window.windowNumber(),
        None,
        0,
        1,
        1.0,
    )
    .ok_or("no event")?;
    inject(&event)
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "the debug control hands over the script it parsed; each event kind stores its own copy"
)]
pub(crate) fn inject_key(
    key: TestKey,
    source: Option<Source>,
    script: Option<Script>,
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
        SCRIPT.with(|s| s.borrow_mut().clone_from(&script));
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
    // SAFETY: `NSRange` is `repr(C)` with two `usize` fields, and the encoding
    // names exactly that struct.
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
