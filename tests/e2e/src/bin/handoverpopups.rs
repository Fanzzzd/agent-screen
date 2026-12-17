//! The pop-ups of a handed-over app that draws its own (#348): a chat
//! app's profile card and its "more" menu are borderless windows of the
//! app, which it shows only while it is the front app. A background click
//! opened none, a `real_input` click opened one that closed as the user's
//! front app came back, and the agent's next click landed on the window
//! under it.
//!
//! The fixture is tools/popups.swift, twice, as two apps a stage session
//! starts on a user stand-in stage and gives to the user. The agent, over
//! MCP, takes both main windows with the user's words. "Popups" closes its
//! pop-ups once it is not the front app; "`PopupsCursor`" never closes them
//! and opens its menu at the real pointer.
//!
//! Part A, background input only:
//!
//! - A1: with Popups in the background, a background click on its avatar
//!   opens the card, which the app closes at once. The reply says the app
//!   shows pop-ups only while in front, and to use `real_input`.
//! - A2: `PopupsCursor`'s card, opened by a background click and in the
//!   agent's screenshot, closes behind the agent's back (SIGUSR1). A click
//!   aimed at the card's "more" is refused and nothing is sent: it would
//!   have landed on the main window under the card.
//! - A2: with the card open again, it closes after the click's first look
//!   and before its press, which a test hook holds back
//!   (`debugPressDelay`). The click is refused the same way and nothing
//!   is sent.
//! - A2: a press without coordinates, with the Agent Pointer left over the
//!   card's "more" and the card closed since, is refused the same way, and
//!   so is a drag that starts there.
//! - A2: with the card open again, a background click on "more" opens the
//!   menu at the real pointer, off the display. The reply says so.
//! - A right click reaches the inactive app but opens no context menu.
//!
//! Part B, your real pointer, in Auto with the hands at rest
//! (`debugActivity`) and keyholder as your front app:
//!
//! - B0: a `real_input` click on the avatar opens the card, and the card
//!   is still open when the call returns: the reply names it, Popups stays
//!   in front and the Input Grant stays open.
//! - B1: a `real_input` click on "more", the next input, opens the menu,
//!   held the same way.
//! - B2: a background click on the menu's second item chooses it. The hold
//!   ends with that input: your pointer and front app come back.
//! - A real right click holds a context menu for a real left click.
//! - B3: the card opens again with `real_input`; once it closes (SIGUSR1)
//!   the hold ends by itself.
//! - B4: a `real_input` click on the search box opens its results pop-up,
//!   held. Select All and typed text keep Popups in front, so the results
//!   for the query show; Return chooses the first result and the hold
//!   ends: your pointer and front app come back.
//!
//! Run it:
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e handoverpopups
//!     HANDOVERPOPUPS_PART=a AGENTSCREEN_INSTANCE=e2e cargo e2e handoverpopups
//!
//! Makes 2 displays: the stage and the agent's. Part A puts one small menu
//! at your pointer for about a second. Part B moves your pointer and puts a
//! small window in front on your screen for about half a minute: keep your
//! hands off the Mac. `HANDOVERPOPUPS_PART=a` or `b` runs one part. Writes
//! only the e2e instance's `autonomy-e2e.json`, and puts it back.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use agent_screen_tests::{
    Control, Holder, McpClient, ToolResult, Value, allow_on_your_screen, at_rest, check,
    e2e_only_main, e2e_println, hid, json, kill_ours, locked, our_binary, probe, put_back_autonomy,
    run, set_autonomy_file, sleep_ms, start_test_app, stop_test_app, tool_app_as,
};
use anyhow::{Context, Result, ensure};

#[path = "handoverpopups/context_menu.rs"]
mod context_menu;

fn main() -> ExitCode {
    e2e_only_main(|| {
        let part = std::env::var("HANDOVERPOPUPS_PART").unwrap_or_default();
        let (part_a, mut part_b) = (part != "b", part != "a");
        if part_b && locked() {
            e2e_println!("skip: part B moves the real pointer, and the screen is locked");
            part_b = false;
        }
        run(|| {
            stop_test_app();
            let before = set_autonomy_file(&json!({ "mode": "ask", "protected": [] }))?;
            let result =
                start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| test(part_a, part_b));
            if let Ok(control) = Control::connect() {
                control.call("debugActivity", json!({ "clear": true })).ok();
                control
                    .call("debugShow", json!({ "surface": "autonomy-ask" }))
                    .ok();
            }
            for name in ["Popups", "PopupsCursor"] {
                kill_ours(our_binary(name));
            }
            sleep_ms(500);
            stop_test_app();
            put_back_autonomy(before);
            result
        })
    })
}

/// One fixture app: its pid, its main window on the agent's display, and
/// the files it writes.
struct Fixture {
    app: &'static str,
    pid: u64,
    window: u64,
    log: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn start(
        stage: &Control,
        stage_id: u64,
        app: &'static str,
        id: &str,
        env: &[(&str, &str)],
    ) -> Result<Self> {
        let dir = std::env::temp_dir().join(format!("handoverpopups-{}", std::process::id()));
        fs_err::create_dir_all(&dir)?;
        let log = dir.join(format!("{id}.log"));
        let state = dir.join(format!("{id}.json"));
        fs_err::remove_file(&log).ok();
        let mut environment = serde_json::Map::new();
        environment.insert("POPUPS_LOG".into(), json!(log));
        environment.insert("POPUPS_STATE".into(), json!(state));
        for (k, v) in env {
            environment.insert((*k).into(), json!(v));
        }
        let path = tool_app_as("popups", app, id)?;
        let launched = stage.call(
            "launchApp",
            json!({ "displayId": stage_id, "app": path.to_str(), "environment": environment }),
        )?;
        let pid = launched["pid"].as_u64().context("the fixture's pid")?;
        let window = launched["window"]["windowId"]
            .as_u64()
            .context("the fixture's window")?;
        Ok(Self {
            app,
            pid,
            window,
            log,
            state,
        })
    }

    fn main(&self, client: &McpClient, id: u64) -> Result<agent_screen_tests::Window> {
        client
            .call("list_windows", json!({ "display_id": id }))?
            .windows()
            .unwrap_or_default()
            .into_iter()
            .find(|w| w.window_id == self.window)
            .with_context(|| format!("{}'s window left the display", self.app))
    }

    fn title(&self, client: &McpClient, id: u64) -> String {
        self.main(client, id).map(|w| w.title).unwrap_or_default()
    }

    fn state(&self) -> Value {
        fs_err::read_to_string(&self.state)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    fn log(&self) -> String {
        fs_err::read_to_string(&self.log).unwrap_or_default()
    }

    /// A point in the screenshot: `(dx, dy)` into the frame the fixture's
    /// state calls `name`, which is relative to the main window's corner.
    fn point(&self, client: &McpClient, id: u64, name: &str, at: (f64, f64)) -> Result<[f64; 2]> {
        let main = self.main(client, id)?;
        let frame = &self.state()[name];
        let f = |i: usize| frame[i].as_f64();
        let (x, y) = f(0)
            .zip(f(1))
            .with_context(|| format!("{}'s state has no {name}", self.app))?;
        Ok([main.x + x + at.0, main.y + y + at.1])
    }

    /// Close its pop-ups from outside, as when something other than the
    /// agent closes them.
    fn close_popups(&self) {
        std::process::Command::new("/bin/kill")
            .args(["-USR1", &self.pid.to_string()])
            .status()
            .ok();
    }
}

fn click(client: &McpClient, id: u64, at: [f64; 2], real: bool) -> Result<ToolResult> {
    let mut args = json!({ "display_id": id, "action": "left_click", "coordinate": at });
    if real {
        args["real_input"] = json!(true);
    }
    client.tool("computer", args)
}

/// One `computer` action on display `id`.
fn computer(client: &McpClient, id: u64, mut args: Value) -> Result<ToolResult> {
    args["display_id"] = json!(id);
    client.tool("computer", args)
}

fn test(part_a: bool, part_b: bool) -> Result<()> {
    let stage = Control::connect()?;
    let stage_id = agent_screen_tests::open_user_stage(&stage)?;
    let session = format!("handoverpopups-{}", std::process::id());
    let client = McpClient::start(&[("CLAUDE_CODE_SESSION_ID", &session)])?;
    let id = client
        .call(
            "create_display",
            json!({ "title": "Handover popups", "width": 1280, "height": 800 }),
        )?
        .display_id()
        .context("create_display gave no display_id")?;

    // A menu at another level than AppKit's own: the closed-menu guard
    // knew only level 101.
    let popups = Fixture::start(
        &stage,
        stage_id,
        "Popups",
        "popups",
        &[
            ("POPUPS_CLOSE", "resign-active"),
            ("POPUPS_MENU_LEVEL", "3"),
        ],
    )?;
    let cursor = Fixture::start(
        &stage,
        stage_id,
        "PopupsCursor",
        "popupscursor",
        &[("POPUPS_CLOSE", "never"), ("POPUPS_ANCHOR", "cursor")],
    )?;
    sleep_ms(1200);
    for (fixture, x) in [(&popups, 40), (&cursor, 680)] {
        stage.call(
            "debugUserWindow",
            json!({ "displayId": stage_id, "windowId": fixture.window }),
        )?;
        let placed = client.tool(
            "place_window",
            json!({
                "display_id": id, "window_id": fixture.window, "x": x, "y": 80,
                "user_instruction": format!("Take my {} window.", fixture.app),
                "timeout_seconds": 5
            }),
        )?;
        ensure!(
            !placed.is_error,
            "handing over {}: {}",
            fixture.app,
            placed.text()
        );
    }
    sleep_ms(800);

    let result = (|| -> Result<()> {
        if part_a {
            background(&stage, &client, id, &popups, &cursor)?;
        }
        if part_b {
            real_pointer(&stage, &client, id, &popups)?;
        }
        Ok(())
    })();

    client
        .tool("input_queue", json!({ "display_id": id, "action": "done" }))
        .ok();
    for name in ["Popups", "PopupsCursor"] {
        kill_ours(our_binary(name));
    }
    sleep_ms(500);
    client.call("end_display", json!({ "display_id": id })).ok();
    client.close();
    stage
        .call("endDisplay", json!({ "displayId": stage_id }))
        .ok();
    result
}

/// Part A: background input only.
#[expect(clippy::too_many_lines, reason = "one linear scenario")]
fn background(
    stage: &Control,
    client: &McpClient,
    id: u64,
    popups: &Fixture,
    cursor: &Fixture,
) -> Result<()> {
    // A1. Popups is not the front app: its card closes as it opens.
    let avatar = popups.point(client, id, "avatar", (40.0, 40.0))?;
    let reply = click(client, id, avatar, false)?;
    sleep_ms(400);
    let title = popups.title(client, id);
    let log = popups.log();
    ensure!(
        log.contains("open card") && log.contains("close card why=resign-active"),
        "setup: the background click didn't open a card the app closed at once: {title:?}\n{log}"
    );
    check(
        "A1: a background click whose pop-up the app closed at once says the app shows pop-ups only in front, and names real_input",
        !reply.is_error
            && reply.text().contains("only while")
            && reply.text().contains("real_input"),
        format!("{title:?} / {}", reply.first_text()),
    );

    context_menu::background(client, id, popups, avatar)?;
    // A2. A card in the agent's screenshot closes behind its back.
    let avatar = cursor.point(client, id, "avatar", (40.0, 40.0))?;
    let opened = click(client, id, avatar, false)?;
    sleep_ms(300);
    let title = cursor.title(client, id);
    ensure!(
        !opened.is_error && title.contains("card=1"),
        "setup: PopupsCursor's card didn't open: {title:?} / {}",
        opened.first_text()
    );
    let more = cursor.point(client, id, "more", (30.0, 15.0))?;
    cursor.close_popups();
    sleep_ms(400);
    ensure!(
        cursor.title(client, id).contains("card=0"),
        "setup: SIGUSR1 didn't close the card"
    );
    let stale = click(client, id, more, false)?;
    sleep_ms(300);
    let title = cursor.title(client, id);
    check(
        "A2: a click aimed at a pop-up that closed since the screenshot is refused, and nothing reaches the window under it",
        stale.is_error
            && stale.text().contains("closed before this click")
            && title.contains("got=none"),
        format!("{title:?} / {}", stale.first_text()),
    );

    // A2. A card still open as the click arrives closes before the press:
    // the click's first look finds it, and the press must look again.
    let opened = click(client, id, avatar, false)?;
    sleep_ms(300);
    ensure!(
        !opened.is_error && cursor.title(client, id).contains("card=1"),
        "setup: PopupsCursor's card didn't open for the late close: {}",
        opened.first_text()
    );
    // An empty spot of the card: under it is the main window, which says
    // `got=main` when pressed. The press waits on the input thread
    // (debugPressDelay), and the card closes meanwhile.
    let spot = cursor.point(client, id, "card", (40.0, 120.0))?;
    let closes = cursor.log().matches("close card why=signal").count();
    stage.call("debugPressDelay", json!({ "ms": 1200 }))?;
    let pid = cursor.pid.to_string();
    let closer = std::thread::spawn(move || {
        sleep_ms(500);
        std::process::Command::new("/bin/kill")
            .args(["-USR1", &pid])
            .status()
            .ok();
    });
    let asked = std::time::Instant::now();
    let late = click(client, id, spot, false);
    let took = asked.elapsed();
    closer.join().ok();
    stage.call("debugPressDelay", json!({ "ms": 0 }))?;
    let late = late?;
    sleep_ms(300);
    let title = cursor.title(client, id);
    let log = cursor.log();
    // Refused at the click's first look, it would have answered at once.
    ensure!(
        log.matches("close card why=signal").count() == closes + 1 && took.as_millis() >= 1000,
        "setup: the card didn't close while the press waited ({} ms): {title:?} / {}\n{log}",
        took.as_millis(),
        late.first_text()
    );
    check(
        "A2: a click whose pop-up closes after its first look, as the press goes out, is refused, and nothing reaches the window under it",
        late.is_error
            && late.text().contains("closed before this click")
            && title.contains("got=none"),
        format!("{title:?} / {}", late.first_text()),
    );

    // A2. A press without coordinates goes to the Agent Pointer, which a
    // move left over the card's "more". The card closes, and the press is
    // refused like the click.
    let opened = click(client, id, avatar, false)?;
    sleep_ms(300);
    ensure!(
        !opened.is_error && cursor.title(client, id).contains("card=1"),
        "setup: PopupsCursor's card didn't open for the press: {}",
        opened.first_text()
    );
    let moved = computer(
        client,
        id,
        json!({ "action": "mouse_move", "coordinate": more }),
    )?;
    ensure!(
        !moved.is_error && cursor.title(client, id).contains("card=1"),
        "setup: the move over the card: {}",
        moved.first_text()
    );
    cursor.close_popups();
    sleep_ms(400);
    ensure!(
        cursor.title(client, id).contains("card=0"),
        "setup: SIGUSR1 didn't close the card before the press"
    );
    let press = computer(client, id, json!({ "action": "left_mouse_down" }))?;
    if !press.is_error {
        computer(client, id, json!({ "action": "left_mouse_up" })).ok();
    }
    sleep_ms(300);
    let title = cursor.title(client, id);
    check(
        "A2: a press without coordinates, with the Agent Pointer where a pop-up closed, is refused, and nothing reaches the window under it",
        press.is_error
            && press.text().contains("closed before this click")
            && press.text().contains("under the pointer")
            && title.contains("got=none"),
        format!("{title:?} / {}", press.first_text()),
    );

    // A2. A drag that starts on the card, which closed since the
    // screenshot, is refused the same way.
    let opened = click(client, id, avatar, false)?;
    sleep_ms(300);
    ensure!(
        !opened.is_error && cursor.title(client, id).contains("card=1"),
        "setup: PopupsCursor's card didn't open for the drag: {}",
        opened.first_text()
    );
    cursor.close_popups();
    sleep_ms(400);
    ensure!(
        cursor.title(client, id).contains("card=0"),
        "setup: SIGUSR1 didn't close the card before the drag"
    );
    let drag = computer(
        client,
        id,
        json!({
            "action": "left_click_drag",
            "start_coordinate": more,
            "coordinate": [more[0] + 60.0, more[1] + 40.0]
        }),
    )?;
    sleep_ms(300);
    let title = cursor.title(client, id);
    check(
        "A2: a drag that starts on a pop-up that closed since the screenshot is refused, and nothing reaches the window under it",
        drag.is_error
            && drag.text().contains("closed before this drag")
            && title.contains("got=none"),
        format!("{title:?} / {}", drag.first_text()),
    );

    // A2. The menu opens at the real pointer, off the display.
    allow_on_your_screen(
        "PopupsCursor",
        6000,
        "the fixture's menu, which it opens at your pointer on purpose",
    );
    let opened = click(client, id, avatar, false)?;
    sleep_ms(300);
    ensure!(
        !opened.is_error && cursor.title(client, id).contains("card=1"),
        "setup: PopupsCursor's card didn't open again: {}",
        opened.first_text()
    );
    let at_pointer = click(client, id, more, false)?;
    sleep_ms(300);
    let title = cursor.title(client, id);
    ensure!(
        title.contains("menu=1"),
        "setup: the click on more opened no menu: {title:?} / {}",
        at_pointer.first_text()
    );
    check(
        "A2: a background click whose pop-up opened at the user's pointer, off the display, says so and names real_input",
        at_pointer.text().contains("pointer") && at_pointer.text().contains("real_input"),
        format!(
            "{} / {}",
            cursor.state()["menuGlobal"],
            at_pointer.first_text()
        ),
    );

    // A3, printed only. An empty spot of the main window closes both; a
    // second click there is the one after the card closed.
    let empty = cursor.point(client, id, "avatar", (40.0, 300.0))?;
    let _ = click(client, id, empty, false)?;
    sleep_ms(300);
    let before = cursor.log().lines().count();
    let _ = click(client, id, empty, false)?;
    sleep_ms(500);
    let log = cursor.log();
    let card_main = log
        .lines()
        .skip(before)
        .any(|line| line.contains("main window=") && line.ends_with(" card"));
    e2e_println!(
        "note: A3, a click in the main window after the card closed {} the hidden card the app's main window (the hand-back gap; not fixed here)",
        if card_main { "made" } else { "did not make" }
    );
    Ok(())
}

fn where_now() -> (f64, f64) {
    let at = hid(&["where"]).unwrap_or_default();
    let mut parts = at.split_whitespace().filter_map(|p| p.parse().ok());
    (parts.next().unwrap_or(0.0), parts.next().unwrap_or(0.0))
}

/// Wait up to `ms` for `done`.
fn until(ms: u64, done: impl Fn() -> bool) -> bool {
    for _ in 0..ms / 100 {
        if done() {
            return true;
        }
        sleep_ms(100);
    }
    done()
}

/// Part B: the real pointer, in Auto.
fn real_pointer(stage: &Control, client: &McpClient, id: u64, popups: &Fixture) -> Result<()> {
    allow_on_your_screen(
        "keyholder",
        120_000,
        "the stand-in for your front app, on your screen on purpose",
    );
    agent_screen_tests::countdown();
    let holder = Holder::start(120)?;
    sleep_ms(1500);
    holder.activate();
    sleep_ms(500);
    let front = || probe(&["frontpid"]).unwrap_or_default().trim().to_string();
    ensure!(
        front() == holder.pid().to_string(),
        "setup: the stand-in isn't in front"
    );
    let pointer = where_now();
    let result = real_steps(stage, client, id, popups, &front, &holder, pointer)
        // B4. A search box whose results show only while the app is in front.
        .and_then(|()| search_steps(stage, client, id, popups, &front, &holder, pointer));
    // Whatever happened, your pointer and front app go back.
    stage
        .call("debugShow", json!({ "surface": "autonomy-ask" }))
        .ok();
    client
        .tool("input_queue", json!({ "display_id": id, "action": "done" }))
        .ok();
    sleep_ms(800);
    let (x, y) = (pointer.0.to_string(), pointer.1.to_string());
    let back = where_now();
    if (back.0 - pointer.0).abs() > 1.5 || (back.1 - pointer.1).abs() > 1.5 {
        hid(&["warp", &x, &y]).ok();
    }
    drop(holder);
    result
}

fn real_steps(
    stage: &Control,
    client: &McpClient,
    id: u64,
    popups: &Fixture,
    front: &dyn Fn() -> String,
    holder: &Holder,
    pointer: (f64, f64),
) -> Result<()> {
    let fixture = popups.pid.to_string();
    let stand_in = holder.pid().to_string();
    let grant = || {
        stage
            .call("debugAutonomy", json!({}))
            .map(|s| s["grant"].clone())
            .unwrap_or_default()
    };
    let glow = || {
        stage
            .call("debugGlow", json!({ "alpha": false }))
            .map(|g| g["state"].as_str().unwrap_or_default().to_string())
            .unwrap_or_default()
    };
    let back = || {
        let at = where_now();
        front() == stand_in
            && grant().is_null()
            && (at.0 - pointer.0).abs() < 1.5
            && (at.1 - pointer.1).abs() < 1.5
    };
    stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
    stage.call("debugShow", json!({ "surface": "autonomy-auto" }))?;
    // Secure input, a held button or a composition of yours keeps the hands
    // from At Rest whatever the idle time says: wait a little for it.
    let rested = until(15_000, || at_rest(stage));
    ensure!(
        rested,
        "setup: the hands don't read At Rest: {}",
        stage
            .call("debugAutonomy", json!({}))
            .map(|s| s["tracker"]["hands"].to_string())
            .unwrap_or_default()
    );

    // B0. The card a real click opened outlives the call.
    let avatar = popups.point(client, id, "avatar", (40.0, 40.0))?;
    let opened = click(client, id, avatar, true)?;
    let title = popups.title(client, id);
    let card = popups.state()["cardWindow"].to_string();
    check(
        "B0: the card a real_input click opened is still open when the call returns, and the reply names it",
        !opened.is_error
            && title.contains("card=1")
            && opened.text().contains("pop-up")
            && opened.text().contains(&card),
        format!("{title:?} card window {card} / {}", opened.first_text()),
    );
    let (now_front, now_grant, now_glow) = (front(), grant(), glow());
    check(
        "B0: its app stays in front and the Input Grant stays open, with the Red Glow, while the pop-up is held",
        now_front == fixture && now_grant == "auto" && now_glow != "off",
        format!("front {now_front} (fixture {fixture}), grant {now_grant}, glow {now_glow}"),
    );

    // B1. The next input is a real click too: the menu it opens is held.
    let more = popups.point(client, id, "more", (30.0, 15.0))?;
    let menu = click(client, id, more, true)?;
    let title = popups.title(client, id);
    let window = popups.state()["menuWindow"].to_string();
    check(
        "B1: the menu a real_input click on more opened is still open, the reply names it, and its app is still in front",
        !menu.is_error
            && title.contains("menu=1")
            && menu.text().contains(&window)
            && front() == fixture,
        format!("{title:?} menu window {window} / {}", menu.first_text()),
    );

    // B2. A background click chooses the item; the hold ends with it.
    let item = if let Ok(at) = popups.point(client, id, "menu", (130.0, 45.0)) {
        at
    } else {
        // The menu closed: where its second item was.
        let more = popups.point(client, id, "more", (0.0, 0.0))?;
        [more[0] + 130.0, more[1] + 30.0 + 45.0]
    };
    let chosen = click(client, id, item, false)?;
    sleep_ms(300);
    let title = popups.title(client, id);
    check(
        "B2: a background click on the menu's second item chooses it",
        !chosen.is_error && title.contains("got=item2"),
        format!("{title:?} / {}", chosen.first_text()),
    );
    let returned = until(4000, back);
    check(
        "B2: with that input run, the hold ends: the grant closes, and your pointer and front app are back",
        returned,
        format!(
            "front {} (stand-in {stand_in}), grant {}, pointer {pointer:?} -> {:?}",
            front(),
            grant(),
            where_now()
        ),
    );

    context_menu::choose(stage, client, id, popups, avatar, back)?;
    // B3. The card opens again, and the hold ends once it closes.
    stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
    sleep_ms(1200);
    let again = click(client, id, avatar, true)?;
    let title = popups.title(client, id);
    check(
        "B3: the card opens again with real_input, held as before",
        !again.is_error && title.contains("card=1") && front() == fixture,
        format!("{title:?} front {} / {}", front(), again.first_text()),
    );
    popups.close_popups();
    let returned = until(4000, back);
    check(
        "B3: once the pop-up closes, the hold ends by itself: your pointer and front app are back",
        returned,
        format!(
            "front {} (stand-in {stand_in}), grant {}, pointer {pointer:?} -> {:?}\n{}",
            front(),
            grant(),
            where_now(),
            tail(&popups.log, 12)
        ),
    );

    Ok(())
}

/// B4: the agent types before it chooses, and the keys keep the hold.
fn search_steps(
    stage: &Control,
    client: &McpClient,
    id: u64,
    popups: &Fixture,
    front: &dyn Fn() -> String,
    holder: &Holder,
    pointer: (f64, f64),
) -> Result<()> {
    let fixture = popups.pid.to_string();
    let stand_in = holder.pid().to_string();
    let grant = || {
        stage
            .call("debugAutonomy", json!({}))
            .map(|s| s["grant"].clone())
            .unwrap_or_default()
    };
    let back = || {
        let at = where_now();
        front() == stand_in
            && grant().is_null()
            && (at.0 - pointer.0).abs() < 1.5
            && (at.1 - pointer.1).abs() < 1.5
    };
    stage.call("debugActivity", json!({ "idleMs": 9000 }))?;
    sleep_ms(1200);
    let search = popups.point(client, id, "search", (100.0, 15.0))?;
    let focused = click(client, id, search, true)?;
    let title = popups.title(client, id);
    let results = popups.state()["resultsWindow"].to_string();
    check(
        "B4: a real_input click on the search box opens its results pop-up, held",
        !focused.is_error
            && title.contains("results=1")
            && focused.text().contains(&results)
            && front() == fixture,
        format!("{title:?} front {} / {}", front(), focused.first_text()),
    );
    let all = computer(client, id, json!({ "action": "key", "text": "cmd+a" }))?;
    let typed = computer(client, id, json!({ "action": "type", "text": "atticus" }))?;
    sleep_ms(1000);
    let title = popups.title(client, id);
    let (now_front, now_grant) = (front(), grant());
    check(
        "B4: Select All and typed text keep its app in front and the grant held, so the results for the query show",
        !all.is_error
            && !typed.is_error
            && title.contains("results=1")
            && title.contains("query=atticus")
            && now_front == fixture
            && now_grant == "auto",
        format!(
            "{title:?} front {now_front} (fixture {fixture}), grant {now_grant} / {} / {}\n{}",
            all.first_text(),
            typed.first_text(),
            tail(&popups.log, 12)
        ),
    );
    let chose = computer(client, id, json!({ "action": "key", "text": "Return" }))?;
    sleep_ms(300);
    let title = popups.title(client, id);
    check(
        "B4: Return chooses the first result",
        !chose.is_error && title.contains("got=result-atticus"),
        format!("{title:?} / {}", chose.first_text()),
    );
    let returned = until(4000, back);
    check(
        "B4: with the results closed, the hold ends: your pointer and front app are back",
        returned,
        format!(
            "front {} (stand-in {stand_in}), grant {}, pointer {pointer:?} -> {:?}\n{}",
            front(),
            grant(),
            where_now(),
            tail(&popups.log, 12)
        ),
    );
    Ok(())
}

fn tail(file: &Path, lines: usize) -> String {
    let text = fs_err::read_to_string(file).unwrap_or_default();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}
