use super::DebugArgs;
use crate::control::agent::Params;
use crate::control::server::ControlError;
use serde_json::json;

fn params(value: &serde_json::Value) -> Params {
    value.as_object().cloned().unwrap()
}

fn message(error: ControlError) -> String {
    assert_eq!(error.code, "invalid");
    error.message
}

#[test]
fn a_present_string_and_integer_are_returned() {
    let p = params(&json!({ "name": "x", "pid": 7, "float": 7.0 }));
    assert_eq!(DebugArgs::new(&p).require_str("name").unwrap(), "x");
    assert_eq!(DebugArgs::new(&p).require_int("pid").unwrap(), 7);
    assert_eq!(DebugArgs::new(&p).require_int("float").unwrap(), 7);
}

#[test]
fn a_missing_empty_or_mistyped_string_is_an_error() {
    let p = params(&json!({ "empty": "", "number": 3 }));
    for key in ["absent", "empty", "number"] {
        let error = DebugArgs::new(&p).require_str(key).unwrap_err();
        assert_eq!(message(error), format!("{key} must be a non-empty string"));
    }
}

#[test]
fn a_missing_or_mistyped_integer_is_an_error() {
    let p = params(&json!({ "text": "7", "null": null, "frac": 7.8, "neg_frac": -1.2 }));
    for key in ["absent", "text", "null", "frac", "neg_frac"] {
        let error = DebugArgs::new(&p).require_int(key).unwrap_err();
        assert_eq!(message(error), format!("{key} must be an integer"));
    }
    assert_eq!(DebugArgs::new(&p).int("frac"), None);
    assert_eq!(DebugArgs::new(&p).int("neg_frac"), None);
}
