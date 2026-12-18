use super::super::mouse::record_hit;
use super::super::routing::Hit;
use crate::mac::click_diagnostics as diagnostics;
use crate::mac::click_diagnostics::{Click, Phase};
use crate::model::{Rect, WindowTarget};

use serde_json::json;

#[test]
fn real_hit_observer_records_only_routing_metadata() {
    let target = WindowTarget {
        pid: 12,
        window_id: 34,
    };
    let hit = Hit {
        target,
        host: target,
        bounds: Rect::new(4680.0, -1981.0, 497.0, 182.0),
        layer: 8,
        content: None,
    };
    let rows = diagnostics::tests::capture(|| {
        diagnostics::within(Click::when(false), Phase::Down, || record_hit(Some(hit)));
        diagnostics::within(Click::when(true), Phase::Down, || record_hit(Some(hit)));
    });
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["target"], json!({"pid": 12, "window_id": 34}));
    assert_eq!(rows[0]["layer"], 8);
    assert_eq!(rows[0]["bounds"], json!([4680.0, -1981.0, 497.0, 182.0]));
    assert!(rows[0]["uptime_us"].is_u64());
    assert_eq!(rows[0].as_object().unwrap().len(), 9);
    for key in ["text", "value", "title", "owner_name", "keys", "screenshot"] {
        assert!(rows[0].get(key).is_none());
    }
}
