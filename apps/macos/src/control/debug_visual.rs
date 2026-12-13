//! Test-only control methods for visual snapshots: `debugLocale`,
//! `debugAppearance` and `debugSnapshot`. Debug builds on the e2e instance
//! only, even with `AGENTSCREEN_DEBUG=1`: they switch the whole app's
//! language and appearance, and capture the stage display. Each needs the
//! live stage (`debugShow stage`), so no window on the user's screen
//! closes or changes.
//!
//! The app knows no catalog of surfaces. A script opens one with
//! `debugShow` on the stage (`debugShow stage`) and asks for its picture:
//! the stage captured in the app through ScreenCaptureKit at 2 pixels per
//! point, cropped to Agent Screen's own windows there, once two captures
//! in a row match. The script needs no Screen Recording grant.

use super::agent::Args;
use super::off;
use super::server::ControlError;
use crate::control::server::cast;
use crate::i18n;
use crate::mac::{cg, native, screenshot};
use crate::model::{DisplayId, Rect};
use base64::Engine;
use gpui::AsyncApp;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

/// Room around the windows for the shadows macOS and the cards draw.
const SHADOW_MARGIN: f64 = 40.0;
/// Two captures this far apart match once the picture settled.
const SETTLE_GAP: Duration = Duration::from_millis(120);
/// How long a picture may take to settle.
const SETTLE_LIMIT: Duration = Duration::from_secs(3);
/// Pixels per point of every snapshot: the stage must be `HiDPI`.
const SCALE: f64 = 2.0;

/// Handle `method` if it is one of these. `None` for any other method.
pub(super) async fn handle(
    method: &str,
    p: &Args<'_>,
    cx: &mut AsyncApp,
) -> Option<Result<Value, ControlError>> {
    if !matches!(method, "debugLocale" | "debugAppearance" | "debugSnapshot") {
        return None;
    }
    if agent_screen_mcp::endpoint::instance().as_deref() != Some("e2e") {
        return Some(Err(ControlError::invalid(format!(
            "{method} requires a debug build on the isolated e2e instance"
        ))));
    }
    Some(match method {
        "debugLocale" => locale(p, cx).await,
        "debugAppearance" => appearance(p, cx).await,
        _ => snapshot(p, cx).await,
    })
}

/// The live stage display, or Err: every method here works on it alone.
fn stage(cx: &mut AsyncApp) -> Result<DisplayId, ControlError> {
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    shell
        .update(cx, |shell, cx| shell.stage_display(cx))
        .map_err(|e| ControlError::failed(e.to_string()))?
        .ok_or_else(|| {
            ControlError::invalid(
                "no live stage: make one with createDisplay as session stage, then debugShow stage",
            )
        })
}

/// Close every window and panel of the app, so the next ones open anew.
/// Only with a live stage: the panels open there, off the user's screen.
fn close_all(cx: &mut AsyncApp) -> Result<(), ControlError> {
    stage(cx)?;
    let shell = crate::ui::shell::current().ok_or_else(|| ControlError::failed("no UI"))?;
    shell
        .update(cx, super::super::ui::shell::Shell::close_all_for_snapshot)
        .map_err(|e| ControlError::failed(e.to_string()))
}

/// `lang` `en` or `zh`: the app's language from here on. Every window and
/// panel closes first, so no title or menu keeps the old words.
async fn locale(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let lang = p
        .string("lang")
        .as_deref()
        .and_then(i18n::parse)
        .ok_or_else(|| ControlError::invalid("lang is en or zh"))?;
    close_all(cx)?;
    let changed = i18n::set(lang);
    cx.update(gpui::App::refresh_windows);
    settle_closing(cx).await;
    Ok(json!({ "lang": lang.code(), "changed": changed }))
}

/// `appearance` `light`, `dark` or `system`: this process's windows alone
/// draw in it; the system setting stays. Every window and panel closes
/// first. `stale` counts open GPUI windows that still draw the other one.
async fn appearance(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let which = p
        .string("appearance")
        .ok_or_else(|| ControlError::invalid("appearance is light, dark or system"))?;
    if !matches!(which.as_str(), "light" | "dark" | "system") {
        return Err(ControlError::invalid("appearance is light, dark or system"));
    }
    close_all(cx)?;
    let changed = native::set_appearance(&which).map_err(ControlError::invalid)?;
    cx.update(gpui::App::refresh_windows);
    settle_closing(cx).await;
    let dark = native::draws_dark();
    if which != "system" && dark != (which == "dark") {
        return Err(ControlError::failed(format!(
            "the app's windows didn't take {which}"
        )));
    }
    let stale = cx.update(|cx| {
        cx.windows()
            .into_iter()
            .filter(|handle| {
                handle
                    .update(cx, |_, window, _| {
                        let shown = matches!(
                            window.appearance(),
                            gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
                        );
                        shown != dark
                    })
                    .unwrap_or(false)
            })
            .count()
    });
    Ok(json!({
        "appearance": which,
        "changed": changed,
        "dark": dark,
        "stale": stale,
    }))
}

/// Windows closed by `close_all` go on the next turn of the event loop.
async fn settle_closing(cx: &mut AsyncApp) {
    cx.background_executor()
        .timer(Duration::from_millis(300))
        .await;
}

/// `displayId`, the stage: a PNG of Agent Screen's windows on it, with
/// the wallpaper behind them, once two captures `SETTLE_GAP` apart match.
async fn snapshot(p: &Args<'_>, cx: &mut AsyncApp) -> Result<Value, ControlError> {
    let id = cast::display_id(p.require_int("displayId")?);
    if id == 0 || stage(cx)? != id {
        return Err(ControlError::invalid(
            "displayId must be the live stage display (debugShow stage)",
        ));
    }
    let start = Instant::now();
    let mut previous: Option<(Rect, Vec<u8>)> = None;
    let mut seen = false;
    let mut failure: Option<String> = None;
    loop {
        // The stage must still be this display, HiDPI, on every round.
        if stage(cx)? != id {
            return Err(ControlError::failed(
                "the stage changed during the snapshot",
            ));
        }
        let scale = cx.update(|_| native::backing_scale(id));
        if scale != Some(SCALE) {
            return Err(ControlError::invalid(format!(
                "the stage must be HiDPI at 2 pixels per point, not {scale:?}"
            )));
        }
        if start.elapsed() >= SETTLE_LIMIT {
            return Err(not_settled(seen, failure.as_deref()));
        }
        let bounds = cg::display_bounds(id);
        let windows = cx.update(|_| native::own_windows_over(bounds));
        let shot = match crop(bounds, &windows) {
            Some(region) => off(cx, move || screenshot::region_as_shown(id, region, SCALE))
                .await
                .map(|shot| (region, shot)),
            None => Err("no Agent Screen window shows on the stage".to_string()),
        };
        // A picture that came after the deadline proves nothing.
        if start.elapsed() >= SETTLE_LIMIT {
            return Err(not_settled(seen, failure.as_deref()));
        }
        match shot {
            Ok((region, shot)) => {
                seen = true;
                failure = None;
                if previous
                    .as_ref()
                    .is_some_and(|(before, data)| *before == region && *data == shot.data)
                {
                    return Ok(json!({
                        "data": base64::engine::general_purpose::STANDARD.encode(&shot.data),
                        "mimeType": shot.mime_type,
                        "width": shot.width,
                        "height": shot.height,
                        "scale": SCALE,
                        "frame": [region.x, region.y, region.width, region.height],
                        "windows": windows
                            .iter()
                            .map(|w| json!({
                                "number": w.number,
                                "title": w.title,
                                "frame": [w.frame.x, w.frame.y, w.frame.width, w.frame.height],
                            }))
                            .collect::<Vec<_>>(),
                        "lang": i18n::lang().code(),
                        "appearance": cx.update(|_| native::forced_appearance()),
                        "dark": cx.update(|_| native::draws_dark()),
                    }));
                }
                previous = Some((region, shot.data));
            }
            // An empty or failed capture breaks the run: the picture
            // before it may not match one after.
            Err(e) => {
                previous = None;
                failure = Some(e);
            }
        }
        cx.background_executor().timer(SETTLE_GAP).await;
    }
}

/// The error at the deadline: the picture kept changing, or the last
/// capture's own failure.
fn not_settled(seen: bool, failure: Option<&str>) -> ControlError {
    match failure {
        Some(why) if !seen => ControlError::failed(why.to_string()),
        Some(why) => {
            ControlError::failed(format!("not settled after 3 s; the last capture: {why}"))
        }
        None if seen => ControlError::failed("not settled: the picture still changed after 3 s"),
        None => ControlError::failed("no Agent Screen window shows on the stage"),
    }
}

/// The region of the stage to capture, in its own points: the windows'
/// union with room for their shadows, on whole points, inside the stage.
fn crop(stage: Rect, windows: &[native::OwnWindow]) -> Option<Rect> {
    let first = windows.first()?.frame;
    let (mut x0, mut y0, mut x1, mut y1) = (first.x, first.y, first.max_x(), first.max_y());
    for w in &windows[1..] {
        x0 = x0.min(w.frame.x);
        y0 = y0.min(w.frame.y);
        x1 = x1.max(w.frame.max_x());
        y1 = y1.max(w.frame.max_y());
    }
    let x0 = (x0 - SHADOW_MARGIN).max(stage.x).floor();
    let y0 = (y0 - SHADOW_MARGIN).max(stage.y).floor();
    let x1 = (x1 + SHADOW_MARGIN).min(stage.max_x()).ceil();
    let y1 = (y1 + SHADOW_MARGIN).min(stage.max_y()).ceil();
    (x1 > x0 && y1 > y0).then(|| Rect::new(x0 - stage.x, y0 - stage.y, x1 - x0, y1 - y0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(x: f64, y: f64, w: f64, h: f64) -> native::OwnWindow {
        native::OwnWindow {
            number: 1,
            title: String::new(),
            frame: Rect::new(x, y, w, h),
        }
    }

    #[test]
    fn the_crop_covers_every_window_and_its_shadow_inside_the_stage() {
        let stage = Rect::new(2000.0, -100.0, 1728.0, 1117.0);
        assert_eq!(crop(stage, &[]), None);
        let card = window(2600.5, -90.0, 320.0, 200.0);
        let settings = window(2400.0, 200.0, 760.0, 660.0);
        let region = crop(stage, &[card, settings]).unwrap();
        // The card's top is 10 pt under the stage's: the margin stops there.
        assert_eq!(region, Rect::new(360.0, 0.0, 840.0, 1000.0));
    }
}
