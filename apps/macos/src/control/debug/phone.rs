use super::{Args, AsyncApp, ControlError, Core, Entity, Value, json, off};
use crate::model::WindowTarget;
use crate::ui::shell;
use std::time::Duration;

fn window_target(p: &Args<'_>) -> Result<Option<WindowTarget>, ControlError> {
    let pid = p
        .int("windowPid")
        .map(i32::try_from)
        .transpose()
        .map_err(|_| ControlError::invalid("windowPid is out of range"))?;
    Ok(pid.map(|pid| WindowTarget {
        pid,
        window_id: u32::try_from(p.int("windowId").unwrap_or(0)).unwrap_or(0),
    }))
}

pub(super) async fn handle(
    core: &Entity<Core>,
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    let result = match method {
        // Test hook: register a synthetic connected phone for isolated tests.
        "debugRegisterPhone" => {
            let id = p
                .string("phoneId")
                .unwrap_or_else(|| "android:test-phone".into());
            let platform = p
                .string("platform")
                .and_then(|s| agent_screen_model::phone::PhonePlatform::parse(&s))
                .unwrap_or(agent_screen_model::phone::PhonePlatform::Android);
            let name = p.string("name").unwrap_or_else(|| "Test Pixel".into());
            let width =
                u32::try_from(p.int("width").unwrap_or(1080).clamp(200, 4000)).unwrap_or(1080);
            let height =
                u32::try_from(p.int("height").unwrap_or(2400).clamp(200, 4000)).unwrap_or(2400);
            let is_physical = p.bool("isPhysical").unwrap_or(true);
            let info = agent_screen_model::phone::PhoneInfo {
                id: id.clone(),
                platform,
                route: agent_screen_model::phone::PhoneRoute::Synthetic,
                name,
                serial: id.clone(),
                os_version: p.string("osVersion").or_else(|| Some("Android 15".into())),
                screen_size: (width, height),
                available: p.bool("available").unwrap_or(true),
                status_note: p.string("statusNote"),
                is_physical,
            };
            // `windowPid` and `windowId`: the phone stands in for a
            // window-backed phone with that window. `failWith`: its every
            // action fails with that reason.
            let window = required!(window_target(p));
            crate::phone::register_test_phone(info, window, p.string("failWith"));
            let discovered = off(cx, crate::phone::discover_all).await;
            let handle = core.update(cx, |c, cx| {
                c.sync_phones_with_grace(discovered, 1, cx);
                c.phones.handle(&id)
            });
            Ok(json!({ "phoneId": id, "displayId": handle }))
        }
        "debugRemovePhone" => {
            let id = p
                .string("phoneId")
                .unwrap_or_else(|| "android:test-phone".into());
            crate::phone::remove_test_phone(&id);
            let discovered = off(cx, crate::phone::discover_all).await;
            core.update(cx, |c, cx| {
                c.sync_phones_with_grace(discovered, 1, cx);
            });
            Ok(json!({ "phoneId": id }))
        }
        "debugIosCd" => {
            let op = p.string("op").unwrap_or_else(|| "status".into());
            let args = p.0.clone();
            let res = off(cx, move || crate::phone::ios_cd::debug_handle(&op, &args)).await;
            res.map_err(ControlError::invalid)
        }
        "debugPhoneViewerPointer" => debug_phone_viewer_pointer(p, cx).await,
        "debugPhoneActions" => {
            let id = p
                .string("phoneId")
                .unwrap_or_else(|| "android:test-phone".into());
            let (actions, keys, direct) = crate::phone::test_phone_record(&id);
            Ok(json!({ "actions": actions, "keys": keys, "direct": direct }))
        }
        "debugAnswerPhone" => Ok(answer_phone(core, p, cx)),
        // Every connected phone as agents see it, the ones Peek shows (one
        // per physical phone), the phone the Viewer shows and Peek's tile
        // widths.
        "debugPhones" => {
            let phones = crate::control::phone::phones_json(core, cx);
            let shown: Vec<String> = core.read_with(cx, |c, _| {
                c.phones.shown().iter().map(|p| p.info.id.clone()).collect()
            });
            let ui = cx.update(|cx| {
                shell::current()
                    .and_then(|shell| shell.upgrade())
                    .map(|shell| shell.read(cx).debug_phones(cx))
                    .unwrap_or_else(|| json!({}))
            });
            let mut out = json!({ "phones": phones, "shown": shown });
            if let (Some(out), Some(ui)) = (out.as_object_mut(), ui.as_object()) {
                out.extend(ui.clone());
            }
            Ok(out)
        }
        // A click on the phone Viewer's control `control` (an element id
        // `debugPhones` lists under `viewerControls`), queued on AppKit's
        // event loop as the user's click arrives. The pointer stays put.
        // Restricted to isolated test instances and synthetic phones so
        // `AGENTSCREEN_DEBUG=1` on a release build can never replay privileged
        // Viewer input against a real phone.
        "debugPhoneViewerClick" => {
            let control = required!(p.require_str("control"));
            cx.update(|cx| {
                shell::current()
                    .and_then(|shell| shell.upgrade())
                    .ok_or_else(|| "no shell".to_string())
                    .and_then(|shell| shell.read(cx).debug_phone_viewer_click(control))
            })
            .map(|()| json!({ "clicked": control }))
            .map_err(ControlError::failed)
        }
        "debugPhoneTakeover" => {
            let id = required!(p.require_str("phoneId"));
            let active = p.flag("active");
            let changed = core.update(cx, |c, cx| {
                if active {
                    c.take_over_phone(id, cx)
                } else {
                    c.hand_back_phone(id, cx)
                }
            });
            Ok(json!({ "changed": changed }))
        }
        _ => return None,
    };
    Some(result)
}

/// `debugPhoneViewerPointer`: synthetic taps, drags, scrolls and control
/// clicks on the phone Viewer, real or synthetic phone. Events are queued
/// on AppKit's loop only and never move the user's pointer.
async fn debug_phone_viewer_pointer(
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    use shell::DebugPointerEvent as Ev;
    let op = p.string("op").unwrap_or_else(|| "tap".into());
    let unit = |key: &str, default: f64| p.number(key).unwrap_or(default).clamp(0.0, 1.0);
    let steps_of = |key: &str, default: i64, lo: i64, hi: i64| {
        u32::try_from(p.int(key).unwrap_or(default).clamp(lo, hi)).unwrap_or(1)
    };
    let send = |cx: &mut AsyncApp, event: Ev| -> Result<[f64; 4], ControlError> {
        cx.update(|cx| {
            shell::current()
                .and_then(|shell| shell.upgrade())
                .ok_or_else(|| "no shell".to_string())
                .and_then(|shell| shell.read(cx).debug_phone_viewer_pointer(&event))
        })
        .map_err(ControlError::failed)
    };
    match op.as_str() {
        "tap" => {
            let (x, y) = (unit("x", 0.5), unit("y", 0.5));
            let screen = send(cx, Ev::Down(x, y))?;
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            send(cx, Ev::Up(x, y))?;
            Ok(json!({ "op": "tap", "posted": 2, "screenRect": screen }))
        }
        "drag" => {
            let (fx, fy) = (unit("fromX", 0.5), unit("fromY", 0.5));
            let (tx, ty) = (unit("toX", 0.5), unit("toY", 0.5));
            let steps = steps_of("steps", 60, 1, 240);
            let interval = steps_of("intervalMs", 16, 1, 100);
            let screen = send(cx, Ev::Down(fx, fy))?;
            for step in 1..=steps {
                cx.background_executor()
                    .timer(Duration::from_millis(u64::from(interval)))
                    .await;
                let t = f64::from(step) / f64::from(steps);
                send(cx, Ev::Drag(fx + (tx - fx) * t, fy + (ty - fy) * t))?;
            }
            cx.background_executor()
                .timer(Duration::from_millis(u64::from(interval)))
                .await;
            send(cx, Ev::Up(tx, ty))?;
            Ok(json!({ "op": "drag", "posted": steps + 2, "screenRect": screen }))
        }
        "scroll" => {
            let (x, y) = (unit("x", 0.5), unit("y", 0.5));
            let dx = p.number("deltaX").unwrap_or(0.0);
            let dy = p.number("deltaY").unwrap_or(-40.0);
            let count = steps_of("count", 20, 1, 120);
            let interval = steps_of("intervalMs", 20, 4, 100);
            let mut screen = [0.0; 4];
            for i in 0..count {
                if i > 0 {
                    cx.background_executor()
                        .timer(Duration::from_millis(u64::from(interval)))
                        .await;
                }
                // NSEvent scroll phases: 1 began, 2 changed, 4 ended.
                let phase = if i == 0 {
                    1
                } else if i + 1 == count {
                    4
                } else {
                    2
                };
                screen = send(
                    cx,
                    Ev::Scroll {
                        x,
                        y,
                        dx,
                        dy,
                        phase,
                    },
                )?;
            }
            Ok(json!({ "op": "scroll", "posted": count, "screenRect": screen }))
        }
        "click" => {
            let control = p.string("control").unwrap_or_default();
            send(cx, Ev::Click(control.clone()))?;
            Ok(json!({ "op": "click", "control": control }))
        }
        other => Err(ControlError::invalid(format!(
            "op is tap, drag, scroll or click, not {other}"
        ))),
    }
}

fn answer_phone(core: &Entity<Core>, p: &Args<'_>, cx: &mut AsyncApp) -> Value {
    let allow = p.bool("allow").unwrap_or(true);
    let req_id = p
        .int("requestId")
        .map(|v| u64::try_from(v).unwrap_or(u64::MAX))
        .or_else(|| core.read_with(cx, |c, _| c.phones.front_request().map(|r| r.id)));
    let answered = req_id.and_then(|id| {
        core.update(cx, |c, cx| {
            if c.catalog.lookups.contains_key(&id)
                && agent_screen_mcp::endpoint::instance().as_deref() != Some("e2e")
            {
                return None;
            }
            c.answer_phone_access(id, allow, cx)
        })
    });

    json!({"answered":answered.is_some(),"phoneId":answered})
}
