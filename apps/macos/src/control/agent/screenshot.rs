//! Display captures, screenshot coordinates, and recording commands.

use super::Args;
use super::displays::changes::{SettleFor, settle_display, wait_until_still};
use super::displays::lifetime::{acting_display, display};
use super::input::popups::{ShotStart, add_popup_note, remember_shot};
use super::user_display::{display_binding, display_size, live_user_display_guard};
use super::windows::strays::add_strayed;
use crate::control::server::ControlError;
use crate::core::Core;
use crate::mac::{screenshot as capture, windows};
use crate::model::{DEFAULT_SIZE, DisplayId, Rect, shot_scale};
use base64::Engine;
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};

pub(super) struct EncodedShot {
    data: String,
    mime_type: &'static str,
    width: usize,
    height: usize,
}

impl EncodedShot {
    pub(super) fn into_json(self) -> Value {
        json!({
            "data": self.data,
            "mimeType": self.mime_type,
            "width": self.width,
            "height": self.height,
        })
    }
}

pub(super) fn encode_shot(shot: &capture::Shot) -> EncodedShot {
    EncodedShot {
        data: base64::engine::general_purpose::STANDARD.encode(&shot.data),
        mime_type: shot.mime_type,
        width: shot.width,
        height: shot.height,
    }
}

/// Screenshot pixels per display point: below 1 on displays whose
/// screenshot is scaled down.
pub(super) fn display_scale(core: &Entity<Core>, id: DisplayId, cx: &mut AsyncApp) -> f64 {
    shot_scale(display_size(core, id, cx))
}

/// A window's bounds, in display points, as screenshot pixels: the space
/// the computer tool clicks in.
pub(super) fn in_shot(mut window: Value, scale: f64) -> Value {
    for key in ["x", "y", "width", "height"] {
        if let Some(n) = window[key].as_f64() {
            window[key] = json!(crate::num::round_i64(n * scale));
        }
    }
    window
}

pub(super) async fn record_start(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, true, cx)?;
    let label = core.read_with(cx, |c, _| {
        c.displays
            .get(id)
            .map(agent_screen_model::model::Display::label)
            .unwrap_or_default()
    });
    // Reserve the recording slot synchronously on the main thread while
    // the display is verified live, so `end_display` running before the
    // background worker starts always cancels this start instead of
    // letting it record a Review Display or reused display ID.
    let ticket = crate::mac::recording::reserve(id).map_err(ControlError::failed)?;
    let (video, timeline, codec) = cx
        .background_executor()
        .spawn(async move { crate::mac::recording::start_reserved(ticket, &label) })
        .await
        .map_err(ControlError::failed)?;
    core.update(cx, |_, cx| cx.notify());
    Ok(
        json!({ "video": video, "timeline": timeline, "selectedCodec": codec,
            "hardwareEncoderVerified": false,
            "codecNote": if codec == "avc1" { "HEVC is unavailable; using H.264. Hardware encoder use has not been verified." } else { "Configured HEVC. Hardware encoder use has not been verified." }
        }),
    )
}

pub(super) async fn record_stop(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    // Take the active recording synchronously on the main thread while
    // the display is validated, so a queued worker can never stop or
    // cancel a successor recording if `endDisplay` reuses the ID first.
    let pending = crate::mac::recording::take_for_stop(id)
        .ok_or_else(|| ControlError::invalid("the display isn't being recorded"))?;
    let done = cx
        .background_executor()
        .spawn(async move { pending.finish() })
        .await;
    core.update(cx, |_, cx| cx.notify());
    Ok(json!({
        "video": done.video,
        "timeline": done.timeline,
        "selectedCodec": done.codec,
        "hardwareEncoderVerified": false,
        "seconds": (done.seconds * 10.0).round() / 10.0,
        "actions": done.actions,
        "problem": done.problem,
        "sound": {
            "apps": done.heard,
            "leftOut": done.left_out,
            "problem": done.sound_problem,
        },
    }))
}

pub(super) async fn settle_screenshot(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let size = core
        .read_with(cx, |c, _| c.displays.get(id).map(|d| (d.width, d.height)))
        .unwrap_or(DEFAULT_SIZE);
    // Only computer's screenshot: false asks for the news here. Anyone else
    // reads the tree next.
    let news = super::wire::screenshot_params(p).news;
    let purpose = if news {
        SettleFor::NextInput
    } else {
        SettleFor::Result
    };
    settle_display(core, id, size, purpose, cx).await;
    acting_display(core, p, cx)?;
    // computer's screenshot: false still hears of windows that
    // strayed or were given away, as a screenshot would. Only when
    // asked: the news is told once, and other callers read it later.
    let mut result = json!({});
    if news {
        add_strayed(core, id, &mut result, cx);
        add_popup_note(id, &mut result);
    }
    Ok(result)
}

pub(super) fn zoom_region(
    p: &Args<'_>,
    scale: f64,
    pixels: (f64, f64),
) -> Result<Option<Rect>, ControlError> {
    Ok(match super::wire::region_arg(p)? {
        Some([x0, y0, x1, y1]) => {
            // The screenshot's own size, rounded the same way.
            let (w, h) = pixels;
            if !(0.0 <= x0 && x0 < x1 && x1 <= w && 0.0 <= y0 && y0 < y1 && y1 <= h) {
                return Err(ControlError::invalid(format!(
                    "region must lie within the {}×{} screenshot, x0 < x1 and y0 < y1",
                    crate::num::round_i64(w),
                    crate::num::round_i64(h)
                )));
            }
            Some(Rect::new(
                x0 / scale,
                y0 / scale,
                (x1 - x0) / scale,
                (y1 - y0) / scale,
            ))
        }
        None => None,
    })
}

pub(super) async fn screenshot(
    core: &Entity<Core>,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let id = display(core, p, false, cx)?;
    let binding = display_binding(core, id, cx);
    let size = display_size(core, id, cx);
    let opts = super::wire::screenshot_params(p);
    let format = opts.format;
    if opts.settle {
        // Only a follow-up to an action asks for the news. After a launch,
        // which places its own windows, settling as after an action would
        // claim the next launch's window before that launch does.
        if opts.news {
            settle_display(core, id, size, SettleFor::Result, cx).await;
        } else {
            wait_until_still(id, size, SettleFor::Result, cx).await;
        }
        acting_display(core, p, cx)?;
    }
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
    }
    // Within the image budget the agent reads coordinates in, and
    // `global` maps them back with the same scale.
    let scale = shot_scale(size);
    let pixels = ((size.0 * scale).round(), (size.1 * scale).round());
    // A zoom: a region of the screenshot, in its pixels, captured
    // at up to twice the display's points for detail.
    let region = zoom_region(p, scale, pixels)?;
    let pixels = match region {
        Some(r) => {
            let zoom = (2.0f64).min(1568.0 / r.width.max(r.height));
            ((r.width * zoom).round(), (r.height * zoom).round())
        }
        None => pixels,
    };
    // The picture that follows an action comes with the reply that reports the
    // action's pop-up, and a zoom shows only part of the display. Neither
    // tells the agent that the reported pop-up is gone.
    let full = !opts.settle && region.is_none();
    let named = super::wire::saw_shots_arg(p).is_some();
    let start = core.read_with(cx, |c, _| {
        (binding.kind != crate::model::DisplayKind::User)
            .then(|| ShotStart::new(&c.displays, id, named, full))
            .flatten()
    });
    let (shot, listed) = cx
        .background_executor()
        .spawn(async move {
            // The pop-ups the picture shows and the windows a
            // press can reach, read as it is taken.
            let listed = windows::try_menus_on(id).zip(crate::mac::input::reachable_listed());
            let shot = capture::display(id, pixels, format, region)?;
            Ok::<_, String>((encode_shot(&shot), listed))
        })
        .await
        .map_err(ControlError::failed)?;
    if binding.kind == crate::model::DisplayKind::User {
        live_user_display_guard(core, &binding, cx)?;
    }
    let mut result = shot.into_json();
    if let Some(shot) = remember_shot(id, start, listed) {
        result["shotId"] = json!(shot);
    }
    result["scale"] = json!(scale);
    add_strayed(core, id, &mut result, cx);
    add_popup_note(id, &mut result);
    Ok(result)
}
