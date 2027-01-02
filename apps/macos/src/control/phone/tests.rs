use super::elements::{apply_optional_screenshot, element_error, interrupted};
use crate::control::server::ControlError;
use agent_screen_model::phone::{ElementError, PhoneInfo, PhonePlatform, PhoneRoute};
use serde_json::json;

#[test]
fn only_a_usb_iphone_still_there_can_get_ready_after_the_answer() {
    let info = |route, platform, available| PhoneInfo {
        id: "phone".into(),
        serial: "phone".into(),
        platform,
        route,
        name: "Phone".into(),
        available,
        is_physical: true,
        os_version: None,
        status_note: None,
        screen_size: (0, 0),
    };
    let iphone = info(PhoneRoute::IosCoreDevice, PhonePlatform::IosUsb, false);
    assert!(super::ready(&iphone, false) && !super::ready(&iphone, true));
    let android = |available| info(PhoneRoute::Adb, PhonePlatform::Android, available);
    assert!(super::ready(&android(true), false) && !super::ready(&android(false), false));
}

#[test]
fn phone_element_errors_distinguish_refusal_from_interrupted_typing() {
    let err = element_error(ElementError::InvalidRoot(999));
    assert_eq!(err.code, "invalid");
    assert!(err.message.contains("999"), "{}", err.message);

    assert_eq!(element_error(ElementError::Missing(999)).code, "not_found");
    let stale = element_error(ElementError::Stale(1));
    assert_eq!((stale.code, stale.sent), ("stale_element", Some(false)));
    let interrupted = interrupted();
    assert_eq!((interrupted.code, interrupted.sent), ("failed", Some(true)));
    assert!(interrupted.message.contains("Tapped"));
}

#[test]
fn optional_window_state_screenshot_propagates_lifetime_and_ownership_errors() {
    for err in [
        ControlError::ended_for("phone ended in current session", true),
        ControlError::ended_for("phone ended in earlier session", false),
        ControlError::invalid("phone is attached to another agent session"),
        ControlError::failed("phone is not ready"),
    ] {
        let expected_code = err.code;
        let mut out = json!({ "tree": "[1] button" });
        let returned = apply_optional_screenshot(&mut out, Err(err)).unwrap_err();
        assert_eq!(returned.code, expected_code);
        assert!(out.get("data").is_none());
    }
}

#[test]
fn optional_window_state_screenshot_omits_only_ordinary_capture_failure() {
    let mut out = json!({ "tree": "[1] button" });
    apply_optional_screenshot(&mut out, Ok(Err("adb screencap timed out".into()))).unwrap();
    assert!(out.get("data").is_none());
    assert!(out.get("mimeType").is_none());

    apply_optional_screenshot(
        &mut out,
        Ok(Ok(json!({ "data": "png-bytes", "mimeType": "image/png" }))),
    )
    .unwrap();
    assert_eq!(out["data"], "png-bytes");
    assert_eq!(out["mimeType"], "image/png");
}
