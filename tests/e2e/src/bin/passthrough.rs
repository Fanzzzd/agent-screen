//! Viewer Passthrough's measures (ADR 0029). The user's pointer over the
//! Viewer's picture is on the display at the matching point; this script
//! moves the real pointer through it and measures what the ADR asks:
//!
//! - the cursor offset at enter and leave, in device pixels (target 0);
//! - how far the drawn cursor lags the system cursor (tap to draw);
//! - the speed ratio at three picture scales (1.00 within 2%);
//! - the cursor's shape following the app under the hidden pointer;
//! - display edges: with a button held the pointer stays 1 pt inside the
//!   display and never reaches the closet display or another screen, and
//!   an exit lands on the user's own screen;
//! - the exit point after forced ends: a lock (`debugPassthroughEnd`)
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
    Control, Rect, check, e2e_println, env_is, hid, json, kill_ours, our_binary, out, pad_app,
    place_titled, run_e2e, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;

#[path = "passthrough/measures.rs"]
mod measures;

use measures::{
    cursor_layer, cursor_shape, edges, enter_by_hover, enter_by_press, forced_end_display,
    forced_lock, leave_by_motion, picture_scales, speed,
};

pub(crate) const KEY: &str = "passthrough";
/// The display's size.
const SIZE: (f64, f64) = (1280.0, 800.0);
/// The milliseconds between moves, about a mouse's 125 Hz.
const GAP: &str = "8";

fn main() -> ExitCode {
    run_e2e(|| {
        let no_pointer = env_is("PASSTHROUGH_NO_POINTER", "1");
        let began = if no_pointer { None } else { pointer().ok() };
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test();
        kill_ours(our_binary("Pad"));
        if let Some((x, y)) = began {
            hid(&["warp", &x.to_string(), &y.to_string()]).ok();
        }
        stop_test_app();
        result
    })
}

/// The system cursor's place, with fractions.
pub(crate) fn pointer() -> Result<(f64, f64)> {
    let at = hid(&["at"])?;
    let mut parts = at.split_whitespace().map(str::parse::<f64>);
    match (parts.next(), parts.next()) {
        (Some(Ok(x)), Some(Ok(y))) => Ok((x, y)),
        _ => bail!("hid at said {at:?}"),
    }
}

pub(crate) fn point(v: &Value) -> Option<(f64, f64)> {
    Some((v[0].as_f64()?, v[1].as_f64()?))
}

pub(crate) fn rect(v: &Value) -> Option<Rect> {
    Some([
        v[0].as_f64()?,
        v[1].as_f64()?,
        v[2].as_f64()?,
        v[3].as_f64()?,
    ])
}

pub(crate) fn distance(a: (f64, f64), b: (f64, f64)) -> f64 {
    ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
}

fn inside(r: Rect, p: (f64, f64)) -> bool {
    p.0 >= r[0] && p.0 < r[0] + r[2] && p.1 >= r[1] && p.1 < r[1] + r[3]
}

pub(crate) struct Stage {
    pub(crate) control: Control,
    pub(crate) id: u64,
    state: std::path::PathBuf,
    /// The backing scale of the user's screen under the Viewer.
    pub(crate) scale: f64,
    measures: serde_json::Map<String, Value>,
}

impl Stage {
    pub(crate) fn pt(&self) -> Result<Value> {
        self.control.call("debugPassthrough", json!({}))
    }

    /// `debugPassthrough` with `action` `reset`, or `debugPassthroughEnd`
    /// for an end or a resize.
    pub(crate) fn act(&self, params: Value) -> Result<Value> {
        let method = if params["action"] == "reset" {
            "debugPassthrough"
        } else {
            "debugPassthroughEnd"
        };
        self.control.call(method, params)
    }

    pub(crate) fn picture(&self) -> Result<Rect> {
        rect(&self.pt()?["picture"]).context("the Viewer shows no picture")
    }

    pub(crate) fn display(&self) -> Result<Rect> {
        rect(&self.pt()?["displayBounds"]).context("no display bounds")
    }

    pub(crate) fn on(&self) -> bool {
        self.pt().is_ok_and(|p| p["state"] == "on")
    }

    pub(crate) fn wait_state(&self, on: bool, ms: u64) -> bool {
        for _ in 0..ms / 50 {
            if self.on() == on {
                return true;
            }
            sleep_ms(50);
        }
        self.on() == on
    }

    /// The global point on the picture for `at` in display points.
    pub(crate) fn on_picture(&self, at: (f64, f64)) -> Result<(f64, f64)> {
        let (p, d) = (self.picture()?, self.display()?);
        Ok((p[0] + at.0 * p[2] / d[2], p[1] + at.1 * p[3] / d[3]))
    }

    /// The display point, global, `drawn` maps to.
    pub(crate) fn mapped(&self, drawn: (f64, f64)) -> Result<(f64, f64)> {
        let (p, d) = (self.picture()?, self.display()?);
        Ok((
            d[0] + (drawn.0 - p[0]) * d[2] / p[2],
            d[1] + (drawn.1 - p[1]) * d[3] / p[3],
        ))
    }

    pub(crate) fn pad(&self) -> Value {
        fs_err::read_to_string(&self.state)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or(Value::Null)
    }

    /// Passthrough off by the one exit path, as a collapsing Viewer ends it.
    pub(crate) fn off(&self) -> Result<()> {
        if self.on() {
            self.act(json!({ "action": "end", "why": "collapse" }))?;
        }
        Ok(())
    }

    /// Glide onto the picture at `at` (display points) and stay there.
    pub(crate) fn hover(&self, at: (f64, f64)) -> Result<(f64, f64)> {
        self.off()?;
        let p = self.on_picture(at)?;
        hid(&["hover", &p.0.to_string(), &p.1.to_string(), "--stay"])?;
        Ok(p)
    }

    pub(crate) fn nudge(d: (f64, f64), steps: usize, drag: bool) -> Result<()> {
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

    pub(crate) fn measure(&mut self, name: &str, value: Value) {
        e2e_println!("measure: {name} = {value}");
        self.measures.insert(name.into(), value);
    }

    /// Which screen `p` is on: "user", "agent", "closet" or "none".
    pub(crate) fn screen_of(&self, p: (f64, f64)) -> Result<String> {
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

    pub(crate) fn last_leave(&self) -> Result<Value> {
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
    fs_err::remove_file(&state).ok();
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
    e2e_println!(
        "passthrough-measures: {}",
        Value::Object(stage.measures.clone())
    );
    fs_err::write(
        out().join("passthrough-measures.json"),
        Value::Object(stage.measures.clone()).to_string(),
    )
    .ok();
    stage.off().ok();
    stage
        .control
        .call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))
        .ok();
    result
}

type Case = fn(&mut Stage) -> Result<()>;

fn cases(stage: &mut Stage) -> Result<()> {
    let pt = stage.pt()?;
    check(
        "Passthrough is on, with its tap",
        pt["enabled"] == true && pt["tap"] == true,
        pt.to_string(),
    );
    // Both taps at the head of the HID chain: Passthrough's registered
    // last, so it sees each press before the private press can take it.
    check(
        "Passthrough's tap runs before the private press's",
        pt["aheadOfPrivatePress"] == true,
        format!("taps registered in order {}", pt["taps"]),
    );
    let viewer = stage.control.call("debugViewer", json!({}))?;
    let frame = rect(&viewer["frame"]).context("debugViewer frame")?;
    for delay in [0, 120] {
        sleep_ms(delay);
        let actual = rect(&stage.pt()?["viewerFrame"]);
        check(
            &format!("the tap and watch can read the Viewer's own window after {delay} ms"),
            actual.is_some_and(|r| r.iter().zip(frame).all(|(a, b)| (a - b).abs() < 1.0)),
            format!("Viewer {frame:?}, WindowServer {actual:?}"),
        );
    }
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
    let mut run: Vec<(&str, Case)> = vec![
        ("the cursor layer", cursor_layer),
        ("the picture scales", picture_scales),
    ];
    if env_is("PASSTHROUGH_NO_POINTER", "1") {
        e2e_println!(
            "note: PASSTHROUGH_NO_POINTER=1: the checks that move the pointer are skipped"
        );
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
            stage.off().ok();
        }
    }
    if env_is("PASSTHROUGH_NO_POINTER", "1") {
        return Ok(());
    }
    e2e_println!(
        "note: a Universal Control peer on an edge of your screen: not set up by the script. With one there, push the pointer out of the picture toward that edge and back by hand; it must stay on your screen."
    );
    Ok(())
}
