use super::elements::{apply_optional_screenshot, resolve_phone_element};
use crate::control::server::ControlError;
use agent_screen_model::phone_tree::parse_android_xml;
use serde_json::json;

#[test]
fn phone_element_action_rejects_missing_root_before_acting() {
    let xml = r#"<hierarchy><node class="android.widget.Button" text="OK" clickable="true" enabled="true" bounds="[0,0][100,40]" /></hierarchy>"#;
    let tree = parse_android_xml(xml).unwrap();
    let err = resolve_phone_element(&tree, Some(999), 1).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert!(err.message.contains("999"), "{}", err.message);

    let node = resolve_phone_element(&tree, Some(1), 1).unwrap();
    assert_eq!(node.center(), (50.0, 20.0));
    assert_eq!(node.label.as_deref(), Some("OK"));
    assert!(resolve_phone_element(&tree, None, 1).is_ok());
    assert_eq!(
        resolve_phone_element(&tree, None, 999).unwrap_err().code,
        "not_found"
    );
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
