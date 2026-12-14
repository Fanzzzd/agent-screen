use super::super::routing::hit_list;
use super::super::stamping::stamp_routing_using;
use crate::mac::cg;
use crate::model::{Rect, WindowTarget};

use objc2_core_graphics::CGWindowListOption;

use serde_json::Value;

#[test]
fn captured_remote_panel_keeps_window_local_coordinates() {
    let fixture: Value = serde_json::from_str(include_str!(
        "../../../../tests/fixtures/remote-panel-click.json"
    ))
    .unwrap();
    let target = |name: &str| WindowTarget {
        pid: i32::try_from(fixture[name]["pid"].as_i64().unwrap()).unwrap(),
        window_id: u32::try_from(fixture[name]["window_id"].as_u64().unwrap()).unwrap(),
    };
    let b = fixture["bounds"].as_array().unwrap();
    let bounds = Rect::new(
        b[0].as_f64().unwrap(),
        b[1].as_f64().unwrap(),
        b[2].as_f64().unwrap(),
        b[3].as_f64().unwrap(),
    );
    let at = (
        fixture["global"][0].as_f64().unwrap(),
        fixture["global"][1].as_f64().unwrap(),
    );
    let window = |target| cg::WindowInfo {
        target,
        owner_name: "Fixture".into(),
        title: String::new(),
        bounds,
        layer: 0,
        alpha: 1.0,
    };
    let remote = window(target("remote"));
    let hits = hit_list(
        vec![window(target("host"))],
        std::slice::from_ref(&remote),
        24,
        25,
        101,
        |_| false,
    );
    let hit = hits.into_iter().find(|h| h.bounds.contains(at)).unwrap();
    assert_eq!(hit.host, target("host"));
    assert_eq!(hit.target, target("remote"));
    let mut fields = Vec::new();
    let mut written_local = None;
    let (resolved, local) = stamp_routing_using(
        at,
        hit.target,
        |id| {
            cg::window_bounds_using(id, Some(hit.target.pid), |option, relative| {
                if option == cg::ALL_BUT_DESKTOP {
                    vec![remote.clone()]
                } else {
                    assert_eq!(option, CGWindowListOption::OptionIncludingWindow);
                    assert_eq!(relative, remote.target.window_id);
                    assert!(fixture["targeted_lookup_bounds"].is_null());
                    Vec::new()
                }
            })
        },
        |field, value| fields.push((field, value)),
        |local| written_local = Some(local),
    );
    assert_eq!(fields, [(40, 6587), (51, 8440), (91, 8440), (92, 8440)]);
    assert_eq!(written_local, Some(local));
    assert_eq!(
        resolved,
        Some(bounds),
        "a matched remote panel must retain its geometry"
    );
    let expected = &fixture["expected_local"];
    assert!((local.0 - expected[0].as_f64().unwrap()).abs() < 0.000_001);
    assert!((local.1 - expected[1].as_f64().unwrap()).abs() < 0.000_001);
}
