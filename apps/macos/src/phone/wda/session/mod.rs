//! WDA sessions: find or create the session id, apply Agent Screen's
//! low-latency settings once per session, switch accessibility snapshot
//! limits, and read the main screen's point scale.

#[cfg(test)]
mod tests;

use super::http::{WdaHttpError, raw_wda_json_pooled, raw_wda_post_pooled};
use super::route::WdaRoute;
use super::state::{HttpConnSlot, SnapshotMode, ensure_route_valid, with_state};
use super::{HTTP_TIMEOUT, PROBE_TIMEOUT};
use idevice::provider::IdeviceProvider;
use serde_json::{Value, json};
use std::time::Duration;

/// Low-depth interactive snapshot limits so `XCUICoordinate` touch/swipe calls do
/// not walk the full `SpringBoard` AX hierarchy (NEVER pass 0: `XCTest` treats 0 as
/// unlimited).
const SNAPSHOT_INTERACTIVE_DEPTH: i32 = 1;
const SNAPSHOT_INTERACTIVE_CHILDREN: i32 = 1;
/// Full-tree snapshot limits temporarily enabled only around `GET /source`.
const SNAPSHOT_FULL_TREE_DEPTH: i32 = 50;
const SNAPSHOT_FULL_TREE_CHILDREN: i32 = i32::MAX;

fn wda_session_settings_payload(route: WdaRoute) -> Value {
    let quality = if matches!(route, WdaRoute::RemoteTcp { .. }) {
        30
    } else {
        35
    };
    json!({
        "settings": {
            "waitForIdleTimeout": 0,
            "animationCoolOffTimeout": 0,
            "maxTypingFrequency": 1000,
            "snapshotMaxDepth": SNAPSHOT_INTERACTIVE_DEPTH,
            "snapshotMaxChildren": SNAPSHOT_INTERACTIVE_CHILDREN,
            "shouldUseCompactResponses": true,
            "mjpegServerFramerate": 60,
            "mjpegScalingFactor": 100,
            "mjpegServerScreenshotQuality": quality,
            "mjpegFixOrientation": false,
        }
    })
}

fn wda_snapshot_limits_payload(mode: SnapshotMode) -> Value {
    let (depth, children) = match mode {
        SnapshotMode::Interactive => (SNAPSHOT_INTERACTIVE_DEPTH, SNAPSHOT_INTERACTIVE_CHILDREN),
        SnapshotMode::FullTree => (SNAPSHOT_FULL_TREE_DEPTH, SNAPSHOT_FULL_TREE_CHILDREN),
    };
    json!({
        "settings": {
            "snapshotMaxDepth": depth,
            "snapshotMaxChildren": children,
        }
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "one call site passes each value it already holds"
)]
pub(super) async fn set_wda_snapshot_mode(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    mode: SnapshotMode,
    timeout: Duration,
) -> Result<bool, WdaHttpError> {
    if sid.is_empty() {
        return Ok(false);
    }
    let payload = wda_snapshot_limits_payload(mode);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/appium/settings"),
        Some(&payload),
        timeout,
    )
    .await?;
    with_state(|st| st.set_snapshot_mode(serial, route, mode));
    Ok(true)
}

pub(super) async fn apply_session_settings_if_needed(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    timeout: Duration,
) -> Result<(), WdaHttpError> {
    if sid.is_empty() {
        return Ok(());
    }
    let already_configured = with_state(|st| st.is_session_configured(serial, route, sid));
    if already_configured {
        return Ok(());
    }
    let payload = wda_session_settings_payload(route);
    raw_wda_post_pooled(
        provider,
        pool,
        port,
        &format!("/session/{sid}/appium/settings"),
        Some(&payload),
        timeout,
    )
    .await?;
    with_state(|st| st.mark_session_configured(serial, route, sid));
    Ok(())
}

pub(super) async fn ensure_session_id(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<String, String> {
    ensure_route_valid(serial, route)?;
    let cached_sid = with_state(|st| st.session(serial, route));
    if let Some(sid) = cached_sid {
        if let Err(err) = apply_session_settings_if_needed(
            serial,
            route,
            provider,
            pool,
            port,
            &sid,
            HTTP_TIMEOUT,
        )
        .await
        {
            tracing::warn!(
                "ios_usb {serial}: failed to apply WDA session settings for cached session {sid}: {err}"
            );
        }
        return Ok(sid);
    }
    match raw_wda_json_pooled(provider, pool, port, "GET", "/status", None, HTTP_TIMEOUT).await {
        Ok(status) => {
            if let Some(sid) = status
                .get("sessionId")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
            {
                let sid = sid.to_string();
                with_state(|st| st.record_session(serial, route, sid.clone()));
                if let Err(err) = apply_session_settings_if_needed(
                    serial,
                    route,
                    provider,
                    pool,
                    port,
                    &sid,
                    HTTP_TIMEOUT,
                )
                .await
                {
                    tracing::warn!(
                        "ios_usb {serial}: failed to apply WDA session settings for status session {sid}: {err}"
                    );
                }
                return Ok(sid);
            }
        }
        Err(err) => {
            tracing::warn!(
                "ios_usb {serial}: GET /status failed while resolving session ({err}); creating fresh WDA session"
            );
        }
    }
    force_new_session_id_with_pool(serial, route, provider, pool, port).await
}

pub(super) async fn force_new_session_id_with_pool(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<String, String> {
    ensure_route_valid(serial, route)?;
    let sid = wda_start_session(provider, pool, port, HTTP_TIMEOUT)
        .await
        .map_err(|e| format!("WDA start_session failed: {e}"))?;
    with_state(|st| st.record_session(serial, route, sid.clone()));
    if let Err(err) =
        apply_session_settings_if_needed(serial, route, provider, pool, port, &sid, HTTP_TIMEOUT)
            .await
    {
        tracing::warn!(
            "ios_usb {serial}: failed to apply WDA session settings for new session {sid}: {err}"
        );
    }
    Ok(sid)
}

pub(super) fn clear_session(serial: &str, route: WdaRoute) {
    with_state(|st| st.clear_session(serial, route));
}

pub(super) async fn wda_scale(
    serial: &str,
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
) -> Result<(f64, f64), WdaHttpError> {
    if let Some((pw, ph, scale)) = with_state(|st| st.metric(serial, route))
        && pw > 0.0
        && ph > 0.0
    {
        return Ok((scale, scale));
    }
    match query_wda_screens(provider, pool, port, PROBE_TIMEOUT).await {
        Ok((pw, ph, scale)) => {
            with_state(|st| st.record_metric(serial, route, (pw, ph, scale)));
            Ok((scale, scale))
        }
        Err(err) => {
            tracing::warn!(
                "ios_usb {serial}: GET /wda/screens failed while resolving point scale: {err}"
            );
            Err(err)
        }
    }
}

fn parse_wda_screens_value(val: &Value) -> Result<(f64, f64, f64), String> {
    let screens = val
        .get("value")
        .and_then(Value::as_array)
        .ok_or_else(|| "/wda/screens missing value array".to_string())?;
    let main = screens
        .iter()
        .find(|entry| entry.get("isMain").and_then(Value::as_bool) == Some(true))
        .ok_or_else(|| "/wda/screens missing main screen (isMain=true)".to_string())?;
    let scale = main
        .get("scale")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing numeric scale".to_string())?;
    let bounds = main
        .get("bounds")
        .ok_or_else(|| "/wda/screens main screen missing bounds".to_string())?;
    let px_w = bounds
        .get("width")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing bounds.width".to_string())?;
    let px_h = bounds
        .get("height")
        .and_then(Value::as_f64)
        .ok_or_else(|| "/wda/screens main screen missing bounds.height".to_string())?;
    if px_w > 0.0 && px_h > 0.0 && (1.0..=4.0).contains(&scale) {
        Ok((px_w / scale, px_h / scale, scale))
    } else {
        Err(format!(
            "/wda/screens out-of-range metrics (width={px_w}, height={px_h}, scale={scale})"
        ))
    }
}

pub(super) async fn query_wda_screens(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<(f64, f64, f64), WdaHttpError> {
    let val =
        raw_wda_json_pooled(provider, pool, port, "GET", "/wda/screens", None, timeout).await?;
    parse_wda_screens_value(&val).map_err(WdaHttpError::other)
}

async fn wda_start_session(
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    timeout: Duration,
) -> Result<String, WdaHttpError> {
    let val = raw_wda_json_pooled(
        provider,
        pool,
        port,
        "POST",
        "/session",
        Some(&json!({ "capabilities": {} })),
        timeout,
    )
    .await?;
    val.get("sessionId")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            val.get("value")
                .and_then(Value::as_object)
                .and_then(|obj| obj.get("sessionId"))
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
        })
        .map(ToOwned::to_owned)
        .ok_or_else(|| WdaHttpError::other("WDA start_session returned no sessionId"))
}
