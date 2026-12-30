//! Integer arguments refused at the door when malformed.
//!
//! `Args::int` answers `None` for a key that is absent and for one whose
//! value is not a whole number. Callers read `None` as "absent" and pick a
//! default: every window, the main screen, one click. A malformed value
//! must fail instead, so every request passes this gate before any method
//! reads its arguments.

use super::Params;
use crate::control::server::ControlError;
use serde_json::Value;

/// Keys every method reads with `Args::int`. A present number that is not
/// a whole integer is refused.
const INT_KEYS: &[&str] = &[
    "agoMs",
    "code",
    "command",
    "count",
    "displayId",
    "down",
    "element",
    "failMoves",
    "id",
    "idleMs",
    "injectKey",
    "key",
    "maxDepth",
    "ms",
    "pid",
    "presses",
    "repeat",
    "requestId",
    "root",
    "sawShot",
    "screenId",
    "shift",
    "signalId",
    "waitId",
    "watchMs",
    "windowId",
    "windowPid",
];

/// Keys only a debug method reads with `Args::int`, which other methods
/// read as fractional numbers (`placeWindow`'s `width`): the gate lets
/// them through, and the debug reader's default applies.
#[cfg(test)]
const LOOSE_INT_KEYS: &[&str] = &["height", "width"];

/// The error for the first present integer argument that is a number but
/// not a whole integer a double holds exactly. `null`, a missing key and a
/// whole number such as `3.0` pass.
pub(super) fn malformed_int(p: &Params) -> Option<ControlError> {
    INT_KEYS.iter().find_map(|&key| {
        let value = p.get(key)?;
        let malformed = value.is_number() && whole(value).is_none();
        malformed.then(|| ControlError::invalid(format!("{key} must be an integer")))
    })
}

/// The integer a JSON number holds exactly, matching
/// `crates/mcp/src/tools/args.rs`.
pub(in crate::control) fn whole(value: &Value) -> Option<i64> {
    const EXACT: f64 = 9_007_199_254_740_992.0; // 2^53
    value.as_i64().or_else(|| {
        value
            .as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() <= EXACT)
            .map(|f| {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "a whole number within 2^53 fits an i64"
                )]
                let whole = f as i64;
                whole
            })
    })
}

#[cfg(test)]
mod tests {
    use super::{INT_KEYS, LOOSE_INT_KEYS, malformed_int};
    use serde_json::json;

    fn refused(value: &serde_json::Value) -> Option<String> {
        malformed_int(value.as_object().expect("an object")).map(|e| {
            assert_eq!(e.code, "invalid");
            e.message
        })
    }

    /// `setDisposition` with `windowId: 7.8` and `turn: "done"` would mark
    /// every window on the display done if 7.8 read as absent.
    #[test]
    fn a_fractional_window_id_is_refused() {
        let message = refused(&json!({ "displayId": 1, "windowId": 7.8, "turn": "done" }));
        assert_eq!(message.as_deref(), Some("windowId must be an integer"));
    }

    /// `useDisplay` with `screenId: 999.5` would fall back to the main
    /// screen if 999.5 read as absent.
    #[test]
    fn a_fractional_screen_id_is_refused() {
        let message = refused(&json!({ "screenId": 999.5 }));
        assert_eq!(message.as_deref(), Some("screenId must be an integer"));
    }

    /// `click` with `count: 4.5` would click once if 4.5 read as absent.
    #[test]
    fn a_fractional_click_count_is_refused() {
        let message = refused(&json!({ "displayId": 1, "x": 5.5, "count": 4.5 }));
        assert_eq!(message.as_deref(), Some("count must be an integer"));
    }

    /// Missing, `null` and whole numbers keep their defaults and values;
    /// coordinates and loose keys stay fractional.
    #[test]
    fn missing_null_whole_and_fractional_coordinates_pass() {
        assert_eq!(refused(&json!({})), None);
        assert_eq!(
            refused(&json!({ "screenId": null, "windowId": null })),
            None
        );
        assert_eq!(
            refused(&json!({ "displayId": 3.0, "count": 2, "x": 1.5, "width": 800.5 })),
            None
        );
        assert_eq!(refused(&json!({ "key": "a", "maxDepth": 2 })), None);
    }

    /// A phone's `windowState` with `root: 7.8` or `maxDepth: 2.5` would
    /// drop that traversal limit if the value read as absent.
    #[test]
    fn a_fractional_tree_root_or_depth_is_refused() {
        let message = refused(&json!({ "root": 7.8 }));
        assert_eq!(message.as_deref(), Some("root must be an integer"));
        let message = refused(&json!({ "maxDepth": 2.5 }));
        assert_eq!(message.as_deref(), Some("maxDepth must be an integer"));
    }

    /// Every key the control layer reads with `Args::int` is listed, so a
    /// new one cannot read a malformed value as absent.
    #[test]
    fn every_integer_key_is_gated() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/control");
        let mut stack = vec![root];
        let mut missing = Vec::new();
        while let Some(dir) = stack.pop() {
            for entry in fs_err::read_dir(&dir).expect("readable source dir") {
                let path = entry.expect("a dir entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("tests.rs") {
                    continue;
                }
                let text = fs_err::read_to_string(&path).expect("readable source");
                for part in text.split(".int(\"").skip(1) {
                    let key = part.split('"').next().unwrap_or_default();
                    if !INT_KEYS.contains(&key) && !LOOSE_INT_KEYS.contains(&key) {
                        missing.push(format!("{key} in {}", path.display()));
                    }
                }
            }
        }
        assert!(missing.is_empty(), "add to INT_KEYS: {missing:?}");
    }
}
