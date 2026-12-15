//! Measure Release Pointer on one Agent Display. Only sweep moves the mouse.
//! hand <ms> leaves native double and triple click counting to the user.
use agent_screen_tests::{
    Control, Rect, chat_list_app, e2e_println, hid, json, kill_ours, on_screen, our_binary, out,
    run_e2e_only_en, sign_step, sleep_ms, window_titled,
};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::{path::PathBuf, process::ExitCode};

const KEY: &str = "viewerchatlist";
const CAPS: [u64; 6] = [0, 8, 16, 32, 64, 120];
const N: usize = 15;

fn main() -> ExitCode {
    run_e2e_only_en(|| {
        let args: Vec<_> = std::env::args().skip(1).collect();
        let hand = match args.as_slice() {
            [mode] if mode == "sweep" => None,
            [mode, ms] if mode == "hand" => Some(ms.parse::<u64>()?),
            _ => anyhow::bail!("use sweep or hand <ms>"),
        };
        let control = Control::connect()?;
        let made = control.call(
            "createDisplay",
            json!({"sessionKey":KEY,"title":"Viewer chat list","width":1280,"height":800}),
        )?;
        let id = made["displayId"].as_u64().context("display id")?;
        let list = List {
            control,
            id,
            state: out().join(format!("chatlist-{}.json", std::process::id())),
        };
        let result = list.measure(&made, hand);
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

    fn cap(&self, ms: u64) -> Result<()> {
        let reply = self.control.call("debugReleasePointer", json!({"ms":ms}))?;
        ensure!(reply["ms"] == ms, "invalid cap {ms}");
        Ok(())
    }

    fn measure(&self, made: &Value, hand: Option<u64>) -> Result<()> {
        let idle = if hand.is_none() { N * CAPS.len() } else { 0 };
        self.control.call(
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
        if let Some(ms) = hand {
            self.cap(ms)?;
            sign_step(
                "Double and triple click one row for 20 s / 请在同一行双击和三击，持续 20 秒",
            );
            sleep_ms(20_000);
            let log = self.read()?;
            let stats = self.control.call("debugReleasePointer", json!({"ms":ms}))?;
            e2e_println!(
                "downs {}\nups {}\nreturns on down {}",
                log["downs"],
                log["ups"],
                stats["downsDuringHold"]
            );
            return Ok(());
        }
        let image: Rect = serde_json::from_value(viewer["image"].clone())?;
        let size = (
            made["width"].as_f64().context("width")?,
            made["height"].as_f64().context("height")?,
        );
        let x = window["x"].as_f64().context("x")?;
        let y = window["y"].as_f64().context("y")?;
        let mut points = Vec::new();
        for name in ["bob", "carol", "dave"] {
            let [left, top, w, h]: Rect = serde_json::from_value(state["rows"][name].clone())?;
            let (px, py) = on_screen(image, size, x + left + w / 2., y + top + h / 2.);
            points.push((name, px.to_string(), py.to_string()));
        }
        let home = hid(&["where"])?;
        let result = self.sweep(&points);
        if let [x, y] = home.split_whitespace().collect::<Vec<_>>()[..] {
            hid(&["warp", x, y])?;
        }
        result
    }

    fn sweep(&self, points: &[(&str, String, String)]) -> Result<()> {
        let mut index = 0;
        let mut both = [true; CAPS.len()];
        for load in [0, 40] {
            let mut first = None;
            for (slot, ms) in CAPS.into_iter().enumerate() {
                self.cap(ms)?;
                let mut delays = Vec::new();
                let mut hits = 0;
                for i in 0..N {
                    let (row, x, y) = &points[i % points.len()];
                    hid(&["click", x, y, "--stay"])?;
                    let log = self.wait_up(index)?;
                    let up = &log["ups"][index];
                    let down = &log["downs"][index];
                    ensure!(
                        up["row"] == *row && down["row"] == *row && up["eventInside"] == true,
                        "unexpected click {index}: {down} {up}"
                    );
                    hits += usize::from(up["pointerInside"] == true && log["selected"] == *row);
                    delays.push(up["delayMs"].as_f64().context("missing read delay")?);
                    e2e_println!("load={load} cap={ms} down={down} up={up}");
                    index += 1;
                }
                delays.sort_by(f64::total_cmp);
                e2e_println!(
                    "load={load} cap={ms}: {hits}/{N}, sorted read delays (ms) {delays:.2?}"
                );
                both[slot] &= hits == N;
                if hits == N {
                    first.get_or_insert(ms);
                }
            }
            e2e_println!("load={load}: smallest cap with {N}/{N} (ms) {first:?}");
        }
        let winner = CAPS
            .into_iter()
            .zip(both)
            .find_map(|(ms, ok)| ok.then_some(ms));
        e2e_println!("smallest cap passing both loads (ms) {winner:?}");
        Ok(())
    }

    fn wait_up(&self, index: usize) -> Result<Value> {
        for _ in 0..50 {
            let log = self.read()?;
            if !log["ups"][index].is_null() {
                ensure!(log["ups"][index + 1].is_null(), "extra up at {index}");
                return Ok(log);
            }
            sleep_ms(20);
        }
        anyhow::bail!("no mouseUp at index {index}")
    }
}
