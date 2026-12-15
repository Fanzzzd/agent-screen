//! Test surfaces: `debugPassthrough`, `debugPassthroughEnd`'s resize and
//! `debugShow passthrough-cursor`.

use super::effects::point_json;
use super::publish::VIEWER;
use super::{Stats, enabled, layer, shared, tap};
use crate::model::Rect;
use agent_screen_model::passthrough::{Point, State};
use serde_json::{Value, json};
use std::time::Duration;

fn rect_json(r: Rect) -> Value {
    json!([r.x, r.y, r.width, r.height])
}

/// `debugShow passthrough-cursor`: draw the cursor layer at `at`, global
/// top-left points, for `ms`, with Passthrough off.
pub(crate) fn preview_cursor(at: (f64, f64), ms: u64) {
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    layer::draw(Some(Point::new(at.0, at.1)), mtm);
    crate::mac::native::main_after(Duration::from_millis(ms), move || {
        if !shared().state.is_on()
            && let Some(mtm) = objc2::MainThreadMarker::new()
        {
            layer::draw(None, mtm);
        }
    });
}

/// The latency samples' quantile `q`, sorted ascending.
fn quantile(sorted: &[f64], q: f64) -> Option<f64> {
    let last = sorted.len().checked_sub(1)?;
    let at = crate::num::round_usize(f64::from(u32::try_from(last).unwrap_or(u32::MAX)) * q);
    sorted.get(at.min(last)).copied()
}

/// `debugPassthrough`: the state, what the layer drew, and the measures
/// since the last `reset`.
pub(crate) fn debug(action: Option<&str>) -> Value {
    let picture = shared().viewer.picture();
    let viewer_frame = picture
        .and_then(|p| crate::mac::cg::viewer_window(p.window, None))
        .map(|hit| hit.0);
    let mut s = shared();
    if action == Some("reset") {
        let since = match s.state {
            State::On { drawn, .. } => s.display_point.map(|d| (drawn, d)),
            State::Off => None,
        };
        s.stats = Stats {
            enters: s.stats.enters,
            since,
            ..Stats::default()
        };
    }
    let display_bounds = s.viewer.picture().map(|p| (s.bounds)(p.display));
    let native = s
        .viewer
        .picture()
        .zip(display_bounds)
        .map(|(p, d)| p.native_geometry(d));
    let drawn = match s.state {
        State::On { drawn, .. } => Some(drawn),
        State::Off => None,
    };
    let layer = *layer::DRAWN.lock();
    let mut latency = s.stats.latency_ms.clone();
    latency.sort_by(f64::total_cmp);
    let displays: Vec<Value> = crate::mac::cg::active_displays()
        .into_iter()
        .map(|id| {
            json!({
                "id": id,
                "bounds": rect_json(crate::mac::cg::display_bounds(id)),
                "closet": crate::mac::cg::is_closet(id),
                "agent": crate::mac::cg::is_agent_screen(id),
                "ours": s.viewer.displays().contains_key(&id),
            })
        })
        .collect();
    #[expect(
        deprecated,
        reason = "the only call that says whether the cursor shows"
    )]
    let visible = objc2_core_graphics::CGCursorIsVisible();
    json!({
        "enabled": enabled(),
        "tap": tap::tap_on(),
        "taps": crate::mac::ready::order(),
        "aheadOfPrivatePress": super::ahead_of_private_press(),
        "state": if s.state.is_on() { "on" } else { "off" },
        "display": s.state.display(),
        "holder": format!("{:?}", s.viewer.holder()),
        "drawn": drawn.map(point_json),
        "displayPoint": s.display_point.map(point_json),
        "picture": s.viewer.picture().map(|p| rect_json(p.rect())),
        "viewerFrame": viewer_frame.map(rect_json),
        "nativePicture": native.map(|g| rect_json(g.picture)),
        "nativeBounds": native.map(|g| rect_json(g.display)),
        "displayBounds": display_bounds.map(rect_json),
        "hidden": s.hidden,
        "disassociated": s.disassociated,
        "enters": s.stats.enters,
        "lastEnter": s.stats.last_enter,
        "lastDecline": s.stats.last_decline,
        "enterLayer": s.stats.enter_layer.map(point_json),
        "leaves": s.stats.leaves,
        "layer": {
            "at": layer.at.map(point_json),
            "hot": [layer.hot.0, layer.hot.1],
            "size": [layer.size.0, layer.size.1],
            "scale": layer.scale,
            "seedChanges": s.stats.seed_changes,
        },
        "delta": [s.stats.delta.0, s.stats.delta.1],
        "deltaEvents": s.stats.delta_events,
        "absoluteEvents": s.stats.absolute_events,
        "since": s.stats.since.map(|(d, p)| json!({ "drawn": point_json(d), "displayPoint": point_json(p) })),
        "displayMin": s.stats.display_min.map(point_json),
        "displayMax": s.stats.display_max.map(point_json),
        "latencyMs": {
            "count": latency.len(),
            "p50": quantile(&latency, 0.5),
            "p95": quantile(&latency, 0.95),
            "max": latency.last(),
        },
        "displays": displays,
        "cursorVisible": visible,
    })
}

/// `debugPassthroughEnd` with `resize`: the Viewer's size, its top-left
/// corner kept, for the speed measure at several picture scales.
pub(crate) fn debug_resize(width: f64, height: f64) -> Result<(), String> {
    let window = VIEWER.with(std::cell::Cell::get);
    if window == 0 {
        return Err("the Viewer has no window yet".into());
    }
    // SAFETY: a non-zero `window` is the address `publish_picture` stored from a live `&NSWindow` on this, the main
    // thread. The Viewer window lives as long as the app.
    let window = unsafe { &*(window as *const objc2_app_kit::NSWindow) };
    let f = window.frame();
    let top = f.origin.y + f.size.height;
    // After the GPUI update this runs in: a GPUI window resized inside one
    // never hears of it, and kept laying the picture out at its old size.
    crate::mac::native::set_frame_later(
        window,
        objc2_foundation::NSRect::new(
            objc2_foundation::NSPoint::new(f.origin.x, top - height),
            objc2_foundation::NSSize::new(width, height),
        ),
    );
    Ok(())
}
