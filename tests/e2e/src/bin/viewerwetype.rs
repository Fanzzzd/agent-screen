//! Exercise native pinyin composition in Field through the Viewer Portal.
//! Requires a local Mac with an active Pinyin input source. Moves the pointer
//! and types in the test app only after checking its process and display.
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};

use agent_screen_tests::{
    Control, check, command, e2e_main, e2e_println, field_app, hid, json, kill_ours, locked,
    now_ms, our_binary, out, own_input_now, probe, run, sign_step, skip, sleep_ms, start_test_app,
    stop_test_app, tool, wait_for_idle,
};
use anyhow::{Context, Result, bail};
use serde_json::Value;

const KEY: &str = "viewerwetype";
/// n, i, h, a, o on a US keyboard.
const LETTERS: [u16; 5] = [45, 34, 4, 0, 31];
const ONE: u16 = 18;
const SPACE: u16 = 49;
const RETURN: u16 = 36;
const ESCAPE: u16 = 53;

fn main() -> ExitCode {
    e2e_main(|| {
        let source = probe(&["source"]).unwrap_or_default();
        let pinyin = source.to_lowercase().contains("pinyin")
            || source.starts_with("com.apple.inputmethod.SCIM");
        if !pinyin {
            skip(&format!(
                "select a pinyin input method (WeType or Pinyin - Simplified) first; the input source is {source}"
            ));
        }
        if locked() {
            skip("the screen is locked, and this test types with the real keyboard");
        }
        run(|| {
            let field = field_app()?;
            // A fresh app, so its log is this run's.
            stop_test_app();
            let log = std::env::var("E2E_LOG")
                .unwrap_or_else(|_| out().join("viewerwetype-app.log").display().to_string());
            // SAFETY: the script is still single-threaded here: no thread that reads the environment has started yet.
            unsafe { std::env::set_var("E2E_LOG", &log) };
            start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
            let control = Control::connect()?;
            let pointer = hid(&["where"])?;
            let front = probe(&["frontpid"])?;
            let mut typed = false;
            let result = test(&control, &field, &source, &mut typed);
            // A composition left in the Viewer, or anywhere the keys went, is
            // cancelled, so no letter stays typed.
            let left = control.call("debugViewer", json!({})).ok();
            let composing = left.as_ref().is_none_or(|v| v["marked"].is_string());
            if typed && (result.is_err() || composing) {
                hid(&["key", &ESCAPE.to_string()]).ok();
            }
            control
                .call("debugShow", json!({ "surface": "collapse" }))
                .ok();
            kill_ours(our_binary("Field"));
            if let Some((x, y)) = pointer.split_once(' ') {
                hid(&["warp", x, y]).ok();
            }
            if probe(&["frontpid"])? != front {
                probe(&["activate", front.trim()])?;
            }
            e2e_println!("     the app's log: {log}");
            stop_test_app();
            result
        })
    })
}

/// `[x, y, width, height]` from a JSON array.
fn rect(v: &Value) -> Option<[f64; 4]> {
    let a = v.as_array()?;
    Some([
        a.first()?.as_f64()?,
        a.get(1)?.as_f64()?,
        a.get(2)?.as_f64()?,
        a.get(3)?.as_f64()?,
    ])
}

fn intersects(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[0] + b[2] && b[0] < a[0] + a[2] && a[1] < b[1] + b[3] && b[1] < a[1] + a[3]
}

/// One word typed and picked.
struct Case {
    name: &'static str,
    /// Click Field's text first, and wait for the focus lookup.
    click: bool,
    /// Press Return first, and type at once after it.
    after_return: bool,
    pick: u16,
}

/// A window of the input method on screen: its number and its frame.
type Shown = (u64, [f64; 4]);

/// What `imetype` wrote: when the first letter and the pick went down, and
/// the input method's windows on screen at each listing.
#[derive(Default)]
struct Typed {
    first_key: u128,
    pick: u128,
    listings: Vec<(u128, Vec<Shown>)>,
    abort: Option<String>,
    tap: bool,
}

fn parse(file: &Path) -> Typed {
    let mut typed = Typed::default();
    let (mut letters, mut picking) = (false, false);
    for line in fs_err::read_to_string(file).unwrap_or_default().lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let t = u128::from(v["t"].as_u64().unwrap_or(0));
        if v["tap"].as_bool() == Some(true) {
            typed.tap = true;
        }
        if let Some(why) = v["abort"].as_str() {
            typed.abort = Some(why.into());
        }
        match v["mark"].as_str() {
            Some("letters") => letters = true,
            Some("pick") => picking = true,
            _ => {}
        }
        if v["key"].is_number() {
            if picking && typed.pick == 0 {
                typed.pick = t;
            } else if letters && typed.first_key == 0 {
                typed.first_key = t;
            }
        }
        if let Some(windows) = v["windows"].as_array() {
            let shown = windows
                .iter()
                .filter_map(|w| {
                    Some((
                        w["id"].as_u64()?,
                        [
                            w["x"].as_f64()?,
                            w["y"].as_f64()?,
                            w["w"].as_f64()?,
                            w["h"].as_f64()?,
                        ],
                    ))
                })
                .collect();
            typed.listings.push((t, shown));
        }
    }
    typed
}

fn viewer(control: &Control) -> Value {
    control.call("debugViewer", json!({})).unwrap_or_default()
}

struct Bench<'a> {
    control: &'a Control,
    saved: PathBuf,
    at: (f64, f64),
    imetype: PathBuf,
    agent_display: [f64; 4],
    pid: u64,
    display: u64,
    source: &'a str,
}

impl Bench<'_> {
    fn viewer(&self) -> Value {
        viewer(self.control)
    }

    fn read(&self) -> (String, String) {
        let line = fs_err::read_to_string(&self.saved).unwrap_or_default();
        let mut parts = line.split('\t').map(str::to_string);
        (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default().trim().to_string(),
        )
    }
}

struct Run {
    before: Value,
    after: Value,
    routes_before: usize,
    text_before: String,
    text: String,
    held: Vec<(u128, String, String)>,
    marked: String,
    typed: Typed,
}

fn cases() -> [Case; 4] {
    [
        Case {
            name: "1 after a click",
            click: true,
            after_return: false,
            pick: ONE,
        },
        Case {
            name: "1 after a second click",
            click: true,
            after_return: false,
            pick: ONE,
        },
        Case {
            name: "Space after a commit",
            click: false,
            after_return: false,
            pick: SPACE,
        },
        Case {
            name: "1 at once after Return",
            click: false,
            after_return: true,
            pick: ONE,
        },
    ]
}

fn prepare_case(b: &Bench, case: &Case) -> Result<(Value, usize, String)> {
    let name = case.name;
    if case.click {
        if b.viewer()["portalActive"] == true {
            hid(&["warp", "8", "8"])?;
            sleep_ms(100);
        }
        hid(&["click", &b.at.0.to_string(), &b.at.1.to_string(), "--stay"])?;
        sleep_ms(350);
    }
    let before = b.viewer();
    if probe(&["frontpid"])?.trim() != b.pid.to_string()
        || before["portalDisplay"] != b.display
        || before["portalActive"] != true
    {
        bail!("{name}: Field does not own the keyboard on the active Portal display");
    }
    // The user may have switched since the script began.
    if before["source"] != "inputMethod" {
        bail!(
            "{name}: the input source is now a keyboard layout ({}); nothing typed",
            probe(&["source"]).unwrap_or_default()
        );
    }
    let routes_before = before["routes"].as_array().map_or(0, Vec::len);
    let (text_before, _) = {
        sleep_ms(150);
        b.read()
    };
    Ok((before, routes_before, text_before))
}

fn type_case(
    b: &Bench,
    index: usize,
    case: &Case,
    prepared: (Value, usize, String),
    any_typed: &mut bool,
) -> Result<Run> {
    let name = case.name;
    let (before, routes_before, text_before) = prepared;
    let mut steps: Vec<String> = Vec::new();
    if case.after_return {
        steps.extend([format!("k:{RETURN}"), "w:30".into()]);
    }
    steps.push("m:letters".into());
    for code in LETTERS {
        steps.extend([format!("k:{code}"), "w:90".into()]);
    }
    steps.extend([
        "w:400".into(),
        "m:pick".into(),
        format!("k:{}", case.pick),
        "w:400".into(),
    ]);
    let events = out().join(format!("viewerwetype-{index}.jsonl"));
    *any_typed = true;
    let mut child = command(&b.imetype)
        .arg(&events)
        .args(&steps)
        .stdout(Stdio::null())
        .spawn()?;
    // Field meanwhile: every text it held, and any text it marked. And
    // the caret the Viewer gives the input method, once it composes.
    let mut held: Vec<(u128, String, String)> = Vec::new();

    let status = loop {
        own_input_now();
        let now = b.read();
        if held
            .last()
            .is_none_or(|(_, t, m)| (t, m) != (&now.0, &now.1))
        {
            held.push((now_ms(), now.0, now.1));
        }
        if let Some(status) = child.try_wait()? {
            break status;
        }
        sleep_ms(40);
    };
    own_input_now();
    sleep_ms(400);
    let (text, marked) = b.read();
    let after = b.viewer();
    let typed = parse(&events);
    if let Some(why) = &typed.abort {
        bail!("{name}: stopped, {why}; Escape pressed");
    }
    check(
        &format!("{name}: the keys were typed"),
        status.success(),
        format!("imetype {status}"),
    );
    Ok(Run {
        before,
        after,
        routes_before,
        text_before,
        text,
        held,
        marked,
        typed,
    })
}

fn check_routes(case: &Case, run: &Run) {
    let routes = run.after["routes"].as_array().map_or(0, Vec::len);
    check(
        &format!("{}: Field receives the keyboard directly", case.name),
        routes == run.routes_before,
        format!("{} -> {routes}", run.routes_before),
    );
}

fn check_field_text(case: &Case, run: &Run) {
    let name = case.name;
    let (before, after) = (&run.before, &run.after);
    let (text_before, text) = (run.text_before.as_str(), run.text.as_str());
    let held = &run.held;
    let prefix = if case.after_return {
        format!("{text_before}\n")
    } else {
        text_before.to_string()
    };
    let got = text.strip_prefix(&prefix).map(str::to_string);
    e2e_println!("     {name}: Field {text_before:?} → {text:?}");
    let chinese =
        |t: &str| !t.is_empty() && t.chars().all(|c| ('\u{3400}'..='\u{9fff}').contains(&c));
    check(
        &format!("{name}: Field got the candidate's Chinese text, and no letter"),
        got.as_deref().is_some_and(chinese),
        format!("{text_before:?} → {text:?}"),
    );
    check(
        &format!("{name}: Field composed the word natively"),
        held.iter().any(|(_, _, m)| !m.is_empty()),
        format!("{held:?}"),
    );
    check(
        &format!("{name}: no composition was dropped for a password field"),
        after["secureFound"] == before["secureFound"],
        format!("{} → {}", before["secureFound"], after["secureFound"]),
    );
    check(
        &format!("{name}: the composition ended"),
        after["marked"].is_null() && run.marked.is_empty(),
        format!("marked {}", after["marked"]),
    );
}

fn check_candidates(b: &Bench, case: &Case, run: &Run) {
    let name = case.name;
    let typed = &run.typed;
    // The candidate window: a window of the input method that was not
    // up before the first letter, which leaves out its mode badge or
    // toolbar. From 250 ms after the first letter, by when the input
    // method has drawn it, to the pick.
    let standing: Vec<u64> = typed
        .listings
        .iter()
        .filter(|(t, _)| *t < typed.first_key)
        .flat_map(|(_, shown)| shown.iter().map(|(id, _)| *id))
        .collect();
    let candidates = |shown: &[Shown]| -> Vec<[f64; 4]> {
        shown
            .iter()
            .filter(|(id, frame)| !standing.contains(id) && frame[2] >= 40.0 && frame[3] >= 20.0)
            .map(|(_, frame)| *frame)
            .collect()
    };
    let composing: Vec<Vec<[f64; 4]>> = typed
        .listings
        .iter()
        .filter(|(t, _)| *t >= typed.first_key + 250 && *t < typed.pick)
        .map(|(_, shown)| candidates(shown))
        .collect();
    let up: Vec<[f64; 4]> = composing.iter().flatten().copied().collect();
    let gone = composing.iter().filter(|shown| shown.is_empty()).count();
    let span = |i: usize| {
        let values = up.iter().map(|r| r[i]);
        values.clone().fold(f64::MIN, f64::max) - values.fold(f64::MAX, f64::min)
    };
    let moved = if up.is_empty() {
        (0.0, 0.0)
    } else {
        (span(0), span(1))
    };
    e2e_println!(
        "     {name}: candidates up in {} of {} listings, first at {:?}, moved {:.0} x {:.0} pt{}",
        composing.len() - gone,
        composing.len(),
        up.first(),
        moved.0,
        moved.1,
        if typed.tap {
            ""
        } else {
            "; imetype could not watch for your input"
        },
    );
    // Apple's Pinyin draws its candidates in another process: nothing
    // to watch then.
    if up.is_empty() && !b.source.contains("wetype") {
        e2e_println!(
            "     {name}: no candidate window of {} seen; its place is not checked",
            b.source
        );
        return;
    }
    check(
        &format!("{name}: the candidates stayed up while the letters were typed"),
        !up.is_empty() && gone <= 1,
        format!("gone in {gone} of {} listings", composing.len()),
    );
    check(
        &format!("{name}: the candidates stay on Field's Agent Display"),
        up.iter().all(|r| intersects(*r, b.agent_display)),
        format!("{up:?} on {:?}", b.agent_display),
    );
    check(
        &format!("{name}: the candidates did not jump"),
        !up.is_empty() && moved.0 <= 12.0 && moved.1 <= 12.0,
        format!("moved {:.0} x {:.0} pt", moved.0, moved.1),
    );
}

fn test(control: &Control, field: &Path, source: &str, any_typed: &mut bool) -> Result<()> {
    let saved = out().join("viewerwetype-field.txt");
    fs_err::remove_file(&saved).ok();
    kill_ours(our_binary("Field"));
    let (width, height) = (900.0, 600.0);
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": KEY, "title": "Viewer WeType", "width": width, "height": height }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    let launched = control.call(
        "launchApp",
        json!({ "sessionKey": KEY, "displayId": id, "app": &field.to_string_lossy(),
                "environment": { "FIELD_OUT": &saved.to_string_lossy() } }),
    )?;
    sleep_ms(800);
    let windows = control.call("listWindows", json!({ "sessionKey": KEY, "displayId": id }))?;
    let window = windows["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["title"] == "Field"))
        .context(format!("no Field window: {windows}"))?;
    let number = |name: &str| window[name].as_f64().unwrap_or(0.0);
    let agent_display: Vec<f64> = probe(&["bounds", &id.to_string()])?
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    let agent_display: [f64; 4] = agent_display
        .try_into()
        .ok()
        .context("the display's bounds")?;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let shown = viewer(control);

    let image = rect(&shown["image"]).context("no Viewer image")?;
    // Field's text view fills its content, 300 points high under the title
    // bar: a point 100 points down it, in the Viewer's picture on the
    // user's screen.
    let content_top = number("y") + number("height") - 300.0;
    let at = (
        image[0] + (number("x") + number("width") / 2.0) / width * image[2],
        image[1] + (content_top + 100.0) / height * image[3],
    );
    let bench = Bench {
        control,
        saved,
        at,
        imetype: tool("imetype")?,
        agent_display,
        pid: launched["pid"].as_u64().context("no Field pid")?,
        display: id,
        source,
    };
    sign_step("typing with your keyboard", "正在使用你的键盘，请勿操作");
    if !wait_for_idle() {
        bail!("the screen is locked");
    }
    for (index, case) in cases().iter().enumerate() {
        let prepared = prepare_case(&bench, case)?;
        let run = type_case(&bench, index, case, prepared, any_typed)?;
        check_routes(case, &run);
        check_field_text(case, &run);
        check_candidates(&bench, case, &run);
    }
    control.call("endDisplay", json!({ "sessionKey": KEY, "displayId": id }))?;
    Ok(())
}
