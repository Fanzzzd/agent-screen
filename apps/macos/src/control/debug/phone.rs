use super::{Args, AsyncApp, ControlError, Core, Entity, Value, json, off};
use crate::model::WindowTarget;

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
            let width = p.int("width").unwrap_or(1080).clamp(200, 4000) as u32;
            let height = p.int("height").unwrap_or(2400).clamp(200, 4000) as u32;
            let is_physical = p.bool("isPhysical").unwrap_or(true);
            let info = agent_screen_model::phone::PhoneInfo {
                id: id.clone(),
                platform,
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
            let window = p.int("windowPid").map(|pid| WindowTarget {
                pid: pid as i32,
                window_id: p.int("windowId").unwrap_or(0) as u32,
            });
            crate::phone::register_test_phone(info, window, p.string("failWith"));
            let discovered = off(cx, crate::phone::discover_all).await;
            let handle = core.update(cx, |c, cx| {
                c.sync_phones(discovered, cx);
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
                c.sync_phones(discovered, cx);
            });
            Ok(json!({ "phoneId": id }))
        }
        "debugPhoneActions" => {
            let id = p
                .string("phoneId")
                .unwrap_or_else(|| "android:test-phone".into());
            let (actions, keys, direct) = crate::phone::test_phone_record(&id);
            Ok(json!({ "actions": actions, "keys": keys, "direct": direct }))
        }
        "debugAnswerPhone" => {
            let allow = p.bool("allow").unwrap_or(true);
            let req_id = p
                .int("requestId")
                .map(|v| v as u64)
                .or_else(|| core.read_with(cx, |c, _| c.phones.front_request().map(|r| r.id)));
            let answered =
                req_id.and_then(|id| core.update(cx, |c, cx| c.answer_phone_access(id, allow, cx)));
            Ok(json!({ "answered": answered.is_some(), "phoneId": answered }))
        }
        // Every connected phone as agents see it, the ones Peek shows (one
        // per physical phone), the phone the Viewer shows and Peek's tile
        // widths.
        "debugPhones" => {
            let phones = crate::control::phone::phones_json(core, cx);
            let shown: Vec<String> = core.read_with(cx, |c, _| {
                c.phones.shown().iter().map(|p| p.info.id.clone()).collect()
            });
            let ui = cx.update(|cx| {
                crate::ui::shell::current()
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
            let control = p.string("control").unwrap_or_default();
            cx.update(|cx| {
                crate::ui::shell::current()
                    .and_then(|shell| shell.upgrade())
                    .ok_or_else(|| "no shell".to_string())
                    .and_then(|shell| shell.read(cx).debug_phone_viewer_click(&control))
            })
            .map(|()| json!({ "clicked": control }))
            .map_err(ControlError::failed)
        }
        "debugPhoneTakeover" => {
            let id = p.string("phoneId").unwrap_or_default();
            let active = p.flag("active");
            let changed = core.update(cx, |c, cx| {
                if active {
                    c.take_over_phone(&id, cx)
                } else {
                    c.hand_back_phone(&id, cx)
                }
            });
            Ok(json!({ "changed": changed }))
        }
        _ => return None,
    };
    Some(result)
}
