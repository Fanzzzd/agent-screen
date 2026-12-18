//! Check contact and avatar selection. The default run and sweep move the mouse.
//! hand <ms> leaves native double and triple click counting to the user.
use agent_screen_model::model::shot_scale;
use agent_screen_tests::{
    Control, Rect, chat_list_app, e2e_println, hid, json, kill_ours, on_screen, our_binary, out,
    run_e2e_only_en, sign_step, sleep_ms, window_titled,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

const KEY: &str = "viewerchatlist";
const CAPS: [u64; 8] = [0, 8, 16, 32, 48, 64, 80, 120];
const N: usize = 40;

fn passing_cap(both: [bool; CAPS.len()]) -> Result<u64> {
    let mut passed = CAPS
        .into_iter()
        .zip(both)
        .filter_map(|(ms, ok)| ok.then_some(ms));
    let winner = passed.next().context("no cap passed both loads")?;
    ensure!(
        winner == 120 || passed.any(|ms| ms == 120),
        "default 120 ms cap failed at least one load"
    );
    Ok(winner)
}

#[test]
fn sweep_requires_a_winner_and_a_passing_default() {
    let mut both = [false; CAPS.len()];
    assert!(passing_cap(both).is_err());
    both[1] = true;
    assert!(passing_cap(both).is_err());
    both[CAPS.len() - 1] = true;
    assert_eq!(passing_cap(both).unwrap(), 8);
}

fn post_gap_ms(down: &Value, up: &Value) -> Result<f64> {
    let start = down["postNs"].as_u64().context("missing down post")?;
    let end = up["postNs"].as_u64().context("missing up post")?;
    let ns = end.checked_sub(start).context("up posted before down")?;
    Ok(Duration::from_nanos(ns).as_secs_f64() * 1000.)
}

// Nearest rank. Keep the maximum separate so one long stall stays visible.
fn summary(ms: &mut [f64; N]) -> String {
    ms.sort_by(f64::total_cmp);
    let rank = |percent: usize| ms[(N * percent).div_ceil(100) - 1];
    format!(
        "p50={:.2} p95={:.2} max={:.2}",
        rank(50),
        rank(95),
        ms[N - 1]
    )
}

#[test]
fn sweep_reports_a_stall_separately_from_the_read_delay() {
    let down = json!({"postNs":2_437_571_177_327_666_u64});
    let up = json!({"postNs":2_437_572_394_159_166_u64,"delayMs":112.97});
    let mut gaps = [2.; N];
    gaps[0] = post_gap_ms(&down, &up).unwrap();
    gaps[1] = 40.;
    gaps[2] = 9.;
    assert_eq!(summary(&mut gaps), "p50=2.00 p95=9.00 max=1216.83");
}

enum Mode {
    Contacts,
    Sweep,
    Hand(u64),
}

fn require_user_display(control: &Control) -> Result<()> {
    let state = control.call("debugDisplaysState", json!({}))?;
    ensure!(
        state["classes"].as_array().is_some_and(|displays| displays
            .iter()
            .any(|d| d["class"] == "user" && d["active"] == true)),
        "no active User Display for Viewer pointer input"
    );
    Ok(())
}

fn main() -> ExitCode {
    run_e2e_only_en(|| {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let mode = match args.as_slice() {
            [] => Mode::Contacts,
            [mode] if mode == "sweep" => Mode::Sweep,
            [mode, ms] if mode == "hand" => Mode::Hand(ms.parse()?),
            _ => anyhow::bail!("use no arguments, sweep or hand <ms>"),
        };
        let control = Control::connect()?;
        require_user_display(&control)?;
        let made = control.call(
            "createDisplay",
            json!({"sessionKey":KEY,"title":"Viewer chat list","width":1728,"height":1117}),
        )?;
        let id = made["displayId"].as_u64().context("display id")?;
        let list = List {
            control,
            id,
            state: out().join(format!("chatlist-{}.json", std::process::id())),
        };
        let result = list.measure(&made, &mode);
        kill_ours(our_binary("ChatList"));
        list.control
            .call("endDisplay", json!({"sessionKey":KEY,"displayId":id}))?;
        result
    })
}

// Join by the worker's stamp, never by list index: a missing AppKit
// delivery must not shift every following double or triple click.
fn delivered<'a>(events: &'a Value, stamp: &Value) -> Option<&'a Value> {
    let ns = stamp.as_u64()?;
    events.as_array()?.iter().find(|event| {
        event["postNs"]
            .as_u64()
            .is_some_and(|at| at.abs_diff(ns) < 1000)
    })
}

fn report_hand(log: &Value, samples: &[Value]) {
    let placed = samples.iter().filter(|s| s["placed"].is_u64()).count();
    e2e_println!("hand: {placed}/{} releases placed", samples.len());
    for (i, sample) in samples.iter().enumerate() {
        let down = delivered(&log["downs"], &sample["postedDown"]);
        let up = delivered(&log["ups"], &sample["postedUp"]);
        let count = down.map_or(Value::Null, |d| d["clickCount"].clone());
        let previous = i.checked_sub(1).map(|j| &samples[j]);
        let gap = previous
            .and_then(|p| gap_before(p, sample["down"].as_u64()?))
            .unwrap_or_default();
        let up = up.unwrap_or(&Value::Null);
        e2e_println!("clickCount={count} previous={gap} timestampsNs={sample} up={up}");
    }
    e2e_println!("AppKit downs {} ups {}", log["downs"], log["ups"]);
}

fn gap_before(previous: &Value, down: u64) -> Option<Value> {
    let since = |ns: u64| (i128::from(down) - i128::from(ns)) / 1000;
    let during = previous["placed"]
        .as_u64()
        .zip(previous["returned"].as_u64())
        .map(|(start, end)| (start..=end).contains(&down));
    Some(json!({"hidUpToDownUs":since(previous["up"].as_u64()?),
        "postToDownUs":previous["postedUp"].as_u64().map(since),"duringPlacement":during}))
}

#[test]
fn physical_gap_survives_late_delivery_and_a_missing_appkit_down() {
    let prev = json!({"up":10_000,"postedUp":30_000,"placed":29_000,"returned":42_000});
    assert_eq!(
        gap_before(&prev, 20_000),
        Some(json!({"hidUpToDownUs":10,"postToDownUs":-10,"duringPlacement":false}))
    );
    assert_eq!(
        gap_before(&prev, 40_000),
        Some(json!({"hidUpToDownUs":30,"postToDownUs":10,"duringPlacement":true}))
    );
    let downs = json!([{"postNs":40_001,"clickCount":2}]);
    assert!(delivered(&downs, &json!(20_000)).is_none());
    assert_eq!(
        delivered(&downs, &json!(40_000)).map(|v| &v["clickCount"]),
        Some(&json!(2))
    );
}

struct List {
    control: Control,
    id: u64,
    state: PathBuf,
}

impl List {
    fn read(&self) -> Result<Value> {
        Ok(serde_json::from_slice(&fs_err::read(&self.state)?)?)
    }

    fn cap(&self, ms: u64) -> Result<()> {
        let reply = self.control.call("debugReleasePointer", json!({"ms":ms}))?;
        ensure!(reply["ms"] == ms, "invalid cap {ms}");
        Ok(())
    }

    fn measure(&self, made: &Value, mode: &Mode) -> Result<()> {
        require_user_display(&self.control)?;
        let idle = match mode {
            Mode::Contacts => 3,
            Mode::Sweep => N * CAPS.len(),
            Mode::Hand(_) => 0,
        };
        let launched = self.control.call(
            "launchApp",
            json!({
                "sessionKey":KEY,"displayId":self.id,"app":chat_list_app()?,
                "environment":{"CHATLIST_STATE":self.state,"CHATLIST_IDLE_CLICKS":idle.to_string()}
            }),
        )?;
        for _ in 0..50 {
            if self.state.exists() {
                break;
            }
            sleep_ms(100);
        }
        let state = self.read()?;
        let window = window_titled(&self.control, KEY, self.id, "chatlist")?;
        self.control
            .call("debugShow", json!({"surface":"viewer","displayId":self.id}))?;
        sleep_ms(1200);
        let viewer = self.control.call("debugViewer", json!({}))?;
        ensure!(viewer["privatePress"] == true, "private tap unavailable");
        if let Mode::Hand(ms) = *mode {
            self.cap(ms)?;
            sign_step(
                "Double and triple click one row for 20 s / 请在同一行双击和三击，持续 20 秒",
            );
            sleep_ms(20_000);
            let log = self.read()?;
            let stats = self.control.call("debugReleasePointer", json!({"ms":ms}))?;
            report_hand(
                &log,
                stats["samples"].as_array().context("missing HID samples")?,
            );
            return Ok(());
        }
        let image: Rect = serde_json::from_value(viewer["image"].clone())?;
        let size = (
            made["width"].as_f64().context("width")?,
            made["height"].as_f64().context("height")?,
        );
        let scale = shot_scale(size);
        let x = window["x"].as_f64().context("x")? / scale;
        let y = window["y"].as_f64().context("y")? / scale;
        let mut points = Vec::new();
        for name in ["bob", "carol", "dave"] {
            let [left, top, w, h]: Rect = serde_json::from_value(state["rows"][name].clone())?;
            let (px, py) = on_screen(image, size, x + left + w / 2., y + top + h / 2.);
            points.push((name, px.to_string(), py.to_string()));
        }
        require_user_display(&self.control)?;
        ensure!(
            viewer["portalActive"] == false,
            "pointer already in the Viewer"
        );
        let home = hid(&["where"])?;
        let result = if matches!(mode, Mode::Contacts) {
            self.contacts(
                &state,
                size,
                x,
                y,
                launched["pid"].as_u64().context("fixture pid")?,
            )
        } else {
            self.sweep(&points)
        };
        if let [x, y] = home.split_whitespace().collect::<Vec<_>>()[..] {
            hid(&["warp", x, y])?;
        }
        result
    }

    fn contacts(&self, state: &Value, size: (f64, f64), x: f64, y: f64, pid: u64) -> Result<()> {
        for (index, row) in ["bob", "carol", "dave", "alice", "carol", "bob", "dave"]
            .into_iter()
            .enumerate()
        {
            let viewer = self.control.call("debugViewer", json!({}))?;
            ensure!(viewer["display"] == self.id, "Viewer changed displays");
            let image: Rect = serde_json::from_value(viewer["image"].clone())?;
            let [left, top, width, height]: Rect =
                serde_json::from_value(state["rows"][row].clone())?;
            let avatar = index % 2 == 1;
            let offset = if avatar { 26. } else { width / 2. };
            let (px, py) = on_screen(image, size, x + left + offset, y + top + height / 2.);
            let drag = index == 6;
            let field = if avatar { "profile" } else { "selected" };
            let before = self.read()?;
            ensure!(before[field] != row, "already on {field}={row}");
            let result = hid(&[
                "portal",
                &self.id.to_string(),
                &image[0].to_string(),
                &image[1].to_string(),
                &image[2].to_string(),
                &image[3].to_string(),
                &px.to_string(),
                &py.to_string(),
                if drag { "drag" } else { "click" },
                &pid.to_string(),
            ])?;
            e2e_println!("{index} {row} {result}");
            let after = self.control.call("debugViewer", json!({}))?;
            ensure!(
                after["portalActive"] == false && after["portalSurrogate"].is_null(),
                "cursor still inside after exit"
            );
            let log = self.wait_up(index, 0)?;
            let up = &log["ups"][index];
            let effect = if drag {
                up["drag"].as_array().is_some_and(|p| p.len() == 2)
                    && log["selected"] == before["selected"]
            } else {
                up["drag"] == json!([]) && log[field] == row
            };
            ensure!(
                log["downs"][index]["row"] == row
                    && log["downs"][index + 1].is_null()
                    && up["row"] == row
                    && up["eventInside"] == true
                    && up["pointerInside"] == true
                    && effect,
                "click {index} expected {field}={row}, observed {log}"
            );
        }
        Ok(())
    }

    fn sweep(&self, points: &[(&str, String, String)]) -> Result<()> {
        let mut index = 0;
        let mut both = [true; CAPS.len()];
        for load in [0, 40] {
            let mut first = None;
            for (slot, ms) in CAPS.into_iter().enumerate() {
                self.cap(ms)?;
                let mut delays = [0.; N];
                let mut gaps = [0.; N];
                let mut hits = 0;
                for i in 0..N {
                    let (row, x, y) = &points[i % points.len()];
                    hid(&["click", x, y, "--stay"])?;
                    let log = self.wait_up(index, load)?;
                    let up = &log["ups"][index];
                    let down = &log["downs"][index];
                    ensure!(
                        up["row"] == *row && down["row"] == *row && up["eventInside"] == true,
                        "unexpected click {index}: {down} {up}"
                    );
                    hits += usize::from(up["pointerInside"] == true && log["selected"] == *row);
                    delays[i] = up["delayMs"].as_f64().context("missing read delay")?;
                    gaps[i] = post_gap_ms(down, up)?;
                    e2e_println!(
                        "load={load} cap={ms} postGapMs={:.3} down={down} up={up}",
                        gaps[i]
                    );
                    index += 1;
                }
                e2e_println!(
                    "load={load} cap={ms}: {hits}/{N}, readMs {} postGapMs {}",
                    summary(&mut delays),
                    summary(&mut gaps)
                );
                both[slot] &= hits == N;
                if hits == N {
                    first.get_or_insert(ms);
                }
            }
            e2e_println!("load={load}: smallest cap with {N}/{N} (ms) {first:?}");
        }
        let winner = passing_cap(both)?;
        e2e_println!("smallest cap passing both loads (ms) {winner}");
        Ok(())
    }

    fn wait_up(&self, index: usize, load: u64) -> Result<Value> {
        let timeout = Duration::from_secs(if load == 0 { 2 } else { 5 });
        let began = Instant::now();
        loop {
            let log = self.read()?;
            if !log["ups"][index].is_null() {
                ensure!(log["ups"][index + 1].is_null(), "extra up at {index}");
                return Ok(log);
            }
            ensure!(
                began.elapsed() < timeout,
                "no mouseUp at index {index} after {timeout:?} with load={load}"
            );
            sleep_ms(20);
        }
    }
}
