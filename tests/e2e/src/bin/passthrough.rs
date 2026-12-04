//! Viewer Passthrough's spike measures (ADR 0029). With the spike's flag,
//! the user's pointer over the Viewer's picture is on the display at the
//! matching point; this script moves the real pointer through it and
//! measures what the ADR asks of the spike:
//!
//! - the cursor offset at enter and leave, in device pixels (target 0);
//! - how far the drawn cursor lags the system cursor (tap to draw);
//! - the speed ratio at three picture scales (1.00 within 2%);
//! - the cursor's shape following the app under the hidden pointer;
//! - display edges: with a button held the pointer stays 1 pt inside the
//!   display and never reaches the closet display or another screen, and
//!   an exit lands on the user's own screen;
//! - the exit point after forced ends: a lock (`debugPassthrough end`)
//!   and `endDisplay` while Passthrough is on.
//!
//! A Universal Control peer on an edge of the user's screen can't be set up
//! from a script: that case is printed as a note, to try by hand.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e passthrough
//!
//! Makes 1 display. Moves the real pointer: run it while you are away. The
//! pointer goes back where it was when the run ends. With
//! `PASSTHROUGH_NO_POINTER=1` it runs only the checks that leave the
//! pointer alone: the tap, the picture's place and the cursor layer.

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Rect, check, env_is, hid, instance, json, kill_ours, our_binary, out, pad_app,
    place_titled, run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;

const KEY: &str = "passthrough";
/// The display's size.
const SIZE: (f64, f64) = (1280.0, 800.0);
/// The milliseconds between moves, about a mouse's 125 Hz.
const GAP: &str = "8";

fn main() -> ExitCode {
    if instance().is_none() {
        eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        let no_pointer = env_is("PASSTHROUGH_NO_POINTER", "1");
        let began = if no_pointer { None } else { pointer().ok() };
        start_test_app(&[
            ("AGENTSCREEN_LANG", "en"),
            ("AGENTSCREEN_PROTO_PASSTHROUGH", "1"),
        ])?;
        let result = test();
        kill_ours(our_binary("Pad"));
        if let Some((x, y)) = began {
            let _ = hid(&["warp", &x.to_string(), &y.to_string()]);
        }
        stop_test_app();
        result
    })
}

/// The system cursor's place, with fractions.
fn pointer() -> Result<(f64, f64)> {
    let at = hid(&["at"])?;
    let mut parts = at.split_whitespace().map(|v| v.parse::<f64>());
    match (parts.next(), parts.next()) {
        (Some(Ok(x)), Some(Ok(y))) => Ok((x, y)),
        _ => bail!("hid at said {at:?}"),
    }
}

fn point(v: &Value) -> Option<(f64, f64)> {
    Some((v[0].as_f64()?, v[1].as_f64()?))
}

fn rect(v: &Value) -> Option<Rect> {
    Some([
        v[0].as_f64()?,
        v[1].as_f64()?,
        v[2].as_f64()?,
        v[3].as_f64()?,
    ])
}

fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn inside(r: Rect, p: (f64, f64)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

struct Stage {
    control: Control,
    id: u64,
    state: std::path::PathBuf,
    /// The backing scale of the user's screen under the Viewer.
    scale: f64,
    measures: serde_json::Map<String, Value>,
}

impl Stage {
    fn pt(&self) -> Result<Value> {
        self.control.call("debugPassthrough", json!({}))
    }

    fn act(&self, params: Value) -> Result<Value> {
        self.control.call("debugPassthrough", params)
    }

    fn picture(&self) -> Result<Rect> {
        rect(&self.pt()?["picture"]).context("the Viewer shows no picture")
    }

    fn display(&self) -> Result<Rect> {
        rect(&self.pt()?["displayBounds"]).context("no display bounds")
    }

    fn on(&self) -> bool {
        self.pt().is_ok_and(|p| p["state"] == "on")
    }

    fn wait_state(&self, on: bool, ms: u64) -> bool {
        for _ in 0..ms / 50 {
            if self.on() == on {
                return true;
            }
            sleep_ms(50);
        }
        self.on() == on
    }

    /// The global point on the picture for `at` in display points.
    fn on_picture(&self, at: (f64, f64)) -> Result<(f64, f64)> {
        let (p, d) = (self.picture()?, self.display()?);
        Ok((p[0] + at.0 * p[2] / d[2], p[1] + at.1 * p[3] / d[3]))
    }

    /// The display point, global, `drawn` maps to.
    fn mapped(&self, drawn: (f64, f64)) -> Result<(f64, f64)> {
        let (p, d) = (self.picture()?, self.display()?);
        Ok((
            d[0] + (drawn.0 - p[0]) * d[2] / p[2],
            d[1] + (drawn.1 - p[1]) * d[3] / p[3],
        ))
    }

    fn pad(&self) -> Value {
        std::fs::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    /// Passthrough off by the one exit path, as a collapsing Viewer ends it.
    fn off(&self) -> Result<()> {
        if self.on() {
            self.act(json!({ "action": "end", "why": "collapse" }))?;
        }
        Ok(())
    }

    /// Glide onto the picture at `at` (display points) and stay there.
    fn hover(&self, at: (f64, f64)) -> Result<(f64, f64)> {
        self.off()?;
        let p = self.on_picture(at)?;
        hid(&["hover", &p.0.to_string(), &p.1.to_string(), "--stay"])?;
        Ok(p)
    }

    fn nudge(&self, d: (f64, f64), steps: u32, drag: bool) -> Result<()> {
        let mut args = vec![
            "nudge".to_string(),
            d.0.to_string(),
            d.1.to_string(),
            steps.to_string(),
            GAP.to_string(),
        ];
        if drag {
            args.push("drag".into());
        }
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        hid(&args)?;
        Ok(())
    }

    fn measure(&mut self, name: &str, value: Value) {
        println!("measure: {name} = {value}");
        self.measures.insert(name.into(), value);
    }

    /// Which screen `p` is on: "user", "agent", "closet" or "none".
    fn screen_of(&self, p: (f64, f64)) -> Result<String> {
        let pt = self.pt()?;
        for d in pt["displays"].as_array().into_iter().flatten() {
            let Some(bounds) = rect(&d["bounds"]) else {
                continue;
            };
            if inside(bounds, p) {
                return Ok(if d["closet"] == true {
                    "closet"
                } else if d["agent"] == true {
                    "agent"
                } else {
                    "user"
                }
                .into());
            }
        }
        Ok("none".into())
    }

    fn last_leave(&self) -> Result<Value> {
        let pt = self.pt()?;
        pt["leaves"]
            .as_array()
            .and_then(|l| l.last().cloned())
            .context("no leave noted")
    }
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    let made = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Passthrough", "width": SIZE.0, "height": SIZE.1 }),
    )?;
    let id = made["displayId"].as_u64().context("display id")?;
    let state = out().join("pad.json");
    let _ = std::fs::remove_file(&state);
    let app = pad_app()?;
    control.call(
        "launchApp",
        json!({
            "sessionKey": KEY,
            "displayId": id,
            "app": app.to_str(),
            "environment": {
                "PAD_STATE": state.to_str(),
                "PAD_LOG": out().join("pad.log").to_str(),
            },
        }),
    )?;
    let mut stage = Stage {
        control,
        id,
        state,
        scale: 2.0,
        measures: serde_json::Map::new(),
    };
    for _ in 0..50 {
        if stage.pad()["frame"].is_array() {
            break;
        }
        sleep_ms(100);
    }
    // The pad fills the display, so every press lands on it.
    if let Err(e) = place_titled(
        &stage.control,
        KEY,
        id,
        "pad",
        (0.0, 30.0, SIZE.0, SIZE.1 - 30.0),
    ) {
        // The cases still run, so every measure is taken; the presses that
        // miss a pad left at its launch frame fail their own checks.
        check(
            "the pad is placed to fill the display",
            false,
            format!("{e:#}"),
        );
    }
    stage
        .control
        .call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let result = cases(&mut stage);
    println!(
        "passthrough-measures: {}",
        Value::Object(stage.measures.clone())
    );
    let _ = std::fs::write(
        out().join("passthrough-measures.json"),
        Value::Object(stage.measures.clone()).to_string(),
    );
    let _ = stage.off();
    let _ = stage
        .control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }));
    result
}

fn cases(stage: &mut Stage) -> Result<()> {
    let pt = stage.pt()?;
    check(
        "the spike is on, with its tap",
        pt["enabled"] == true && pt["tap"] == true,
        pt.to_string(),
    );
    let viewer = stage.control.call("debugViewer", json!({}))?;
    let image = rect(&viewer["image"]).context("debugViewer image")?;
    let picture = stage.picture()?;
    check(
        "Passthrough's picture is where the Viewer shows the display",
        image
            .iter()
            .zip(picture.iter())
            .all(|(a, b)| (a - b).abs() < 0.5),
        format!("viewer {image:?}, passthrough {picture:?}"),
    );
    check(
        "the pad fills the display",
        stage.pad()["content"].is_array(),
        stage.pad().to_string(),
    );
    type Case = fn(&mut Stage) -> Result<()>;
    let mut run: Vec<(&str, Case)> = vec![
        ("the cursor layer", cursor_layer),
        ("the picture scales", picture_scales),
    ];
    if env_is("PASSTHROUGH_NO_POINTER", "1") {
        println!("note: PASSTHROUGH_NO_POINTER=1: the checks that move the pointer are skipped");
    } else {
        run.extend([
            ("entering by press", enter_by_press as Case),
            ("leaving by motion", leave_by_motion),
            ("entering by hover", enter_by_hover),
            ("the cursor's shape", cursor_shape),
            ("the speed", speed),
            ("the display's edges", edges),
            ("a lock's end", forced_lock),
            ("endDisplay's end", forced_end_display),
        ]);
    }
    // A case that can't go on fails alone: the ones after it still run,
    // with Passthrough off first, so every measure is taken.
    for (name, case) in run {
        if let Err(e) = case(stage) {
            check(&format!("{name} ran to its end"), false, format!("{e:#}"));
            let _ = stage.off();
        }
    }
    if env_is("PASSTHROUGH_NO_POINTER", "1") {
        return Ok(());
    }
    println!(
        "note: a Universal Control peer on an edge of your screen: not set up by the script. With one there, push the pointer out of the picture toward that edge and back by hand; it must stay on your screen."
    );
    Ok(())
}

/// The cursor layer draws the system cursor's image with its hot spot on
/// the asked point, snapped to a device pixel, and goes after its time.
fn cursor_layer(stage: &mut Stage) -> Result<()> {
    let picture = stage.picture()?;
    let at = (
        picture[0] + picture[2] / 2.0 + 0.3,
        picture[1] + picture[3] / 2.0 + 0.3,
    );
    stage.control.call(
        "debugShow",
        json!({ "surface": "passthrough-cursor", "x": at.0, "y": at.1, "ms": 600 }),
    )?;
    sleep_ms(200);
    let layer = stage.pt()?["layer"].clone();
    let drawn = point(&layer["at"]);
    let scale = layer["scale"].as_f64().unwrap_or(0.0);
    if scale > 0.0 {
        stage.scale = scale;
    }
    let offset = drawn.map(|d| distance(d, at) * stage.scale);
    stage.measure("layerSnapPx", json!(offset));
    check(
        "the cursor layer draws the cursor's image with its hot spot on the point, within a device pixel",
        offset.is_some_and(|o| o <= 0.71) && layer["size"][0].as_f64().unwrap_or(0.0) > 0.0,
        layer.to_string(),
    );
    sleep_ms(700);
    check(
        "the previewed layer goes after its time",
        stage.pt()?["layer"]["at"].is_null(),
        stage.pt()?["layer"].to_string(),
    );
    Ok(())
}

/// A press on the picture of a live display enters, starts the Takeover,
/// and reaches the app at the matching point, where the pointer really is.
fn enter_by_press(stage: &mut Stage) -> Result<()> {
    let at = (300.0, 300.0);
    let p = stage.on_picture(at)?;
    let expected = stage.mapped(p)?;
    hid(&["click", &p.0.to_string(), &p.1.to_string(), "--stay"])?;
    check(
        "a real press on a live display's picture turns Passthrough on",
        stage.wait_state(true, 1000),
        stage.pt()?.to_string(),
    );
    sleep_ms(400);
    let pt = stage.pt()?;
    check(
        "the press entered, and the display is in Takeover",
        pt["lastEnter"]["by"] == "press" && pt["holder"] == "Takeover",
        format!("{} {}", pt["lastEnter"], pt["holder"]),
    );
    if let Some(scale) = pt["layer"]["scale"].as_f64().filter(|s| *s > 0.0) {
        stage.scale = scale;
    }
    enter_offset(stage, &pt, "press")?;
    let pad = stage.pad();
    let up = point(&pad["last"]["up"]["upEvent"]);
    let up_pointer = point(&pad["last"]["up"]["upPointer"]);
    check(
        "the app's press is at the matching display point",
        point(&pad["last"]["down"]["downEvent"]).is_some_and(|d| distance(d, expected) <= 1.5),
        format!("expected {expected:?}, pad {}", pad["last"]["down"]),
    );
    check(
        "at the mouse up the pointer itself is where the event is, as WeCom reads it",
        up.zip(up_pointer)
            .is_some_and(|(e, p)| distance(e, p) <= 1.0),
        format!("event {up:?}, pointer {up_pointer:?}"),
    );
    Ok(())
}

fn enter_offset(stage: &mut Stage, pt: &Value, by: &str) -> Result<()> {
    let pointer = point(&pt["lastEnter"]["pointer"]);
    let layer = point(&pt["enterLayer"]);
    let offset = pointer
        .zip(layer)
        .map(|(a, b)| distance(a, b) * stage.scale);
    stage.measure(&format!("enterOffsetPx.{by}"), json!(offset));
    check(
        &format!(
            "entering by {by}, the drawn cursor appears where the pointer was (under 1 device px)"
        ),
        offset.is_some_and(|o| o < 1.0),
        format!(
            "pointer {pointer:?}, drawn {layer:?}, scale {}",
            stage.scale
        ),
    );
    Ok(())
}

/// Moving off the picture with no button leaves, and the system cursor
/// comes back just outside the edge it crossed.
fn leave_by_motion(stage: &mut Stage) -> Result<()> {
    let picture = stage.picture()?;
    let drawn = point(&stage.pt()?["drawn"]).context("no drawn cursor")?;
    let steps = ((drawn.0 - picture[0]) / 20.0).ceil() as u32 + 2;
    stage.nudge((-20.0, 0.0), steps, false)?;
    check(
        "moving off the picture turns Passthrough off",
        stage.wait_state(false, 1000),
        stage.pt()?.to_string(),
    );
    let leave = stage.last_leave()?;
    let warp = point(&leave["warp"]);
    let at = pointer()?;
    let offset = warp.map(|w| distance(w, at) * stage.scale);
    stage.measure("leaveOffsetPx", json!(offset));
    check(
        "leaving, the system cursor comes back where the drawn one left (under 1 device px)",
        leave["why"] == "Exited" && offset.is_some_and(|o| o < 1.0),
        format!("leave {leave}, cursor {at:?}"),
    );
    check(
        "the exit lands just outside the picture's left edge",
        warp.is_some_and(|w| (w.0 - (picture[0] - 1.0)).abs() < 0.01),
        format!("warp {warp:?}, picture {picture:?}"),
    );
    let screen = stage.screen_of(at)?;
    check(
        "the cursor is back on your own screen",
        screen == "user",
        format!("on {screen} at {at:?}"),
    );
    let pt = stage.pt()?;
    check(
        "the system cursor shows again",
        pt["hidden"] == false && pt["disassociated"] == false && pt["cursorVisible"] == true,
        pt.to_string(),
    );
    Ok(())
}

/// On a display in Takeover, hover enters.
fn enter_by_hover(stage: &mut Stage) -> Result<()> {
    stage.hover((300.0, 400.0))?;
    check(
        "hovering over a display in Takeover turns Passthrough on",
        stage.wait_state(true, 1000),
        stage.pt()?.to_string(),
    );
    sleep_ms(200);
    let pt = stage.pt()?;
    check(
        "the hover entered",
        pt["lastEnter"]["by"] == "hover",
        pt["lastEnter"].to_string(),
    );
    enter_offset(stage, &pt, "hover")
}

/// Over the pad's I-beam half the drawn cursor takes the I-beam's image.
fn cursor_shape(stage: &mut Stage) -> Result<()> {
    let before = stage.pt()?["layer"].clone();
    let picture = stage.picture()?;
    let display = stage.display()?;
    // From x 300 to x 900 on the display.
    let dx = 600.0 * picture[2] / display[2] / 10.0;
    stage.nudge((dx, 0.0), 10, false)?;
    sleep_ms(400);
    let after = stage.pt()?["layer"].clone();
    let changed = after["hot"] != before["hot"] || after["size"] != before["size"];
    stage.measure(
        "cursorShape",
        json!({ "before": before, "after": after, "pad": stage.pad()["active"] }),
    );
    check(
        "over the I-beam half, the drawn cursor takes the I-beam's image",
        changed,
        format!(
            "before {before}, after {after}, pad active {}",
            stage.pad()["active"]
        ),
    );
    Ok(())
}

/// The Viewer's widths the speed is measured at: three picture scales.
const WIDTHS: [f64; 3] = [640.0, 900.0, 1200.0];

/// Size the Viewer to `width` at its aspect, and return the picture's
/// scale once Passthrough's picture and the Viewer's image agree on it.
fn resize_to(stage: &Stage, width: f64, aspect: f64) -> Result<f64> {
    stage.act(json!({ "action": "resize", "width": width, "height": width * aspect }))?;
    let mut scale = 0.0;
    for _ in 0..30 {
        sleep_ms(100);
        let viewer = stage.control.call("debugViewer", json!({}))?;
        let (Some(image), Ok(picture), Ok(display)) =
            (rect(&viewer["image"]), stage.picture(), stage.display())
        else {
            continue;
        };
        scale = picture[2] / display[2];
        let agree = image
            .iter()
            .zip(picture.iter())
            .all(|(a, b)| (a - b).abs() < 0.5);
        let fits = viewer["frame"][2]
            .as_f64()
            .is_some_and(|w| (w - width).abs() < 1.0);
        if agree && fits {
            break;
        }
    }
    Ok(scale)
}

/// The Viewer's frame now, and its aspect.
fn viewer_frame(stage: &Stage) -> Result<(Rect, f64)> {
    let viewer = stage.control.call("debugViewer", json!({}))?;
    let frame = rect(&viewer["frame"]).context("debugViewer frame")?;
    Ok((frame, frame[3] / frame[2]))
}

/// Sizing the Viewer changes the picture's scale, and Passthrough's picture
/// follows: the speed is measured at three distinct scales.
fn picture_scales(stage: &mut Stage) -> Result<()> {
    let (frame, aspect) = viewer_frame(stage)?;
    let mut scales = Vec::new();
    for width in WIDTHS {
        scales.push(resize_to(stage, width, aspect)?);
    }
    stage.act(json!({ "action": "resize", "width": frame[2], "height": frame[3] }))?;
    sleep_ms(600);
    let after = viewer_frame(stage)?.0;
    stage.measure("pictureScales", json!(scales));
    let distinct = scales.windows(2).all(|w| (w[1] - w[0]).abs() > 0.05);
    check(
        "sizing the Viewer gives three distinct picture scales, and Passthrough's picture follows",
        distinct,
        format!("scales {scales:?} at widths {WIDTHS:?}, Viewer {frame:?} then {after:?}"),
    );
    Ok(())
}

/// The drawn cursor moves exactly by the motion's deltas at three picture
/// scales, and the display point by the deltas times the scale.
fn speed(stage: &mut Stage) -> Result<()> {
    let (frame, aspect) = viewer_frame(stage)?;
    let mut latencies = Vec::new();
    let mut scales = Vec::new();
    for width in WIDTHS {
        stage.off()?;
        resize_to(stage, width, aspect)?;
        let picture = stage.picture()?;
        let display = stage.display()?;
        let scale = picture[2] / display[2];
        scales.push(scale);
        stage.hover((400.0, 300.0))?;
        if !stage.wait_state(true, 1000) {
            check(
                &format!("at picture scale {scale:.2}, hover turns Passthrough on"),
                false,
                stage.pt()?.to_string(),
            );
            continue;
        }
        stage.act(json!({ "action": "reset" }))?;
        let steps = 40_u32;
        let d = (
            (picture[2] * 0.3 / steps as f64).round().max(1.0),
            (picture[3] * 0.2 / steps as f64).round().max(1.0),
        );
        stage.nudge(d, steps, false)?;
        let pt = stage.pt()?;
        let posted = (d.0 * steps as f64, d.1 * steps as f64);
        let since = (
            point(&pt["since"]["drawn"]),
            point(&pt["since"]["displayPoint"]),
        );
        let now = (point(&pt["drawn"]), point(&pt["displayPoint"]));
        let ratios = match (since, now) {
            ((Some(d0), Some(p0)), (Some(d1), Some(p1))) => Some((
                (d1.0 - d0.0) / posted.0,
                (d1.1 - d0.1) / posted.1,
                (p1.0 - p0.0) / (posted.0 / scale),
                (p1.1 - p0.1) / (posted.1 / scale),
            )),
            _ => None,
        };
        let ok = |r: f64| (r - 1.0).abs() <= 0.02;
        stage.measure(
            &format!("speed.{scale:.2}"),
            json!({
                "ratios": ratios.map(|r| [r.0, r.1, r.2, r.3]),
                "deltaEvents": pt["deltaEvents"],
                "absoluteEvents": pt["absoluteEvents"],
                "latencyMs": pt["latencyMs"],
            }),
        );
        check(
            &format!(
                "at picture scale {scale:.2}, the pointer moves at your speed on the picture and on the display (1.00 within 2%)"
            ),
            ratios.is_some_and(|r| ok(r.0) && ok(r.1) && ok(r.2) && ok(r.3)),
            format!("ratios {ratios:?}, posted {posted:?}, {pt}"),
        );
        if let Some(p95) = pt["latencyMs"]["p95"].as_f64() {
            latencies.push(p95);
        }
    }
    stage.off()?;
    stage.act(json!({ "action": "resize", "width": frame[2], "height": frame[3] }))?;
    sleep_ms(900);
    check(
        "the speed was measured at three distinct picture scales",
        scales.len() == 3 && scales.windows(2).all(|w| (w[1] - w[0]).abs() > 0.05),
        format!("scales {scales:?}"),
    );
    let worst = latencies.iter().copied().fold(f64::NAN, f64::max);
    stage.measure("latencyP95Ms", json!(worst));
    check(
        "the drawn cursor follows the system cursor within a frame (p95 under 16.7 ms)",
        worst < 16.7,
        format!("p95 by scale {latencies:?}"),
    );
    Ok(())
}

/// With a button held, the pointer stays on the picture and 1 pt inside
/// the display at every edge; it never reaches another display.
fn edges(stage: &mut Stage) -> Result<()> {
    stage.hover((640.0, 400.0))?;
    if !stage.wait_state(true, 1000) {
        check(
            "hover turns Passthrough on for the edges",
            false,
            stage.pt()?.to_string(),
        );
        return Ok(());
    }
    stage.act(json!({ "action": "reset" }))?;
    let picture = stage.picture()?;
    let display = stage.display()?;
    let far = (picture[2].max(picture[3]) + 400.0) / 40.0;
    for (name, d) in [
        ("right", (far, 0.0)),
        ("left", (-far, 0.0)),
        ("bottom", (0.0, far)),
        ("top", (0.0, -far)),
    ] {
        hid(&["press"])?;
        stage.nudge(d, 40, true)?;
        let pt = stage.pt()?;
        let drawn = point(&pt["drawn"]);
        let at = pointer()?;
        let screen = stage.screen_of(at)?;
        let edge_ok = drawn.is_some_and(|p| match name {
            "right" => (p.0 - (picture[0] + picture[2])).abs() < 0.01,
            "left" => (p.0 - picture[0]).abs() < 0.01,
            "bottom" => (p.1 - (picture[1] + picture[3])).abs() < 0.01,
            _ => (p.1 - picture[1]).abs() < 0.01,
        });
        let inset_ok = match name {
            "right" => (at.0 - (display[0] + display[2] - 1.0)).abs() <= 0.5,
            "left" => (at.0 - (display[0] + 1.0)).abs() <= 0.5,
            "bottom" => (at.1 - (display[1] + display[3] - 1.0)).abs() <= 0.5,
            _ => (at.1 - (display[1] + 1.0)).abs() <= 0.5,
        };
        check(
            &format!("dragging past the {name} edge, the drawn cursor stays on the picture's edge"),
            pt["state"] == "on" && edge_ok,
            format!("drawn {drawn:?}, picture {picture:?}"),
        );
        check(
            &format!("dragging past the {name} edge, the pointer stays 1 pt inside the display"),
            inset_ok && screen == "agent",
            format!("cursor {at:?} on {screen}, display {display:?}"),
        );
        hid(&["release"])?;
        check(
            &format!("released on the {name} edge, Passthrough stays on"),
            stage.on(),
            stage.pt()?.to_string(),
        );
        // Back to the middle for the next edge.
        if let Some(p) = point(&stage.pt()?["drawn"]) {
            let mid = (picture[0] + picture[2] / 2.0, picture[1] + picture[3] / 2.0);
            stage.nudge(((mid.0 - p.0) / 20.0, (mid.1 - p.1) / 20.0), 20, false)?;
        }
    }
    let pt = stage.pt()?;
    let (min, max) = (point(&pt["displayMin"]), point(&pt["displayMax"]));
    stage.measure(
        "displayExtremes",
        json!({ "min": pt["displayMin"], "max": pt["displayMax"] }),
    );
    check(
        "every display point stayed 1 pt inside the display",
        min.zip(max).is_some_and(|(a, b)| {
            a.0 >= display[0] + 1.0 - 1e-6
                && a.1 >= display[1] + 1.0 - 1e-6
                && b.0 <= display[0] + display[2] - 1.0 + 1e-6
                && b.1 <= display[1] + display[3] - 1.0 + 1e-6
        }),
        format!("min {min:?}, max {max:?}, display {display:?}"),
    );
    // Out through the right edge with no button: onto your screen, never
    // onto the closet display AeroSpace keeps beside it.
    let drawn = point(&stage.pt()?["drawn"]).context("no drawn cursor")?;
    let steps = ((picture[0] + picture[2] - drawn.0) / 20.0).ceil() as u32 + 2;
    stage.nudge((20.0, 0.0), steps, false)?;
    stage.wait_state(false, 1000);
    let at = pointer()?;
    let screen = stage.screen_of(at)?;
    let closet: Vec<Value> = stage.pt()?["displays"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|d| d["closet"] == true)
        .cloned()
        .collect();
    stage.measure(
        "exitRight",
        json!({ "cursor": [at.0, at.1], "screen": screen, "closet": closet }),
    );
    check(
        "leaving through the right edge, the cursor lands on your own screen",
        !stage.on() && screen == "user",
        format!("cursor {at:?} on {screen}; closet displays {closet:?}"),
    );
    Ok(())
}

/// A lock while Passthrough is on puts the cursor back at the drawn one.
fn forced_lock(stage: &mut Stage) -> Result<()> {
    stage.hover((500.0, 500.0))?;
    if !stage.wait_state(true, 1000) {
        check(
            "hover turns Passthrough on before the lock",
            false,
            stage.pt()?.to_string(),
        );
        return Ok(());
    }
    let drawn = point(&stage.pt()?["drawn"]).context("no drawn cursor")?;
    stage.act(json!({ "action": "end", "why": "lock" }))?;
    let at = pointer()?;
    let offset = distance(at, drawn) * stage.scale;
    let pt = stage.pt()?;
    stage.measure("forcedLockOffsetPx", json!(offset));
    check(
        "a lock ends Passthrough with the cursor where the drawn one was (under 1 device px)",
        pt["state"] == "off" && offset < 1.0 && pt["cursorVisible"] == true,
        format!("drawn {drawn:?}, cursor {at:?}, {}", stage.last_leave()?),
    );
    Ok(())
}

/// `end_display` while Passthrough is on: the cursor comes back at the
/// drawn one, on your screen.
fn forced_end_display(stage: &mut Stage) -> Result<()> {
    stage.hover((700.0, 300.0))?;
    if !stage.wait_state(true, 1000) {
        check(
            "hover turns Passthrough on before the end",
            false,
            stage.pt()?.to_string(),
        );
        return Ok(());
    }
    let drawn = point(&stage.pt()?["drawn"]).context("no drawn cursor")?;
    stage.control.call(
        "endDisplay",
        json!({ "sessionKey": KEY, "displayId": stage.id }),
    )?;
    let off = stage.wait_state(false, 2000);
    let at = pointer()?;
    let offset = distance(at, drawn) * stage.scale;
    let leave = stage.last_leave()?;
    let screen = stage.screen_of(at)?;
    stage.measure(
        "forcedEndDisplay",
        json!({ "offsetPx": offset, "why": leave["why"], "screen": screen }),
    );
    check(
        "end_display while Passthrough is on puts the cursor back where the drawn one was, on your screen",
        off && leave["why"] == "DisplayEnded" && offset < 1.0 && screen == "user",
        format!("drawn {drawn:?}, cursor {at:?} on {screen}, {leave}"),
    );
    Ok(())
}
