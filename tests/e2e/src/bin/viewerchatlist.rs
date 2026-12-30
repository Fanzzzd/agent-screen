//! Check native contact, avatar and window button clicks on a local Mac.
use agent_screen_model::model::shot_scale;
use agent_screen_tests::{
    Control, Rect, chat_list_app, e2e_println, hid, json, kill_ours, on_screen, our_binary, out,
    run_e2e_only_en, sleep_ms, window_titled,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant},
};

const KEY: &str = "viewerchatlist";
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
        let result = list.measure(&made);
        kill_ours(our_binary("ChatList"));
        list.control
            .call("endDisplay", json!({"sessionKey":KEY,"displayId":id}))?;
        result
    })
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

    fn measure(&self, made: &Value) -> Result<()> {
        require_user_display(&self.control)?;
        let launched = self.control.call(
            "launchApp",
            json!({
                "sessionKey":KEY,"displayId":self.id,"app":chat_list_app()?,
                "environment":{"CHATLIST_STATE":self.state,"CHATLIST_IDLE_CLICKS":"3"}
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
        ensure!(viewer["portalTap"] == true, "Portal tap unavailable");

        let size = (
            made["width"].as_f64().context("width")?,
            made["height"].as_f64().context("height")?,
        );
        let scale = shot_scale(size);
        let x = window["x"].as_f64().context("x")? / scale;
        let y = window["y"].as_f64().context("y")? / scale;
        require_user_display(&self.control)?;
        ensure!(
            viewer["portalActive"] == false,
            "pointer already in the Viewer"
        );
        let home = hid(&["where"])?;
        let result = self.contacts(
            &state,
            size,
            x,
            y,
            launched["pid"].as_u64().context("fixture pid")?,
        );
        if let [x, y] = home.split_whitespace().collect::<Vec<_>>()[..] {
            hid(&["warp", x, y])?;
        }
        result
    }

    fn contacts(&self, state: &Value, size: (f64, f64), x: f64, y: f64, pid: u64) -> Result<()> {
        let play = |dx: f64, dy: f64, operation: &str| -> Result<()> {
            let viewer = self.control.call("debugViewer", json!({}))?;
            ensure!(viewer["display"] == self.id, "Viewer changed displays");
            let image: Rect = serde_json::from_value(viewer["image"].clone())?;
            let (px, py) = on_screen(image, size, x + dx, y + dy);
            let result = hid(&[
                "portal",
                &self.id.to_string(),
                &image[0].to_string(),
                &image[1].to_string(),
                &image[2].to_string(),
                &image[3].to_string(),
                &px.to_string(),
                &py.to_string(),
                operation,
                &pid.to_string(),
            ])?;
            e2e_println!("{operation} {result}");
            let after = self.control.call("debugViewer", json!({}))?;
            ensure!(
                after["portalActive"] == false && after["portalSurrogate"].is_null(),
                "cursor still inside after exit"
            );
            Ok(())
        };
        for (index, row) in ["bob", "carol", "dave", "alice", "carol", "bob", "dave"]
            .into_iter()
            .enumerate()
        {
            let [left, top, width, height]: Rect =
                serde_json::from_value(state["rows"][row].clone())?;
            let avatar = index % 2 == 1;
            let offset = if avatar { 26. } else { width / 2. };
            let drag = index == 6;
            let field = if avatar { "profile" } else { "selected" };
            let before = self.read()?;
            ensure!(before[field] != row, "already on {field}={row}");
            play(
                left + offset,
                top + height / 2.,
                if drag { "drag" } else { "click" },
            )?;
            let log = self.wait_for(&format!("mouseUp {index}"), |s| !s["ups"][index].is_null())?;
            ensure!(log["ups"][index + 1].is_null(), "extra up at {index}");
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
        let [cx, cy]: [f64; 2] = serde_json::from_value(state["close"].clone())?;
        for count in 1..=3 {
            play(cx, cy - 3., "close")?;
            let log = self.wait_for(&format!("close request {count}"), |s| {
                s["closeRequests"].as_u64().is_some_and(|n| n >= count)
            })?;
            ensure!(
                log["closeRequests"] == count,
                "expected {count} close requests, got {}",
                log["closeRequests"]
            );
        }
        // The strip below the menu bar and above the window is bare desktop.
        ensure!(y > 60., "no bare desktop above the window at y={y}");
        play(0., 45. - y, "sweeps")?;
        Ok(())
    }

    fn wait_for(&self, event: &str, ready: impl Fn(&Value) -> bool) -> Result<Value> {
        let timeout = Duration::from_secs(2);
        let began = Instant::now();
        loop {
            let log = self.read()?;
            if ready(&log) {
                return Ok(log);
            }
            ensure!(
                began.elapsed() < timeout,
                "no {event} after {timeout:?}, observed {log}"
            );
            sleep_ms(20);
        }
    }
}
