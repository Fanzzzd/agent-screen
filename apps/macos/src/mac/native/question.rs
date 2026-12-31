//! Alerts that ask the user to go ahead.

use std::cell::Cell;

use objc2_app_kit::{NSAlert, NSAlertFirstButtonReturn, NSApplication};
use objc2_foundation::{MainThreadMarker, NSString};

use crate::i18n::t;

#[cfg(debug_assertions)]
thread_local! {
    /// The alert on screen, for tests to read and answer.
    static SHOWN: std::cell::RefCell<Option<objc2::rc::Retained<NSAlert>>> =
        const { std::cell::RefCell::new(None) };
}

thread_local! {
    static ASKING: Cell<bool> = const { Cell::new(false) };
}

/// Ask to go ahead: true when the user picks `go`, false at once while an
/// earlier question is up. The app goes on meanwhile, as the alert's modal
/// loop runs outside any GPUI update.
pub(crate) async fn ask(title: String, text: String, go: &'static str) -> bool {
    if ASKING.replace(true) {
        return false;
    }
    let (answer, answered) = futures::channel::oneshot::channel();
    super::later(move || {
        answer.send(confirm(&title, &text, go)).ok();
    });
    let agreed = answered.await.unwrap_or(false);
    ASKING.set(false);
    agreed
}

/// Ask to go ahead and hold the caller until the user answers: true when
/// they pick `go`.
pub(crate) fn confirm(title: &str, text: &str, go: &str) -> bool {
    let Some(mtm) = MainThreadMarker::new() else {
        return false;
    };
    let alert = NSAlert::new(mtm);
    alert.setMessageText(&NSString::from_str(title));
    alert.setInformativeText(&NSString::from_str(text));
    alert.addButtonWithTitle(&NSString::from_str(go));
    alert.addButtonWithTitle(&NSString::from_str(t("Cancel", "取消")));
    #[expect(
        deprecated,
        reason = "menu bar app must force activation to show a confirmation NSAlert above other apps"
    )]
    NSApplication::sharedApplication(mtm).activateIgnoringOtherApps(true);
    let _modal = crate::mac::hang::Modal::open();
    #[cfg(debug_assertions)]
    SHOWN.set(Some(alert.clone()));
    let chosen = alert.runModal();
    #[cfg(debug_assertions)]
    SHOWN.take();
    chosen == NSAlertFirstButtonReturn
}

/// The alert on screen. `answer` presses its first button, or Cancel.
#[cfg(debug_assertions)]
pub(crate) fn debug_alert(answer: Option<bool>) -> Option<serde_json::Value> {
    use objc2_app_kit::{NSEvent, NSEventModifierFlags, NSEventType};
    use objc2_foundation::NSPoint;

    let mtm = MainThreadMarker::new()?;
    SHOWN.with_borrow(|shown| {
        let alert = shown.as_ref()?;
        if let Some(go) = answer {
            let app = NSApplication::sharedApplication(mtm);
            app.stopModalWithCode(if go {
                NSAlertFirstButtonReturn
            } else {
                objc2_app_kit::NSAlertSecondButtonReturn
            });
            // AppKit ends a modal loop only after its next event.
            if let Some(event) = NSEvent::otherEventWithType_location_modifierFlags_timestamp_windowNumber_context_subtype_data1_data2(
                NSEventType::ApplicationDefined, NSPoint::ZERO, NSEventModifierFlags::empty(), 0.0, 0, None, 0, 0, 0,
            ) {
                app.postEvent_atStart(&event, false);
            }
        }
        Some(serde_json::json!({
            "title": alert.messageText().to_string(),
            "text": alert.informativeText().to_string(),
            "windowId": alert.window().windowNumber(),
        }))
    })
}
