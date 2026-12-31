//! Contract tests for shared desktop/phone decoders and validation edge cases.

use super::super::*;
use crate::control::agent::{AIMED_POPUP, Params};
use crate::model::Disposition;
use agent_screen_mcp::protocol::ControlMethod;
use agent_screen_model::access::INSTRUCTION_CHARS;
use serde_json::json;

fn params(value: Value) -> Params {
    match value {
        Value::Object(map) => map,
        other => panic!("expected JSON object, got {other}"),
    }
}

#[test]
fn declining_real_input_is_fine_for_every_element_action() {
    let asked = |real: bool, action| {
        let sent = params(json!({ "realInput": real }));
        real_input_param(&Args::new(&sent), action)
    };
    assert_eq!(asked(false, "focus").unwrap(), Some(false));
    assert_eq!(asked(false, "press").unwrap(), Some(false));
    assert_eq!(asked(true, "press").unwrap(), Some(true));
    assert_eq!(asked(true, "focus").unwrap_err().code, "invalid");
}

#[test]
fn request_help_rejects_blank_reason_and_excess_steps() {
    let blank = params(json!({ "reason": "   ", "steps": ["Sign in"] }));
    let err = request_help_params(&Args::new(&blank)).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert_eq!(err.message, "reason is required");

    let too_many = params(json!({
        "reason": "Need login",
        "steps": ["1", "2", "3", "4", "5", "6"]
    }));
    let err = request_help_params(&Args::new(&too_many)).unwrap_err();
    assert_eq!(err.code, "invalid");

    let non_string = params(json!({ "reason": "Need login", "steps": [1] }));
    let err = request_help_params(&Args::new(&non_string)).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert_eq!(err.message, "steps are strings");
}

#[test]
fn answer_help_requires_and_validates_user_instruction() {
    let missing = params(json!({ "displayId": 7 }));
    let err = answer_help_params(&Args::new(&missing)).unwrap_err();
    assert_eq!(err.code, "invalid");
    assert_eq!(err.message, "userInstruction is required");

    let blank = params(json!({ "displayId": 7, "userInstruction": "   " }));
    let err = answer_help_params(&Args::new(&blank)).unwrap_err();
    assert_eq!(err.code, "invalid");

    let too_long = "a".repeat(INSTRUCTION_CHARS + 1);
    let over = params(json!({ "displayId": 7, "userInstruction": too_long }));
    assert_eq!(
        answer_help_params(&Args::new(&over)).unwrap_err().code,
        "invalid"
    );

    let trimmed = params(json!({ "displayId": 7, "userInstruction": "  go ahead  " }));
    assert_eq!(
        answer_help_params(&Args::new(&trimmed)).unwrap(),
        "go ahead"
    );
}

#[test]
fn request_control_validates_chat_resume_and_ask_uniformly() {
    let to_user = params(json!({
        "userInstruction": "  hold on  ",
        "control": "user"
    }));
    assert_eq!(
        request_control_params(&Args::new(&to_user)).unwrap(),
        RequestControlParams::Chat {
            words: "hold on".into(),
            to_user: true,
        }
    );

    let default_agent = params(json!({ "userInstruction": "continue" }));
    assert_eq!(
        request_control_params(&Args::new(&default_agent)).unwrap(),
        RequestControlParams::Chat {
            words: "continue".into(),
            to_user: false,
        }
    );

    let bad_control = params(json!({
        "userInstruction": "continue",
        "control": "nobody"
    }));
    let err = request_control_params(&Args::new(&bad_control)).unwrap_err();
    assert_eq!(err.message, "control must be agent or user");

    let blank_chat = params(json!({ "userInstruction": "   " }));
    assert_eq!(
        request_control_params(&Args::new(&blank_chat))
            .unwrap_err()
            .code,
        "invalid"
    );

    let missing_signal = params(json!({ "resume": "done" }));
    let err = request_control_params(&Args::new(&missing_signal)).unwrap_err();
    assert_eq!(err.message, "signalId is required with resume");

    let blank_ask = params(json!({ "reason": "   " }));
    let err = request_control_params(&Args::new(&blank_ask)).unwrap_err();
    assert_eq!(err.message, "reason is required");
}

#[test]
fn shared_phone_decoders_handle_phone_keys_open_only_launch_and_region() {
    let recents = params(json!({ "keys": "recents", "viaInputMethod": true }));
    assert_eq!(
        key_text(&Args::new(&recents)).unwrap(),
        ("recents".into(), true)
    );
    // Desktop chord parsing still rejects phone-only key names.
    assert!(key_params(&Args::new(&recents)).is_err());

    let url_only = params(json!({ "open": "https://example.com" }));
    assert_eq!(
        launch_fields(&Args::new(&url_only)),
        LaunchFields {
            app: None,
            open: Some("https://example.com".into()),
        }
    );
    // Desktop launch still requires an app name.
    assert_eq!(
        launch_target_params(&Args::new(&url_only))
            .unwrap_err()
            .message,
        "app is required"
    );

    let valid_region = params(json!({ "region": [10, 20, 110, 220] }));
    assert_eq!(
        region_arg(&Args::new(&valid_region)).unwrap(),
        Some([10.0, 20.0, 110.0, 220.0])
    );
    let null_region = params(json!({ "region": null }));
    assert_eq!(region_arg(&Args::new(&null_region)).unwrap(), None);
    for bad in [
        json!({ "region": [0, 0, 10] }),
        json!({ "region": [0, 0, 10, 10, 1] }),
        json!({ "region": "zoom" }),
    ] {
        let p = params(bad);
        assert_eq!(
            region_arg(&Args::new(&p)).unwrap_err().message,
            "region is [x0, y0, x1, y1]"
        );
    }
}

#[test]
fn set_disposition_and_queue_helpers_preserve_contract() {
    let turn_only = params(json!({ "turn": "done" }));
    assert_eq!(
        set_disposition_params(&Args::new(&turn_only)).unwrap(),
        SetDispositionParams::TurnOnly
    );

    let missing_all = params(json!({ "displayId": 7 }));
    assert_eq!(
        set_disposition_params(&Args::new(&missing_all))
            .unwrap_err()
            .message,
        "disposition, turn, or purpose is required"
    );

    let keep = params(json!({ "windowId": 42, "disposition": "keep" }));
    assert_eq!(
        set_disposition_params(&Args::new(&keep)).unwrap(),
        SetDispositionParams::Disposition {
            window_id: Some(42),
            disposition: Disposition::Keep,
        }
    );

    let op_with_meta = params(json!({
        "displayId": 7,
        "x": 10,
        "y": 20,
        "purpose": "submit",
        "expectSeconds": 5,
        "turn": "free",
        "inSeconds": 3,
        "atStepEnd": true,
        AIMED_POPUP: { "window": 1, "x": 10.0, "y": 20.0 }
    }));
    let op_plain = params(json!({ "displayId": 7, "x": 10, "y": 20 }));
    assert_eq!(
        front_queue_operation(ControlMethod::Click, &Args::new(&op_with_meta)),
        front_queue_operation(ControlMethod::Click, &Args::new(&op_plain))
    );

    // A repeat of a queued click after another screenshot is the same click.
    let mut repeated = op_plain.clone();
    repeated.insert("sawShots".into(), json!([1, 2]));
    assert_eq!(saw_shots_arg(&Args::new(&repeated)), Some(vec![1, 2]));
    assert_eq!(saw_shots_arg(&Args::new(&op_plain)), None);
    assert_eq!(
        front_queue_operation(ControlMethod::Click, &Args::new(&repeated)),
        front_queue_operation(ControlMethod::Click, &Args::new(&op_plain))
    );

    let mut forwarded = Params::new();
    copy_element_click_context(&Args::new(&op_with_meta), &mut forwarded);
    assert_eq!(forwarded.get("purpose"), Some(&json!("submit")));
    assert_eq!(forwarded.get("expectSeconds"), Some(&json!(5)));
    assert!(!forwarded.contains_key("turn"));

    assert!(reset_permissions_confirmed(&Args::new(&params(
        json!({ "confirmed": true })
    ))));
    assert!(!reset_permissions_confirmed(&Args::new(&params(json!({})))));
    assert!(has_phone_arg(&Args::new(&params(
        json!({ "phone": "any" })
    ))));
    assert!(!has_phone_arg(&Args::new(&params(json!({})))));
}

#[test]
fn phone_click_rejects_real_input_and_nonempty_modifiers_before_button() {
    let real_first = params(json!({
        "x": 10,
        "y": 20,
        "realInput": true,
        "modifiers": ["shift"],
        "button": "bogus"
    }));
    assert_eq!(
        phone_click_params(&Args::new(&real_first))
            .unwrap_err()
            .message,
        "real_input doesn't apply to a phone: input already goes straight to it"
    );

    for bad_mods in [json!([" "]), json!([1]), json!(["shift"])] {
        let p = params(json!({
            "x": 10,
            "y": 20,
            "modifiers": bad_mods,
            "button": "bogus"
        }));
        let err = phone_click_params(&Args::new(&p)).unwrap_err();
        assert_eq!(err.code, "invalid");
        assert_eq!(err.message, "a tap on a phone takes no modifiers");
    }

    for ok in [
        json!({ "x": 10, "y": 20 }),
        json!({ "x": 10, "y": 20, "modifiers": [] }),
    ] {
        let p = params(ok);
        let parsed = phone_click_params(&Args::new(&p)).unwrap();
        assert_eq!(parsed.button, crate::mac::input::Button::Left);
        assert_eq!(parsed.count, 1);
        assert!(!parsed.real_input);
    }

    let bad_button = params(json!({ "x": 10, "y": 20, "button": "bogus" }));
    assert_eq!(
        phone_click_params(&Args::new(&bad_button))
            .unwrap_err()
            .message,
        "unknown button bogus"
    );
}

#[test]
fn scope_accepts_integers_and_whole_floats_and_rejects_malformed() {
    let whole_floats = params(json!({ "windowId": 1, "root": 1.0, "maxDepth": 2.0 }));
    let scope = read_scope(&Args::new(&whole_floats)).unwrap();
    assert_eq!((scope.root, scope.max_depth), (Some(1), Some(2)));

    let ints = params(json!({ "windowId": 1, "root": 0, "maxDepth": 3 }));
    let scope = read_scope(&Args::new(&ints)).unwrap();
    assert_eq!((scope.root, scope.max_depth), (Some(0), Some(3)));

    let omitted = params(json!({ "windowId": 1, "root": null }));
    let scope = read_scope(&Args::new(&omitted)).unwrap();
    assert_eq!((scope.root, scope.max_depth), (None, None));

    for bad in [
        json!({ "root": -1.0 }),
        json!({ "maxDepth": 2.5 }),
        json!({ "root": "1" }),
        json!({ "maxDepth": true }),
    ] {
        let p = params(bad);
        assert_eq!(read_scope(&Args::new(&p)).unwrap_err().code, "invalid");
    }
}

#[test]
fn whole_float_seconds_read_like_other_integers() {
    let whole = params(json!({ "expectSeconds": 30.0, "inSeconds": 45.0 }));
    let args = Args::new(&whole);
    assert_eq!(expect_seconds_arg(&args).unwrap(), Some(30));
    let promise = promise_arg(&args, Some(Turn::Free)).unwrap();
    assert_eq!(promise.in_seconds, Some(45));
    for bad in [json!(1.5), json!(-1.0), json!("30"), json!(0.0)] {
        let refused = params(json!({ "expectSeconds": bad }));
        assert!(expect_seconds_arg(&Args::new(&refused)).is_err());
    }
}
