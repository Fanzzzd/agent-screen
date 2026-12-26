use crate::{Control, Rect, Value, e2e_println, hid, json, probe, sh, sleep_ms};
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Open the stage: a display the size of a laptop screen, where the Viewer
/// opens out of the user's sight.
pub fn open_stage(control: &Control) -> Result<u64> {
    let stage = control.call(
        "createDisplay",
        json!({ "sessionKey": "stage", "title": "Stage", "width": 1728, "height": 1117 }),
    )?;
    control.call(
        "debugShow",
        json!({ "surface": "stage", "displayId": stage["displayId"] }),
    )?;
    stage["displayId"].as_u64().context("no stage display id")
}

/// A stage that supplies the user-display role to the normal window
/// ownership rules. The independent sighting watcher still sees hardware.
pub fn open_user_stage(control: &Control) -> Result<u64> {
    let id = open_stage(control)?;
    control.call(
        "debugShow",
        json!({ "surface": "userStage", "displayId": id }),
    )?;
    Ok(id)
}

/// Let Continue on display `id`: a real click in the Viewer took the
/// display over, and this hands it back to the agent.
pub fn let_continue(control: &Control, id: u64) -> Result<()> {
    control.call(
        "debugShow",
        json!({ "surface": "primary", "displayId": id }),
    )?;
    sleep_ms(300);
    Ok(())
}

/// The window on display `id` whose title starts with `prefix`, as
/// `listWindows` lists it for the session `key`.
pub fn window_titled(control: &Control, key: &str, id: u64, prefix: &str) -> Result<Value> {
    let listed = control.call("listWindows", json!({ "sessionKey": key, "displayId": id }))?;
    listed["windows"]
        .as_array()
        .and_then(|w| {
            w.iter()
                .find(|w| w["title"].as_str().is_some_and(|t| t.starts_with(prefix)))
                .cloned()
        })
        .with_context(|| format!("no {prefix} window on the display"))
}

/// The window on display `id` whose title starts with `prefix`, when it
/// shows, as `listWindows` lists it for no session.
pub fn find_window_titled(control: &Control, id: u64, prefix: &str) -> Result<Option<Value>> {
    let listed = control.call("listWindows", json!({ "displayId": id }))?;
    Ok(listed["windows"].as_array().and_then(|w| {
        w.iter()
            .find(|w| w["title"].as_str().is_some_and(|t| t.starts_with(prefix)))
            .cloned()
    }))
}

/// tools/login.swift's window, whose title says which field has focus and
/// what each holds: "login focus=user|password|none text=USER|PASSWORD key=0|1".
pub fn login_window(control: &Control, id: u64) -> Result<Option<Value>> {
    find_window_titled(control, id, "login")
}

/// [`login_window`]'s title; empty when it doesn't show.
pub fn login_title(control: &Control, id: u64) -> String {
    login_window(control, id)
        .ok()
        .flatten()
        .and_then(|w| w["title"].as_str().map(String::from))
        .unwrap_or_default()
}

/// Wait up to 5 s for [`login_window`] to say what its fields hold.
pub fn wait_login_window(control: &Control, id: u64) -> Result<Value> {
    let mut window = None;
    for _ in 0..50 {
        window = login_window(control, id)?.filter(|w| w["title"] != "login");
        if window.is_some() {
            break;
        }
        sleep_ms(100);
    }
    window.context("no login window")
}

/// Start recording the stage display, the stand-in for the user's screen,
/// through Agent Screen's own recording. `stage` is the connection that opened
/// it. Unlike `screencapture -R`, it lays no dimming veil over the other
/// displays, which the Viewer would show.
pub fn record_stage(stage: &Control, id: u64) -> Result<PathBuf> {
    let started = stage.call(
        "recordStart",
        json!({ "sessionKey": "stage", "displayId": id }),
    )?;
    Ok(PathBuf::from(
        started["video"].as_str().context("no video path")?,
    ))
}

/// Stop the stage recording and write the part of it showing `region`, in
/// global points, to `clip` at 30 fps, `width` pixels wide.
pub fn cut_stage(
    stage: &Control,
    id: u64,
    video: &Path,
    region: Rect,
    clip: &Path,
    width: u32,
) -> Result<()> {
    stage.call(
        "recordStop",
        json!({ "sessionKey": "stage", "displayId": id }),
    )?;
    let bounds: Vec<f64> = probe(&["bounds", &id.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    let [x, y, w, _] = bounds[..] else {
        bail!("no bounds for display {id}");
    };
    let pixels: f64 = sh(
        "ffprobe",
        &[
            "-v",
            "error",
            "-select_streams",
            "v:0",
            "-show_entries",
            "stream=width",
            "-of",
            "csv=p=0",
            &video.to_string_lossy(),
        ],
    )?
    .trim()
    .parse()?;
    let scale = pixels / w;
    let [rx, ry, rw, rh] = region;
    let crop = format!(
        "crop={}:{}:{}:{},fps=30,scale={width}:-2:flags=lanczos",
        (rw * scale).round(),
        (rh * scale).round(),
        ((rx - x) * scale).round(),
        ((ry - y) * scale).round()
    );
    let output = Command::new("ffmpeg")
        .args(["-y", "-loglevel", "error", "-i"])
        .arg(video)
        .args([
            "-vf", &crop, "-an", "-c:v", "libx264", "-pix_fmt", "yuv420p", "-crf", "18",
        ])
        .arg(clip)
        .output()
        .context("ffmpeg can't start")?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr));
    }
    fs_err::remove_file(video).ok();
    fs_err::remove_file(video.with_extension("timeline.jsonl")).ok();
    Ok(())
}

/// The US key code of a character the scripts type.
fn key_code(ch: char) -> Option<u8> {
    Some(match ch {
        'a' => 0,
        's' => 1,
        'd' => 2,
        'f' => 3,
        'h' => 4,
        'g' => 5,
        'z' => 6,
        'x' => 7,
        'c' => 8,
        'v' => 9,
        'b' => 11,
        'q' => 12,
        'w' => 13,
        'e' => 14,
        'r' => 15,
        'y' => 16,
        't' => 17,
        '1' => 18,
        '2' => 19,
        'o' => 31,
        'u' => 32,
        'i' => 34,
        'p' => 35,
        'l' => 37,
        'j' => 38,
        'k' => 40,
        'n' => 45,
        'm' => 46,
        ' ' => 49,
        '.' => 47,
        ',' => 43,
        _ => return None,
    })
}

/// Type in the Viewer as the user, through its own key handler, with
/// `gap_ms` after each key.
pub fn type_in_viewer(control: &Control, text: &str, gap_ms: u64) -> Result<()> {
    for ch in text.chars() {
        let lower = ch.to_ascii_lowercase();
        control.call(
            "debugViewerInput",
            json!({ "kind": "key", "code": key_code(lower), "shift": u8::from(ch != lower) }),
        )?;
        sleep_ms(gap_ms);
    }
    Ok(())
}

fn support() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default())
        .join("Library/Application Support/Agent Screen")
}

/// For recordings: the user's chosen agent display wallpaper, if any,
/// moved aside, and `picture` put in its place, as the app's wallpaper
/// setting keeps it. Give the result to `put_back_wallpaper`.
pub fn wear_wallpaper(picture: &Path) -> Option<(PathBuf, Vec<u8>)> {
    let saved = fs_err::read_dir(support()).ok().and_then(|entries| {
        entries.flatten().map(|e| e.path()).find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("wallpaper-"))
        })
    });
    let saved = saved.and_then(|path| {
        let bytes = fs_err::read(&path).ok()?;
        fs_err::remove_file(&path).ok()?;
        Some((path, bytes))
    });
    fs_err::copy(picture, support().join("wallpaper-recording.png")).ok();
    saved
}

pub fn put_back_wallpaper(saved: Option<(PathBuf, Vec<u8>)>) {
    fs_err::remove_file(support().join("wallpaper-recording.png")).ok();
    if let Some((path, bytes)) = saved {
        fs_err::write(path, bytes).ok();
    }
}

/// Exercise the live Portal on a local Mac. The HID fixture refuses to run in a VM.
pub fn viewer_pointer(
    control: &Control,
    display: u64,
    from: (f64, f64),
    to: Option<(f64, f64)>,
) -> Result<()> {
    let viewer = control.call("debugViewer", json!({}))?;
    anyhow::ensure!(
        viewer["display"] == display
            && viewer["portalTap"] == true
            && viewer["portalActive"] == false,
        "expected an idle Viewer on {display}"
    );
    let [x, y, width, height]: Rect = serde_json::from_value(viewer["image"].clone())?;
    let (dx, dy) = to.map_or((0., 0.), |end| {
        ((end.0 - from.0) * width, (end.1 - from.1) * height)
    });
    let timing = hid(&[
        "viewer",
        &display.to_string(),
        &x.to_string(),
        &y.to_string(),
        &width.to_string(),
        &height.to_string(),
        &(x + width * from.0).to_string(),
        &(y + height * from.1).to_string(),
        &dx.to_string(),
        &dy.to_string(),
    ])?;
    if !timing.is_empty() {
        crate::e2e_eprintln!("{timing}");
    }
    Ok(())
}

/// Press a key as the user's keyboard does. macOS gives it to the front
/// app, so this fails unless that is `pid`: the key may not reach an app
/// of the user's.
pub fn press_key_in(pid: i64, code: u16) -> Result<()> {
    hid(&["key", &code.to_string(), "0", &pid.to_string()]).map(drop)
}

/// A rect from a debug answer: [x, y, width, height].
pub fn rect(v: &Value) -> Option<[f64; 4]> {
    let at = |i: usize| v.get(i).and_then(Value::as_f64);
    Some([at(0)?, at(1)?, at(2)?, at(3)?])
}

/// How long an action waits for your app to leave the front in
/// `press_let_continue`; the button shows halfway through.
const FRONT_WAIT_MS: u64 = 8000;

/// Run `call`, an action that waits for your app to leave the front, and
/// press the Viewer's Let the agent continue once it shows: one real click,
/// and none after the call answered. The button shows only while a call
/// waits. The error says what the Viewer showed instead.
pub fn press_let_continue<T>(
    control: &Control,
    call: impl FnOnce() -> T,
) -> Result<(T, Result<()>)> {
    control.call("debugFrontWait", json!({ "ms": FRONT_WAIT_MS }))?;
    let answered = AtomicBool::new(false);
    Ok(std::thread::scope(|scope| {
        let presser = scope.spawn(|| press_while_waiting(&answered));
        let reply = call();
        answered.store(true, Ordering::Release);
        let pressed = presser
            .join()
            .unwrap_or_else(|_| Err(anyhow::anyhow!("the presser panicked")));
        (reply, pressed)
    }))
}

fn press_while_waiting(answered: &AtomicBool) -> Result<()> {
    let control = Control::connect()?;
    let until = Instant::now() + Duration::from_millis(FRONT_WAIT_MS);
    loop {
        let viewer = control.call("debugViewer", json!({}))?;
        if answered.load(Ordering::Acquire) || Instant::now() >= until {
            bail!("no Let the agent continue: {viewer}");
        }
        if let (Some(frame), Some(button)) = (rect(&viewer["frame"]), rect(&viewer["letContinue"]))
        {
            let x = frame[0] + button[0] + button[2] / 2.0;
            let y = frame[1] + button[1] + button[3] / 2.0;
            e2e_println!("     actual HID click Let the agent continue at ({x}, {y})");
            hid(&["click", &x.to_string(), &y.to_string()])?;
            return Ok(());
        }
        sleep_ms(100);
    }
}
