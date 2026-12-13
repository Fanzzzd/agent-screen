//! The `PhoneDriver` adapter for WDA-routed iPhones: screenshots, actions
//! and setup, each retried once on a stale WDA session.

mod tree;

use tree::ui_tree_target;
#[cfg(test)]
mod tests;

use super::commands::{
    toggle_lock_or_wake, unlock_wda, wda_double_tap, wda_press_button, wda_screenshot,
    wda_send_keys, wda_swipe, wda_tap, wda_touch_and_hold,
};
use super::http::{WdaHttpError, is_wda_locked_error, raw_wda_json_pooled, raw_wda_post_pooled};
use super::route::{WdaRoute, resolve_provider, resolve_wda_route};
use super::session::{clear_session, ensure_session_id, force_new_session_id_with_pool, wda_scale};
use super::state::{HttpConnSlot, http_conn_slot};
use super::{HTTP_TIMEOUT, WdaTarget, invalidate_probe, runner};
use crate::phone::driver::{Changed, PhoneDriver, PhoneError};
use crate::phone::runtime::rt;
use crate::phone::setup::{SetupAction, SetupPlan, plan_for_ios_wda};
use crate::phone::{ActionOutput, DirectInput, PhoneAction, PhoneShot, frame};
use agent_screen_model::phone::{PhoneId, PhoneInfo, PhoneKey, wda_type_timeout};
use agent_screen_model::phone_caps::{PhoneCaps, WdaKey, base_caps, ios_edge_back_path, wda_key};
use agent_screen_model::phone_tree::PhoneTree;
use idevice::IdeviceService;
use idevice::provider::IdeviceProvider;
use idevice::services::installation_proxy::InstallationProxyClient;
use serde_json::{Value, json};
use std::time::Duration;

/// The error an agent sees when WDA refuses or fails a capture or action.
fn format_wda_capture_err(err: impl std::fmt::Display) -> String {
    let msg = err.to_string();
    if is_wda_locked_error(&msg) {
        "iPhone is locked. Unlock your iPhone (or enable Settings -> Developer -> Enable UI Automation) to capture screenshots and send input."
            .to_string()
    } else {
        format!("WDA screenshot failed: {msg}")
    }
}

/// Capture a PNG screenshot from a WDA-routed USB or remote TCP iPhone.
fn capture_target(target: &WdaTarget) -> Result<PhoneShot, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let sid = ensure_session_id(serial, route, &*provider, pool.as_ref(), ports.http).await?;
        let png = match wda_screenshot(
            &*provider,
            pool.as_ref(),
            ports.http,
            Some(&sid),
            HTTP_TIMEOUT,
        )
        .await
        {
            Ok(bytes) => bytes,
            Err(first_err) => {
                if first_err.is_code_41() || first_err.timed_out {
                    return Err(format_wda_capture_err(first_err));
                }
                log::warn!(
                    "ios_usb {serial}: WDA screenshot failed on session {sid} ({first_err}); clearing session and retrying once"
                );
                clear_session(serial, route);
                let fresh = force_new_session_id_with_pool(
                    serial,
                    route,
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                )
                .await?;
                wda_screenshot(
                    &*provider,
                    pool.as_ref(),
                    ports.http,
                    Some(&fresh),
                    HTTP_TIMEOUT,
                )
                .await
                .map_err(format_wda_capture_err)?
            }
        };
        let (width, height) =
            frame::png_dimensions(&png).ok_or_else(|| "invalid PNG from WDA".to_string())?;
        Ok(PhoneShot { png, width, height })
    })
}

/// An action's note for the agent and, for `ListApps`, the installed apps.
type ActionNote = (Option<String>, Option<Vec<String>>);

async fn perform_action_once(
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    info: &PhoneInfo,
    action: &PhoneAction,
) -> Result<ActionNote, WdaHttpError> {
    let serial = &info.serial;
    match action {
        PhoneAction::Tap((px, py)) => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            wda_tap(provider, pool, port, sid, px / sx, py / sy, HTTP_TIMEOUT)
                .await
                .map(|()| (None, None))
        }
        PhoneAction::DoubleTap((px, py)) => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            wda_double_tap(provider, pool, port, sid, px / sx, py / sy, HTTP_TIMEOUT)
                .await
                .map(|()| (None, None))
        }
        PhoneAction::LongPress {
            at: (px, py),
            duration_ms,
        } => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let duration_ms = duration_ms.unwrap_or(600).clamp(150, 5000);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(duration_ms.saturating_add(5000)));
            wda_touch_and_hold(
                provider,
                pool,
                port,
                sid,
                px / sx,
                py / sy,
                duration_ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        PhoneAction::Swipe {
            from: (sx1, sy1),
            to: (sx2, sy2),
            duration_ms,
        } => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let duration_ms = duration_ms.unwrap_or(300).clamp(50, 5000);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(duration_ms.saturating_add(5000)));
            wda_swipe(
                provider,
                pool,
                port,
                sid,
                (sx1 / sx, sy1 / sy),
                (sx2 / sx, sy2 / sy),
                duration_ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        PhoneAction::Scroll(scroll) => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (start, end, ms) = scroll.to_swipe(3, info.screen_size);
            let timeout = HTTP_TIMEOUT.max(Duration::from_millis(ms.saturating_add(5000)));
            wda_swipe(
                provider,
                pool,
                port,
                sid,
                (start.0 / sx, start.1 / sy),
                (end.0 / sx, end.1 / sy),
                ms,
                timeout,
            )
            .await
            .map(|()| (None, None))
        }
        PhoneAction::Type(text) => {
            if text.is_empty() {
                return Ok((None, None));
            }
            let timeout = wda_type_timeout(text.chars().count());
            wda_send_keys(provider, pool, port, sid, text, timeout)
                .await
                .map(|()| (None, None))
        }
        PhoneAction::Key(key) => perform_key(route, provider, pool, port, sid, info, *key).await,
        PhoneAction::LaunchApp(bundle) => raw_wda_json_pooled(
            provider,
            pool,
            port,
            "POST",
            &format!("/session/{sid}/wda/apps/launch"),
            Some(&json!({ "bundleId": bundle })),
            HTTP_TIMEOUT,
        )
        .await
        .map(|_| (Some(format!("launched {bundle}")), None)),
        PhoneAction::OpenUrl(url) => raw_wda_post_pooled(
            provider,
            pool,
            port,
            &format!("/session/{sid}/url"),
            Some(&json!({ "url": url })),
            HTTP_TIMEOUT,
        )
        .await
        .map(|()| (Some(format!("opened {url}")), None)),
        PhoneAction::ListApps => Ok((None, None)),
    }
}

/// A hardware button, lock toggle, key sequence or edge-back swipe.
async fn perform_key(
    route: WdaRoute,
    provider: &dyn IdeviceProvider,
    pool: Option<&HttpConnSlot>,
    port: u16,
    sid: &str,
    info: &PhoneInfo,
    key: PhoneKey,
) -> Result<ActionNote, WdaHttpError> {
    let serial = &info.serial;
    match wda_key(key) {
        Some(WdaKey::Button(btn)) => wda_press_button(provider, pool, port, sid, btn, HTTP_TIMEOUT)
            .await
            .map(|()| (None, None)),
        Some(WdaKey::ToggleLock) => toggle_lock_or_wake(provider, pool, port, HTTP_TIMEOUT)
            .await
            .map(|()| (None, None)),
        Some(WdaKey::Lock) => {
            raw_wda_post_pooled(provider, pool, port, "/wda/lock", None, HTTP_TIMEOUT)
                .await
                .map(|()| (None, None))
        }
        Some(WdaKey::Unlock) => unlock_wda(provider, pool, port, HTTP_TIMEOUT)
            .await
            .map(|()| (None, None)),
        Some(WdaKey::Keys(seq)) => wda_send_keys(provider, pool, port, sid, seq, HTTP_TIMEOUT)
            .await
            .map(|()| (None, None)),
        Some(WdaKey::EdgeBack) => {
            let (sx, sy) = wda_scale(serial, route, provider, pool, port).await?;
            let (start, end) = ios_edge_back_path(info.screen_size);
            wda_swipe(
                provider,
                pool,
                port,
                sid,
                (start.0 / sx, start.1 / sy),
                (end.0 / sx, end.1 / sy),
                240,
                HTTP_TIMEOUT,
            )
            .await
            .map(|()| (Some("Performed iOS edge-back swipe.".into()), None))
        }
        None => Err(WdaHttpError::other(format!(
            "key '{}' is not supported on physical iOS over WDA",
            key.as_str()
        ))),
    }
}

/// Execute an action on a WDA-routed iPhone without taking the post-action
/// screenshot (owned by `hub::perform`).
fn perform_action(
    target: &WdaTarget,
    info: &PhoneInfo,
    action: &PhoneAction,
) -> Result<ActionOutput, String> {
    let serial = target.serial();
    let route = resolve_wda_route(target);

    let (note, apps) = if let PhoneAction::Type(text) = action
        && text.is_empty()
    {
        (None, None)
    } else if *action == PhoneAction::ListApps {
        list_apps(serial, route)?
    } else {
        perform_via_wda(serial, route, info, action)?
    };

    Ok(ActionOutput {
        note,
        apps,
        shot: None,
    })
}

/// The user apps installed on a USB iPhone; remote endpoints cannot list.
fn list_apps(serial: &str, route: WdaRoute) -> Result<ActionNote, String> {
    rt().block_on(async {
        if matches!(route, WdaRoute::Usbmux { .. }) {
            let (provider, _) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
            match InstallationProxyClient::connect(&*provider).await {
                Ok(mut proxy) => match proxy.get_apps(Some("User"), None).await {
                    Ok(map) => {
                        let mut ids: Vec<String> = map.into_keys().collect();
                        ids.sort();
                        Ok((None, Some(ids)))
                    }
                    Err(e) => Err(format!("installation_proxy list failed: {e}")),
                },
                Err(err) => {
                    log::warn!(
                        "ios_usb {serial}: installation_proxy connect failed while listing apps: {err}"
                    );
                    Ok((
                        Some("Unlock and trust this iPhone to list installed apps.".into()),
                        Some(Vec::new()),
                    ))
                }
            }
        } else {
            Ok((
                Some("App listing requires USB pairing; pass a bundle ID to launch.".into()),
                Some(Vec::new()),
            ))
        }
    })
}

/// The `PhoneDriver` for `IosWda` and `IosWdaEndpoint` phones.
pub(crate) struct IosWdaDriver;

impl PhoneDriver for IosWdaDriver {
    fn discover(&self) -> Vec<PhoneInfo> {
        // USB iPhones come from `phone::ios_usb::discover` and remote
        // endpoints from `phone::remote`; this route discovers nothing itself.
        Vec::new()
    }

    fn caps(&self, info: &PhoneInfo) -> PhoneCaps {
        base_caps(info.route)
    }

    fn setup(&self, info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
        plan_for_ios_wda(info, retrying)
    }

    fn run_setup(
        &self,
        info: &PhoneInfo,
        action: SetupAction,
        changed: Changed,
    ) -> Result<(), PhoneError> {
        match action {
            SetupAction::StartWda => {
                let target = WdaTarget::from_info(info).ok_or_else(|| {
                    PhoneError::unsupported("WDA setup is only available on WDA-routed iPhones")
                })?;
                runner::start_async(target, move || changed());
                Ok(())
            }
            SetupAction::Retry => {
                invalidate_probe(&info.serial);
                if info.route.is_remote() {
                    crate::phone::remote::retry_endpoint(&info.id);
                }
                changed();
                Ok(())
            }
            SetupAction::RetryEndpoint => {
                crate::phone::remote::retry_endpoint(&info.id);
                changed();
                Ok(())
            }
            SetupAction::OpenMirroring => crate::phone::ios_mirroring::run_open_app_setup(changed),
            _ => Err(PhoneError::unsupported(
                "setup action does not apply to USB iPhone WDA",
            )),
        }
    }

    fn capture(&self, info: &PhoneInfo) -> Result<PhoneShot, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA capture is only available on WDA-routed iPhones")
        })?;
        capture_target(&target).map_err(PhoneError::failed)
    }

    fn ui_tree(&self, info: &PhoneInfo) -> Result<PhoneTree, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA element tree is only available on WDA-routed iPhones")
        })?;
        ui_tree_target(&target).map_err(PhoneError::failed)
    }

    fn perform(&self, info: &PhoneInfo, action: &PhoneAction) -> Result<ActionOutput, PhoneError> {
        let target = WdaTarget::from_info(info).ok_or_else(|| {
            PhoneError::unsupported("WDA actions are only available on WDA-routed iPhones")
        })?;
        perform_action(&target, info, action).map_err(PhoneError::failed)
    }

    fn live_input(&self, _info: &PhoneInfo, _input: DirectInput) -> Result<(), PhoneError> {
        Err(PhoneError::unsupported(
            "WebDriverAgent does not support live pointer streaming",
        ))
    }

    fn release(&self, id: &PhoneId) {
        if let Some(serial) = id.strip_prefix("ios-usb:") {
            super::stop_tunnels(serial);
        }
    }

    fn disconnect(&self, id: &PhoneId) {
        if let Some(serial) = id.strip_prefix("ios-usb:") {
            runner::stop_for_device(serial);
            super::stop_tunnels(serial);
        }
    }

    fn debug(&self) -> Value {
        runner::debug_state()
    }
}

fn perform_via_wda(
    serial: &str,
    route: WdaRoute,
    info: &PhoneInfo,
    action: &PhoneAction,
) -> Result<ActionNote, String> {
    rt().block_on(async {
        let (provider, ports) = resolve_provider(serial, route, HTTP_TIMEOUT).await?;
        let pool = http_conn_slot(serial, route, ports.http);
        let mut attempt = 0u8;
        loop {
            let sid = if attempt == 0 {
                ensure_session_id(serial, route, &*provider, pool.as_ref(), ports.http).await?
            } else {
                force_new_session_id_with_pool(serial, route, &*provider, pool.as_ref(), ports.http)
                    .await?
            };
            match perform_action_once(
                route,
                &*provider,
                pool.as_ref(),
                ports.http,
                &sid,
                info,
                action,
            )
            .await
            {
                Ok(out) => return Ok(out),
                Err(err) => {
                    if err.is_code_41() {
                        return Err(format_wda_capture_err(err));
                    }
                    if err.is_stale_session() && attempt == 0 {
                        log::warn!(
                            "ios_usb {serial}: WDA action {:?} failed with stale session {sid} ({err}); recreating session and retrying once",
                            action.kind()
                        );
                        attempt += 1;
                        clear_session(serial, route);
                        continue;
                    }
                    if err.is_stale_session() {
                        clear_session(serial, route);
                    }
                    return Err(err.message);
                }
            }
        }
    })
}
