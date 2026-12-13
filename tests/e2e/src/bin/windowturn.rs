//! Two agent sessions take turns at one window with no card (ADR 0030).
//!
//! Two sessions over MCP, each with one display, and Field, a
//! single-window app:
//!
//! - A launches Field and reads it. B's `place_window` with a 3 s timeout
//!   answers `window_pending` with an entry `st: "wait"`, `pst: "use"`, no
//!   card shows, and A's tile line and next reply name the waiter (`n: 1`);
//! - A says `free`: B's `place_window` takes it at once (`ev: "got"`), and
//!   A's next reply reads `ev: "went"`, `why: "free"`: it comes back;
//! - B says `done`: it goes back to A by itself (`ev: "back"`);
//! - idle: with the idle line at 2 s, B takes it again and makes no call;
//!   it goes back to A, and B reads `why: "idle"`;
//! - dismissal: B takes it again and the user closes B's display
//!   (`debugShow dismiss-confirm`): it goes back to A, never to the user's
//!   screen, and B's next display, which may reuse the id, inherits no
//!   turn and pulls nothing back;
//! - Take Back: B takes it once more and the user takes it back from B's
//!   display (`debugTakeBack`): it is the user's, with no turn, and
//!   nothing brings it back to A;
//! - a Protected App's window still asks on a card, and Hand Over moves it.
//!
//!     `AGENTSCREEN_INSTANCE=e2e` cargo e2e windowturn
//!
//! Makes exactly 3 displays, one at a time. No real pointer or keyboard input. The Take
//! Back puts Field's window on the user's main screen until Field quits;
//! none of the user's windows moves.

use std::process::ExitCode;
use std::time::{Duration, Instant};

use agent_screen_tests::{
    Control, McpClient, ToolResult, Value, allow_on_your_screen, check, e2e_eprintln, field_app,
    instance, json, out, pid_of, probe, put_back_autonomy, run, set_autonomy_file, sh_lenient,
    sign_step, sleep_ms, start_test_app, stop_test_app, tool_app_as, windows_of,
};
use anyhow::{Context, Result};

/// The Field copy the e2e file lists as a Protected App.
const GUARD_BUNDLE: &str = "app.agentscreen.e2e.turnguard";

fn main() -> ExitCode {
    if instance().as_deref() != Some("e2e") {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    let tag = format!("--windowturn-{}", std::process::id());
    run(|| {
        // A fresh instance reads the file at launch.
        stop_test_app();
        let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [GUARD_BUNDLE] }))?;
        let result = start_test_app(&[("AGENTSCREEN_LANG", "en")])
            .and_then(|()| field_app().map(|_| ()))
            .and_then(|()| test(&tag));
        // Field goes before the app quits: a window left on a display the
        // quit removes would show on the user's screen until Field ends.
        sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", &tag]);
        for name in ["field", "guard"] {
            let pattern = format!("{}-{name}", tag.trim_start_matches('-'));
            for _ in 0..30 {
                if pid_of(&pattern).is_none() {
                    break;
                }
                sleep_ms(100);
            }
        }
        stop_test_app();
        put_back_autonomy(before);
        result
    })
}

/// A display's bounds in global points.
fn bounds_of(display: u64) -> Result<[f64; 4]> {
    let b: Vec<f64> = probe(&["bounds", &display.to_string()])?
        .split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect();
    anyhow::ensure!(b.len() == 4, "no bounds for display {display}");
    Ok([b[0], b[1], b[2], b[3]])
}

/// Whether window `window` of `pid` has its center on display `display`.
fn on(pid: u32, window: u64, display: u64) -> bool {
    let Ok([x, y, w, h]) = bounds_of(display) else {
        return false;
    };
    windows_of(pid).into_iter().any(|f| {
        let (cx, cy) = (f.x + f.width / 2.0, f.y + f.height / 2.0);
        f.id == window && cx >= x && cy >= y && cx < x + w && cy < y + h
    })
}

/// Whether `test` turns true within `seconds`.
fn within(seconds: u64, mut test: impl FnMut() -> bool) -> bool {
    let until = Instant::now() + Duration::from_secs(seconds);
    loop {
        if test() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        sleep_ms(250);
    }
}

/// The reply's `turns`: a key of an object reply, or the `turns: [...]`
/// line of a text reply or an error.
fn turns(reply: &ToolResult) -> Vec<Value> {
    if let Some(list) = reply.get("turns").as_array() {
        return list.clone();
    }
    reply
        .content
        .iter()
        .filter_map(|c| c.text.as_deref())
        .find_map(|text| {
            let at = text.rfind("turns: [")? + "turns: ".len();
            serde_json::Deserializer::from_str(&text[at..])
                .into_iter::<Value>()
                .next()?
                .ok()
        })
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
}

/// The reply's entry for `window`; `Null` when it has none.
fn entry(reply: &ToolResult, window: u64) -> Value {
    turns(reply)
        .into_iter()
        .find(|e| e["w"] == window)
        .unwrap_or(Value::Null)
}

/// Whether display `holder` has `window` by turn, with no move under way:
/// the move's record is written once the window has settled.
fn settled(window: u64, holder: u64) -> bool {
    Control::connect()
        .and_then(|c| c.call("debugTurn", json!({})))
        .ok()
        .and_then(|t| t["slots"].as_array().cloned())
        .is_some_and(|slots| {
            slots
                .iter()
                .any(|s| s["windowId"] == window && s["holder"] == holder && s["moving"] == false)
        })
}

/// Every Window Turn slot the app holds.
fn slots() -> Vec<Value> {
    Control::connect()
        .and_then(|c| c.call("debugTurn", json!({})))
        .ok()
        .and_then(|t| t["slots"].as_array().cloned())
        .unwrap_or_default()
}

/// Answer display `display`'s Window Request once it shows, as the card's
/// buttons do.
fn answer_soon(display: u64, give: bool) -> std::thread::JoinHandle<Result<Value>> {
    std::thread::spawn(move || {
        sleep_ms(800);
        Control::connect()?.call(
            "debugAnswerWindow",
            json!({ "displayId": display, "give": give }),
        )
    })
}

/// Two sessions, their displays and the one Field window they take turns at.
struct Scene<'a> {
    tag: &'a str,
    holder: &'a McpClient,
    asker: &'a McpClient,
    a: u64,
    b: u64,
    window: u64,
    pid: u32,
}

/// A launches Field and reads it; B waits for it with no card showing.
fn hold_and_wait<'a>(
    tag: &'a str,
    holder: &'a McpClient,
    asker: &'a McpClient,
    a: u64,
    b: u64,
) -> Result<Scene<'a>> {
    sign_step("A holds Field and B waits / A 在用，B 等待");
    let launched = holder.call(
        "launch_app",
        json!({
            "display_id": a, "app": out().join("Field.app"),
            "arguments": [format!("{tag}-field")]
        }),
    )?;
    let window = launched
        .window()
        .context("launch_app gave no window")?
        .window_id;
    // pgrep reads a pattern that starts with "--" as an option.
    let pid = pid_of(&format!("{}-field", tag.trim_start_matches('-'))).context("Field's pid")?;
    check(
        "Field opens on A's display",
        within(5, || on(pid, window, a)),
        launched.text(),
    );
    holder.tool(
        "get_window_state",
        json!({ "display_id": a, "window_id": window }),
    )?;
    let waiting = asker.begin(
        "place_window",
        json!({ "display_id": b, "window_id": window, "timeout_seconds": 3 }),
    )?;
    sleep_ms(1500);
    let icon = Control::connect()?.call("debugIcon", json!({}))?;
    check(
        "B's request opens no card",
        icon["askingCount"] == 0,
        icon.to_string(),
    );
    let line = Control::connect()?.call(
        "debugShow",
        json!({ "surface": "turn-line", "displayId": a }),
    )?;
    check(
        "A's tile says B waits for Field",
        line["line"]
            .as_str()
            .is_some_and(|l| l.contains("is waiting for Field")),
        line.to_string(),
    );
    let pending = waiting.wait()?;
    let wait = entry(&pending, window);
    check(
        "B's place_window answers window_pending with a wait entry, the holder using it",
        pending.is_error
            && pending.text().contains("window_pending")
            && wait["st"] == "wait"
            && wait["pst"] == "use"
            && wait["peer"].as_str().is_some_and(|p| !p.is_empty()),
        pending.text(),
    );
    check(
        "the window stays on A's display",
        on(pid, window, a),
        format!("window {window}"),
    );
    let told = holder.call("list_windows", json!({ "display_id": a }))?;
    check(
        "A's next reply says one session waits (n: 1)",
        entry(&told, window)["n"] == 1,
        told.text(),
    );
    Ok(Scene {
        tag,
        holder,
        asker,
        a,
        b,
        window,
        pid,
    })
}

/// A says free and B takes it at once.
fn free_and_take(scene: &Scene) -> Result<()> {
    let holder = scene.holder;
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    let window = scene.window;
    let pid = scene.pid;
    sign_step("A says free and B takes it / A 标记可拿走，B 拿走");
    let freed = holder.tool(
        "set_disposition",
        json!({ "display_id": a, "window_id": window, "turn": "free" }),
    )?;
    check("A marks it free", !freed.is_error, freed.text());
    let started = Instant::now();
    let placed = asker.tool(
        "place_window",
        json!({ "display_id": b, "window_id": window, "timeout_seconds": 10 }),
    )?;
    let ms = started.elapsed().as_millis();
    check(
        "B's place_window takes it at once with ev got, naming A",
        !placed.is_error
            && ms < 5000
            && entry(&placed, window)["ev"] == "got"
            && placed
                .get("taken_from")
                .as_str()
                .is_some_and(|l| l.contains("Holder")),
        format!("{ms} ms {}", placed.text()),
    );
    check(
        "the window is on B's display",
        within(3, || on(pid, window, b)),
        format!("window {window}"),
    );
    let told = holder.call("list_windows", json!({ "display_id": a }))?;
    let left = entry(&told, window);
    check(
        "A's next reply says it went for a while, because A marked it free",
        left["ev"] == "went" && left["why"] == "free",
        told.text(),
    );
    Ok(())
}

/// B says done and the window goes back to A.
fn done_goes_back(scene: &Scene) -> Result<()> {
    let holder = scene.holder;
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    let window = scene.window;
    let pid = scene.pid;
    sign_step("B says done and it goes back to A / B 用完，窗口回到 A");
    let done = asker.tool(
        "set_disposition",
        json!({ "display_id": b, "window_id": window, "turn": "done" }),
    )?;
    check("B marks it done", !done.is_error, done.text());
    check(
        "the window goes back to A's display by itself",
        within(10, || on(pid, window, a) && settled(window, a)),
        format!("window {window}"),
    );
    let told = holder.call("list_windows", json!({ "display_id": a }))?;
    check(
        "A's next reply says it is back",
        entry(&told, window)["ev"] == "back",
        told.text(),
    );
    let told = asker.call("list_windows", json!({ "display_id": b }))?;
    let left = entry(&told, window);
    check(
        "B's next reply says it left, because B was done",
        left["ev"] == "left" && left["why"] == "done",
        told.text(),
    );
    Ok(())
}

/// With the idle line at 2 s, B takes it again and the window goes back to A.
fn idle_goes_back(scene: &Scene) -> Result<()> {
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    let window = scene.window;
    let pid = scene.pid;
    sign_step("idle: it goes back after 2 s / 闲置 2 秒后回到 A");
    Control::connect()?.call("debugTurn", json!({ "idleMs": 2000 }))?;
    let placed = asker.tool(
        "place_window",
        json!({ "display_id": b, "window_id": window, "timeout_seconds": 10 }),
    )?;
    check(
        "B takes it again: A's free came back with the window",
        !placed.is_error && entry(&placed, window)["ev"] == "got",
        placed.text(),
    );
    check(
        "with no call from B for 2 s it goes back to A",
        within(10, || on(pid, window, a) && settled(window, a)),
        format!("window {window}"),
    );
    let told = asker.call("list_windows", json!({ "display_id": b }))?;
    let left = entry(&told, window);
    check(
        "B's next reply says it left for idle",
        left["ev"] == "left" && left["why"] == "idle",
        told.text(),
    );
    Ok(())
}

/// Dismissing B's display sends the window back to A, and B's next display inherits no turn.
fn dismiss_sends_back(scene: &mut Scene) -> Result<()> {
    let holder = scene.holder;
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    let window = scene.window;
    let pid = scene.pid;
    sign_step("dismissing B sends it back to A / 关闭 B 后窗口回到 A");
    let placed = asker.tool(
        "place_window",
        json!({ "display_id": b, "window_id": window, "timeout_seconds": 10 }),
    )?;
    check(
        "B takes it again, a visit that goes back to A",
        !placed.is_error && within(5, || on(pid, window, b) && settled(window, b)),
        placed.text(),
    );
    // The user closes B's display with the plan as it stands.
    Control::connect()?.call(
        "debugShow",
        json!({ "surface": "dismiss-confirm", "displayId": b }),
    )?;
    let mut astray = 0;
    let back = within(10, || {
        let (on_a, on_b) = (on(pid, window, a), on(pid, window, b));
        if !on_a && !on_b {
            astray += 1;
        }
        on_a && settled(window, a)
    });
    check(
        "the window goes back to A's display, never to the user's screen",
        back && astray == 0,
        format!("window {window}, {astray} look(s) off both displays"),
    );
    let told = holder.call("list_windows", json!({ "display_id": a }))?;
    check(
        "A's next reply says it is back",
        entry(&told, window)["ev"] == "back",
        told.text(),
    );
    // B goes on with a new display, which may reuse the dismissed one.
    let b = asker
        .call("create_display", json!({ "title": "Asker again" }))?
        .display_id()
        .context("B's new display")?;
    check(
        "B's new display inherits no turn",
        !slots().iter().any(|s| s["holder"] == b),
        format!("display {b}: {}", Value::Array(slots())),
    );
    // Twice the idle line: nothing pulls it onto B's new display.
    sleep_ms(4500);
    check(
        "the window stays on A's display",
        on(pid, window, a),
        format!("window {window}"),
    );
    scene.b = b;
    Ok(())
}

/// The user's Take Back leaves Field's window with no turn, and nothing brings it back.
fn take_back_ends_turn(scene: &Scene) -> Result<()> {
    let tag = scene.tag;
    let holder = scene.holder;
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    let window = scene.window;
    let pid = scene.pid;
    sign_step("Take Back ends the turn / 收回后不再轮用");
    let placed = asker.tool(
        "place_window",
        json!({ "display_id": b, "window_id": window, "timeout_seconds": 10 }),
    )?;
    check(
        "B takes it once more, a visit that would go back to A",
        !placed.is_error && within(5, || on(pid, window, b) && settled(window, b)),
        placed.text(),
    );
    // Take Back puts it on the user's main screen, on purpose; Field quits
    // once the checks are done.
    allow_on_your_screen("Field", 10_000, "Take Back sends Field's window home");
    let took = Control::connect()?.call(
        "debugTakeBack",
        json!({ "displayId": b, "windowId": window }),
    )?;
    check(
        "the user takes it back from B's display",
        took["left"] == json!(true) && !on(pid, window, b),
        took.to_string(),
    );
    check(
        "it has no turn left",
        !slots().iter().any(|s| s["windowId"] == window),
        Value::Array(slots()).to_string(),
    );
    // Twice the idle line: a return still due would have moved it.
    sleep_ms(4500);
    check(
        "nothing brings it back to A's display or B's",
        !on(pid, window, a) && !on(pid, window, b),
        format!("window {window}"),
    );
    let told = holder.call("list_windows", json!({ "display_id": a }))?;
    check(
        "A's next reply says nothing of it: it is the user's",
        entry(&told, window).is_null(),
        told.text(),
    );
    sh_lenient(
        "/usr/bin/pkill",
        &["-KILL", "-f", "--", &format!("{tag}-field")],
    );
    Control::connect()?.call("debugTurn", json!({ "idleMs": 30000 }))?;
    let icon = Control::connect()?.call("debugIcon", json!({}))?;
    check(
        "no card showed for Field",
        icon["askingCount"] == 0,
        icon.to_string(),
    );
    Ok(())
}

/// A Protected App's window still asks on a card, and Hand Over moves it.
fn protected_app_keeps_card(scene: &Scene) -> Result<()> {
    let tag = scene.tag;
    let holder = scene.holder;
    let asker = scene.asker;
    let a = scene.a;
    let b = scene.b;
    sign_step("a Protected App keeps the card / 受保护应用仍要确认");
    let guard = tool_app_as("field", "TurnGuard", "turnguard")?;
    let launched = holder.call(
        "launch_app",
        json!({
            "display_id": a, "app": guard,
            "arguments": [format!("{tag}-guard")]
        }),
    )?;
    let guarded = launched
        .window()
        .context("launch_app gave no guard window")?
        .window_id;
    let guard_pid =
        pid_of(&format!("{}-guard", tag.trim_start_matches('-'))).context("the guard's pid")?;
    let answer = answer_soon(b, true);
    let placed = asker.tool(
        "place_window",
        json!({ "display_id": b, "window_id": guarded, "timeout_seconds": 20 }),
    )?;
    let answered = answer.join().expect("answer thread");
    check(
        "B's request for the Protected App's window asks on a card",
        answered
            .as_ref()
            .is_ok_and(|a| a["answered"] == json!(true)),
        format!("{answered:?}"),
    );
    check(
        "Hand Over moves it to B",
        !placed.is_error && within(3, || on(guard_pid, guarded, b)),
        placed.text(),
    );
    Ok(())
}

fn test(tag: &str) -> Result<()> {
    let run = std::process::id();
    let (key_a, key_b) = (format!("windowturn-a-{run}"), format!("windowturn-b-{run}"));
    let holder = McpClient::start(&[
        ("CLAUDE_CODE_SESSION_ID", key_a.as_str()),
        ("E2E_CLIENT_NAME", "Claude Code"),
    ])?;
    let asker = McpClient::start(&[
        ("CLAUDE_CODE_SESSION_ID", key_b.as_str()),
        ("E2E_CLIENT_NAME", "Codex"),
    ])?;
    let a = holder
        .call("create_display", json!({ "title": "Holder" }))?
        .display_id()
        .context("A's display")?;
    let b = asker
        .call("create_display", json!({ "title": "Asker" }))?
        .display_id()
        .context("B's display")?;
    check(
        "the two sessions have two displays",
        a != b,
        format!("{a} {b}"),
    );

    let mut scene = hold_and_wait(tag, &holder, &asker, a, b)?;
    free_and_take(&scene)?;
    done_goes_back(&scene)?;
    idle_goes_back(&scene)?;
    dismiss_sends_back(&mut scene)?;
    take_back_ends_turn(&scene)?;
    protected_app_keeps_card(&scene)?;
    let b = scene.b;

    sh_lenient("/usr/bin/pkill", &["-KILL", "-f", "--", tag]);
    sleep_ms(300);
    asker.call("end_display", json!({ "display_id": b }))?;
    holder.call("end_display", json!({ "display_id": a }))?;
    asker.close();
    holder.close();
    Ok(())
}
