//! A macOS prompt is the user's, wherever macOS opens it, and a prompt
//! doesn't keep the user from handing the display back (#356). `WebSession`,
//! launched on the agent's display, signs in through
//! `ASWebAuthenticationSession`, as the app in the issue did. macOS asks
//! first: "“`WebSession`” Wants to Use “127.0.0.1” to Sign In". On macOS 26
//! `SafariLaunchAgent` has `UserNotificationCenter` draw that consent, on the
//! main display, and makes it the front app; the issue's opened on the
//! Agent Display. The script puts it there, as macOS did:
//!
//! - Agent Screen moves it back to the main display within 2 s.
//! - Put on AeroSpace's closet, where a prompt once sat unseen for days,
//!   it goes to the main display too. Skipped without AeroSpace.
//! - First, before the sign-in, the user brings `WebSession` to the front
//!   (a key to it, `debugUserKey`: an app on an Agent Display that comes
//!   forward by itself gets the front taken back), and Accessibility
//!   can't name its focused window (`debugFocusUnknown`), as while an
//!   app's sign-in sheet shows. The agent's key waits in the Input Queue,
//!   and a real click on the Viewer's "Let the agent continue" runs it.
//!   On v0.1.47 the press did nothing.
//! - Put on the Agent Display again, the agent's click on its Continue is
//!   refused and answers nothing: no Safari opens, and the consent stays
//!   on the main display. On v0.1.47 the click answered it, and Safari
//!   opened the sign-in.
//! - With YOLO, Allow agents on your screens and No restrictions on, the
//!   refusal sends the agent to `use_display`. That brings back the consent
//!   parked past the screen's edge, as a window manager parks it, and the
//!   agent's click on its Cancel there answers it.
//!
//! The consent is cancelled at the end, and the script checks that none
//! is left on your screen. Safari opens only if the consent is answered,
//! which is a failure; the script quits it then, and skips when Safari
//! runs already, as it may be yours. It skips too while a macOS prompt is
//! the front app: the user's key then can't bring `WebSession` forward, and
//! macOS may give `WebSession` the front as it starts, which shows its
//! window on your screen (#358).
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e promptshome
//!
//! Makes 1 display. The consent and the Viewer show on your screen, and
//! the script clicks twice with your pointer; `E2E_NO_POINTER=1` skips
//! those clicks.

use std::io::{Read, Write};
use std::process::ExitCode;

use agent_screen_tests::{
    Control, McpClient, ToolResult, allow_on_your_screen, check, command, cut, e2e_main,
    e2e_println, env_is, hid, json, kill_ours, osa, our_binary, pid_of, probe, put_back_autonomy,
    quit_app, run, running, set_autonomy_file, skip, sleep_ms, start_test_app, stop_test_app,
    system_alert_in_front, wait_for_unlocked, web_session_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

const CONSENT: &str = "This allows the app and website to share information about you.";

fn main() -> ExitCode {
    e2e_main(|| {
        if running("Safari") {
            skip("Safari is running, and may be yours: the sign-in would open in it");
        }
        if system_alert_in_front() {
            skip(
                "a macOS prompt is the front app: the user's key can't bring WebSession \
             forward past it, and macOS may show WebSession on your screen as it starts; \
             answer the prompt first",
            );
        }
        run(|| {
            allow_on_your_screen(
                "UserNotificationCenter",
                u64::MAX,
                "the consent shows there by design: Agent Screen sends macOS's prompts to your screen",
            );
            let app = web_session_app()?;
            stop_test_app();
            let before = set_autonomy_file(&json!({ "mode": "ask" }))?;
            let result = start_test_app(&[("AGENTSCREEN_LANG", "en")]).and_then(|()| {
                kill_ours(our_binary("WebSession"));
                test(app.to_str().context("app path")?)
            });
            press_consent("Cancel");
            let mut left = consent_count();
            for _ in 0..20 {
                if left == 0 {
                    break;
                }
                sleep_ms(100);
                left = consent_count();
            }
            check(
                "the consent is cancelled at the end: no prompt of the test's is left on your screen",
                left == 0,
                format!("{left} left"),
            );
            kill_ours(our_binary("WebSession"));
            if running("Safari") {
                quit_app("Safari");
            }
            stop_test_app();
            put_back_autonomy(before);
            result
        })
    })
}

/// Press `button` on the consent through accessibility, as the user's
/// click would.
fn press_consent(button: &str) -> String {
    osa(&format!(
        r#"tell application "System Events" to tell process "UserNotificationCenter"
repeat with w in every window
 try
  if (value of static texts of w) contains "{CONSENT}" then click button "{button}" of w
 end try
end repeat
end tell"#
    ))
}

fn consent_count() -> usize {
    osa(&format!(
        r#"set n to 0
tell application "System Events" to tell process "UserNotificationCenter"
repeat with w in every window
 try
  if (value of static texts of w) contains "{CONSENT}" then set n to n + 1
 end try
end repeat
end tell
n"#
    ))
    .trim()
    .parse()
    .unwrap_or(0)
}

/// A window as `probe windows` lists it.
#[derive(Clone, Copy, Debug)]
struct Frame {
    id: u64,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Frame {
    fn mid(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }

    fn within(&self, area: &[f64]) -> bool {
        let (x, y) = self.mid();
        x >= area[0] && x < area[0] + area[2] && y >= area[1] && y < area[1] + area[3]
    }
}

fn windows(pid: u32) -> Vec<Frame> {
    probe(&["windows", &pid.to_string()])
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|w| {
            let n = |k: &str| w[k].as_f64().unwrap_or(0.0);
            Frame {
                id: w["id"].as_u64().unwrap_or(0),
                x: n("x"),
                y: n("y"),
                width: n("width"),
                height: n("height"),
            }
        })
        .collect()
}

fn numbers(text: &str) -> Vec<f64> {
    text.split_whitespace()
        .filter_map(|v| v.parse().ok())
        .collect()
}

/// A page that sends the browser on to the session's callback, as a sign-in
/// does once the user is in.
fn serve() -> Result<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    std::thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            let mut request = [0u8; 4096];
            if stream.read(&mut request).is_err() {
                continue;
            }
            stream.write_all(
                b"HTTP/1.1 302 Found\r\nLocation: agentscreen-e2e://done?code=1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            ).ok();
        }
    });
    Ok(port)
}

struct Run {
    control: Control,
    client: McpClient,
    id: u64,
    display: Vec<f64>,
    main: Vec<f64>,
    unc: u32,
    consent: u64,
}

impl Run {
    fn consent(&self) -> Option<Frame> {
        windows(self.unc).into_iter().find(|w| w.id == self.consent)
    }

    /// Put the consent with its top-left at `(x, y)`, as macOS might.
    fn put(&self, x: f64, y: f64) -> Result<bool> {
        let moved = self.control.call(
            "debugMoveWindow",
            json!({ "pid": self.unc, "windowId": self.consent, "x": x, "y": y }),
        )?;
        Ok(moved["moved"] == true)
    }

    /// Where the consent is out of view but for a point, past an edge of the
    /// main display with no other display beyond it.
    fn open_edge(&self) -> Result<Option<(f64, f64)>> {
        let consent = self.consent().context("the consent")?;
        let (width, height) = (consent.width, consent.height);
        let others: Vec<Vec<f64>> = probe(&["screens"])?
            .lines()
            .map(numbers)
            .filter(|s| s.len() >= 4 && s[..4] != self.main[..])
            .collect();
        Ok([
            (self.main[2] - 1.0, 300.0),
            (1.0 - width, 300.0),
            (300.0, self.main[3] - 1.0),
        ]
        .into_iter()
        .find(|&(x, y)| {
            others.iter().all(|s| {
                x >= s[0] + s[2] || x + width <= s[0] || y >= s[1] + s[3] || y + height <= s[1]
            })
        }))
    }

    /// Whether the consent is on the main display within `ms`.
    fn home_within(&self, ms: u64) -> Option<Frame> {
        for _ in 0..ms / 100 {
            sleep_ms(100);
            if let Some(w) = self.consent().filter(|w| w.within(&self.main)) {
                return Some(w);
            }
        }
        None
    }
}

fn test(app: &str) -> Result<()> {
    let port = serve()?;
    let control = Control::connect()?;
    // The app closes a connection whose first line is late.
    control.call("debugFrontWait", json!({ "ms": 0 }))?;
    let client = McpClient::start(&[])?;
    let made = client.call("create_display", json!({ "width": 1280, "height": 800 }))?;
    let id = made.display_id().context("display id")?;
    let display = numbers(&probe(&["bounds", &id.to_string()])?);
    let main = numbers(&probe(&["main"])?);
    let main = vec![0.0, 0.0, main[0], main[1]];
    let launched = client.call(
        "launch_app",
        json!({ "display_id": id, "app": app, "environment": {
            "WEB_SESSION_SECONDS": "600",
            "WEB_SESSION_URL": format!("http://127.0.0.1:{port}/sign-in") } }),
    )?;
    let window = launched.window().context("WebSession's window")?;
    let_continue(&control, &client, id, window.window_id)?;
    // The agent starts the sign-in, as the agent in #356 did with Connect
    // GitHub.
    let before: Vec<u64> = pid_of("UserNotificationCenter")
        .map(|p| windows(p).iter().map(|w| w.id).collect())
        .unwrap_or_default();
    client.call(
        "computer",
        json!({ "display_id": id, "action": "left_click", "coordinate": [480, 400] }),
    )?;
    // The consent: a new window of UserNotificationCenter's, once it has
    // its size.
    let mut found = None;
    for _ in 0..50 {
        sleep_ms(200);
        let Some(unc) = pid_of("UserNotificationCenter") else {
            continue;
        };
        found = windows(unc)
            .into_iter()
            .find(|w| !before.contains(&w.id) && w.width > 100.0)
            .map(|w| (unc, w));
        if found.is_some() {
            break;
        }
    }
    let Some((unc, consent)) = found else {
        check(
            "macOS asks for consent to the sign-in, in a UserNotificationCenter window",
            false,
            "no new UserNotificationCenter window in 10 s",
        );
        return Ok(());
    };
    sleep_ms(500);
    let run = Run {
        control,
        client,
        id,
        display,
        main,
        unc,
        consent: consent.id,
    };
    check(
        "macOS asks for consent to the sign-in, in a UserNotificationCenter window",
        run.consent().is_some(),
        format!("{consent:?}"),
    );
    sent_home(&run)?;
    let in_closet = closet(&run)?;
    // On v0.1.47 it answered the consent.
    agent_click_refused(&run, "request_help")?;
    agent_answers(&run, in_closet)?;
    run.client.close();
    Ok(())
}

/// On the Agent Display, the consent goes back to the main display.
fn sent_home(run: &Run) -> Result<()> {
    let put = run.put(run.display[0] + 400.0, run.display[1] + 200.0)?;
    sleep_ms(100);
    check(
        "the test put the consent on the agent display",
        put && run.consent().is_some_and(|w| w.within(&run.display)),
        format!("{:?}", run.consent()),
    );
    let home = run.home_within(2000);
    check(
        "Agent Screen moved the consent to the main display within 2 s",
        home.is_some(),
        format!("{:?}", run.consent()),
    );
    Ok(())
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "screen points are far inside i64"
)]
/// The agent's click on the consent's Continue answers nothing. Three
/// times, as the watcher may move the consent before a click resolves.
fn agent_click_refused(run: &Run, next: &str) -> Result<()> {
    let (x, y) = (400.0, 200.0);
    let mut refused = 0;
    for _ in 0..3 {
        run.put(run.display[0] + x, run.display[1] + y)?;
        let Some(w) = run.consent() else {
            break;
        };
        // Continue is the right-hand button along the bottom.
        let at = [
            (x + w.width * 0.73).round() as i64,
            (y + w.height * 0.86).round() as i64,
        ];
        let clicked = run.client.call(
            "computer",
            json!({ "display_id": run.id, "action": "left_click", "coordinate": at }),
        )?;
        e2e_println!("     agent click at {at:?}: {}", cut(clicked.text(), 300));
        if clicked.is_error
            && clicked.text().contains("macOS prompt")
            && clicked.text().contains(next)
        {
            refused += 1;
        }
        sleep_ms(1500);
        if running("Safari") || run.consent().is_none() {
            break;
        }
    }
    check(
        "the agent's clicks on Continue answered nothing: Safari didn't open the sign-in",
        !running("Safari") && run.consent().is_some(),
        format!("Safari running: {}", running("Safari")),
    );
    check(
        &format!("a click that reached the consent was refused, and the agent sent to {next}"),
        refused > 0,
        format!("{refused} of 3 refused"),
    );
    check(
        "and the consent is on the main display",
        run.consent().is_some_and(|w| w.within(&run.main)),
        format!("{:?}", run.consent()),
    );
    Ok(())
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "screen points are far inside i64"
)]
/// Once the user lets agents answer prompts, the agent answers the consent
/// on the user's screen, with the real pointer. A prompt comes back from
/// where a window manager parks it once, so one that was `in_closet` isn't
/// parked past an edge.
fn agent_answers(run: &Run, in_closet: bool) -> Result<()> {
    for surface in [
        "autonomy-user-displays-on",
        "autonomy-user-displays-confirm",
        "autonomy-unrestricted-on",
        "autonomy-unrestricted-confirm",
        "autonomy-yolo",
        "autonomy-yolo-confirm",
        "setup-close",
    ] {
        run.control
            .call("debugShow", json!({ "surface": surface }))?;
        sleep_ms(300);
    }
    agent_click_refused(run, "use_display")?;
    let end = |id: u64| run.client.call("end_display", json!({ "display_id": id }));
    // No Agent Display is left to look after prompts: use_display does it.
    end(run.id)?;
    let edge = if in_closet { None } else { run.open_edge()? };
    if let Some((x, y)) = edge {
        run.put(x, y)?;
        sleep_ms(100);
        check(
            "the test parked the consent past the screen's edge",
            run.consent().is_some_and(|w| !w.within(&run.main)),
            format!("{:?}", run.consent()),
        );
    } else {
        e2e_println!("     the consent was in the closet, or no edge is open: not parked");
    }
    let screen = run.client.call("use_display", json!({}))?;
    let id = screen.display_id().context("the user's screen")?;
    let home = run.home_within(1000);
    check(
        "after use_display the consent is in view",
        home.is_some(),
        format!("{:?}", run.consent()),
    );
    if env_is("E2E_NO_POINTER", "1") {
        e2e_println!("     E2E_NO_POINTER=1: the agent's click with your pointer is skipped");
        end(id)?;
        return Ok(());
    }
    if let Some(w) = home {
        // Cancel is the left-hand button along the bottom.
        let scale = screen.get("scale").as_f64().unwrap_or(1.0);
        let at = [
            ((w.x + w.width * 0.27) * scale).round() as i64,
            ((w.y + w.height * 0.86) * scale).round() as i64,
        ];
        let clicked = run.client.call(
            "computer",
            json!({ "display_id": id, "action": "left_click", "coordinate": at }),
        )?;
        for _ in 0..20 {
            if run.consent().is_none() {
                break;
            }
            sleep_ms(100);
        }
        check(
            "the agent's click on Cancel answered the consent, with no card",
            !clicked.is_error && run.consent().is_none(),
            cut(clicked.text(), 300),
        );
        sleep_ms(1500);
        check(
            "the answer was no: Safari didn't open the sign-in",
            !running("Safari"),
            format!("Safari running: {}", running("Safari")),
        );
    }
    end(id)?;
    Ok(())
}

/// On AeroSpace's closet, the consent goes to the main display too. Whether
/// there is one.
fn closet(run: &Run) -> Result<bool> {
    let area = numbers(&probe(&["closet"]).unwrap_or_default());
    if area.len() != 4 {
        e2e_println!("     no AeroSpace closet online: skipped");
        return Ok(false);
    }
    let put = run.put(area[0] + 300.0, area[1] + 300.0)?;
    sleep_ms(100);
    check(
        "the test put the consent on AeroSpace's closet",
        put && run.consent().is_some_and(|w| w.within(&area)),
        format!("{:?}", run.consent()),
    );
    check(
        "Agent Screen moved it from the closet to the main display within 2 s",
        run.home_within(2000).is_some(),
        format!("{:?}", run.consent()),
    );
    Ok(true)
}

fn request_number(reply: &ToolResult) -> Option<u64> {
    if let Some(n) = reply.get("requestId").as_u64() {
        return Some(n);
    }
    let text = reply.text();
    let at = text.find("input request ")? + "input request ".len();
    text[at..]
        .split(|c: char| !c.is_ascii_digit())
        .next()?
        .parse()
        .ok()
}

fn title(client: &McpClient, id: u64, window: u64) -> String {
    client
        .call("list_windows", json!({ "display_id": id }))
        .ok()
        .and_then(|l| l.windows())
        .unwrap_or_default()
        .into_iter()
        .find(|w| w.window_id == window)
        .map(|w| w.title)
        .unwrap_or_default()
}

/// With `WebSession` in front and its focus unreadable, the agent's key
/// waits, and "Let the agent continue" runs it.
fn let_continue(control: &Control, client: &McpClient, id: u64, window: u64) -> Result<()> {
    // The agent clicks its window's right half, so its keys go there.
    client.call(
        "computer",
        json!({ "display_id": id, "action": "left_click", "coordinate": [800, 400] }),
    )?;
    let web = pid_of(&our_binary("WebSession").to_string_lossy()).context("WebSession's pid")?;
    // The user brings WebSession forward, as from the Dock or Spotlight.
    // Without the user's press Agent Screen gives the front back to their
    // app: one on an Agent Display may not take it by itself.
    control.call("debugUserKey", json!({ "pid": web }))?;
    command("/bin/kill")
        .args(["-USR1", &web.to_string()])
        .status()?;
    sleep_ms(800);
    check(
        "WebSession is in front",
        probe(&["frontpid"]).is_ok_and(|p| p == web.to_string()),
        format!("front: {:?}", probe(&["front"])),
    );
    control.call("debugFocusUnknown", json!({ "on": true }))?;
    control.call("debugFrontWait", json!({ "ms": 1500 }))?;
    let result = (|| -> Result<()> {
        let pending = client.call(
            "computer",
            json!({ "display_id": id, "action": "key", "text": "a" }),
        )?;
        let n = request_number(&pending);
        check(
            "the agent's key waits in the Input Queue while WebSession is in front",
            pending.text().contains("input_pending") && n.is_some(),
            cut(pending.text(), 300),
        );
        let Some(n) = n else {
            return Ok(());
        };
        control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
        sleep_ms(1500);
        let viewer = control.call("debugViewer", json!({}))?;
        let rect = |v: &Value| -> Option<Vec<f64>> {
            let r: Vec<f64> = (0..4).filter_map(|i| v[i].as_f64()).collect();
            (r.len() == 4).then_some(r)
        };
        let (Some(frame), Some(button)) = (rect(&viewer["frame"]), rect(&viewer["letContinue"]))
        else {
            check(
                "the Viewer shows Let the agent continue beside the waiting line",
                false,
                viewer.to_string(),
            );
            return Ok(());
        };
        let (x, y) = (
            frame[0] + button[0] + button[2] / 2.0,
            frame[1] + button[1] + button[3] / 2.0,
        );
        if env_is("E2E_NO_POINTER", "1") {
            e2e_println!("     E2E_NO_POINTER=1: the click with your pointer is skipped");
            return Ok(());
        }
        if !wait_for_unlocked() {
            return Ok(());
        }
        e2e_println!("     actual HID click Let the agent continue at ({x}, {y})");
        hid(&["click", &x.to_string(), &y.to_string()])?;
        let waited = client.call(
            "input_queue",
            json!({ "display_id": id, "action": "wait", "request_id": n }),
        )?;
        check(
            "the press runs the waiting key: input_queue says completed",
            waited.text().contains("\"completed\""),
            cut(waited.text(), 400),
        );
        let now = title(client, id, window);
        check(
            "and WebSession took it",
            now.ends_with("keys=1"),
            format!("title {now:?}"),
        );
        Ok(())
    })();
    control
        .call("debugFocusUnknown", json!({ "on": false }))
        .ok();
    control.call("debugFrontWait", json!({ "ms": 0 })).ok();
    result
}
