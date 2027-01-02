//! How a Takeover ends without the user's Let … Continue on the Viewer
//! (ADR 0027, #350). Collapsing the Viewer during a Takeover shows the
//! Control Request card at once: Let … Continue hands back and the
//! waiting agent's wait returns; Keep Control keeps the Takeover, and
//! another collapse asks nothing until fresh input; reopening the Viewer
//! withdraws the card. While the card is up, the agent hears the collapse
//! as a Done Signal and may resume on it: the card goes and the Resumed
//! card shows. The idle path still wakes the agent (`request_help`) with
//! `user_may_be_done`, and a resume while the user holds a press is refused. The
//! Viewer and the cards show on the user's screen for a few seconds
//! (debugShow viewer and collapse, the real path); no pointer or keys.
//! Captures the cards under target/e2e.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e takeoverend

use std::process::ExitCode;

use agent_screen_tests::{
    Control, Frame, McpClient, ToolResult, capture, card_of, check, debug_pid, e2e_eprintln,
    e2e_println, instance, json, run, sleep_ms, start_test_app,
};
use anyhow::{Context, Result};
use serde_json::Value;

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("set AGENTSCREEN_INSTANCE");
        return ExitCode::FAILURE;
    }
    run(|| {
        start_test_app(&[])?;
        let pid = debug_pid().context("no test app")?;
        let control = Control::connect()?;
        let client =
            McpClient::start(&[("CLAUDE_CODE_SESSION_ID", ""), ("E2E_CLIENT_NAME", "Codex")])?;
        let display_id = client
            .call("create_display", json!({ "title": "Sign in" }))?
            .display_id()
            .context("create_display gave no display_id")?;
        let result = test(&control, &client, pid, display_id);
        control
            .call(
                "debugTakeover",
                json!({ "displayId": display_id, "active": false }),
            )
            .ok();
        client
            .call("end_display", json!({ "display_id": display_id }))
            .ok();
        client.close();
        drop(control);
        result
    })
}

struct Rig<'a> {
    control: &'a Control,
    client: &'a McpClient,
    pid: u32,
    display_id: u64,
}

fn until(want: &dyn Fn() -> Result<bool>) -> Result<bool> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    loop {
        if want()? {
            return Ok(true);
        }
        if std::time::Instant::now() >= deadline {
            return Ok(false);
        }
        sleep_ms(50);
    }
}

impl Rig<'_> {
    fn show(&self, surface: &str) -> Result<Value> {
        self.control.call(
            "debugShow",
            json!({ "surface": surface, "displayId": self.display_id }),
        )
    }

    fn takeover(&self, active: bool) -> Result<Value> {
        self.control.call(
            "debugTakeover",
            json!({ "displayId": self.display_id, "active": active }),
        )
    }

    fn input(&self, signal: &str, ago_ms: u64) -> Result<Value> {
        self.control.call(
            "debugDoneSignal",
            json!({ "displayId": self.display_id, "signal": signal, "agoMs": ago_ms }),
        )
    }

    fn resumed(&self) -> Result<Value> {
        Ok(self.control.call("debugCard", json!({}))?["resumed"].clone())
    }

    fn card(&self) -> Option<Frame> {
        card_of(self.pid, 320.0)
    }

    fn control_card(&self, shown: bool) -> Result<bool> {
        until(&|| {
            let painted = self.control.call("debugCard", json!({}))?;
            let asks = self.card().is_some()
                && painted["resumed"]["shown"] != true
                && painted["buttons"].get("control-continue").is_some();
            Ok(asks == shown)
        })
    }

    fn resumed_card(&self, shown: bool) -> Result<bool> {
        until(&|| Ok(self.resumed()?["shown"] == shown))
    }

    fn snap(&self, name: &str) {
        let lang = std::env::var("AGENTSCREEN_LANG").unwrap_or_else(|_| "system".into());
        // The picture is for the eye; a capture this shell can't make
        // fails no check.
        if let Some(s) = self.card() {
            match capture(&format!("{name}-{lang}"), [s.x, s.y, s.width, s.height]) {
                Ok(file) => e2e_println!("     card: {}", file.display()),
                Err(e) => e2e_println!("     card not captured: {e}"),
            }
        }
    }

    fn wait(&self, timeout: u64) -> Value {
        json!({ "display_id": self.display_id, "timeout_seconds": timeout })
    }

    fn resume(&self, signal_id: &Value) -> Result<ToolResult> {
        self.client.call(
            "request_control",
            json!({ "display_id": self.display_id, "resume": "The inbox shows, so the sign-in is done.", "signal_id": signal_id, "timeout_seconds": 1 }),
        )
    }

    fn check_collapse_hands_back(&self) -> Result<()> {
        // 1. Collapse shows the card at once; Let … Continue hands back, and
        //    the agent's wait returns. Input just before keeps the Done Signal
        //    inside its guard, so the card answers first.
        self.show("viewer")?;
        self.takeover(true)?;
        let waiting = self.client.begin("wait_for_control", self.wait(20))?;
        sleep_ms(500);
        self.input("input", 0)?;
        self.show("collapse")?;
        check(
            "collapsing the Viewer in a Takeover shows the Control Request card",
            self.control_card(true)?,
            "",
        );
        self.snap("takeoverend-ask");
        self.show("card-continue")?;
        let r = waiting.wait()?;
        check(
            "Let … Continue hands back; the agent's wait returns",
            r.get("control") == "agent",
            r.text(),
        );
        check("the card goes", self.control_card(false)?, "");
        Ok(())
    }

    fn check_keep_control(&self) -> Result<()> {
        // 2. Reopening the Viewer withdraws the card. Keep Control keeps the
        //    Takeover; another collapse asks nothing until fresh input.
        self.show("viewer")?;
        self.takeover(true)?;
        self.input("input", 0)?;
        self.show("collapse")?;
        check("the card shows again", self.control_card(true)?, "");
        self.show("viewer")?;
        check(
            "reopening the Viewer withdraws it",
            self.control_card(false)?,
            "",
        );
        self.show("collapse")?;
        check("collapsing again asks again", self.control_card(true)?, "");
        self.show("card-keep-control")?;
        check(
            "Keep Control puts the card away",
            self.control_card(false)?,
            "",
        );
        let r = self.client.call("wait_for_control", self.wait(1))?;
        check(
            "Keep Control keeps the Takeover",
            r.get("control") == "user",
            r.text(),
        );
        self.show("viewer")?;
        self.show("collapse")?;
        sleep_ms(700);
        check(
            "after Keep, a collapse without fresh input asks nothing",
            self.control_card(false)?,
            "",
        );
        self.show("viewer")?;
        self.input("input", 0)?;
        self.show("collapse")?;
        check(
            "fresh input, then a collapse, asks again",
            self.control_card(true)?,
            "",
        );
        // Selecting the tile hides Peek and reopens the Viewer in the
        // same turn. The card can lose its buttons yet leave its window up.
        self.show("peek")?;
        let panels = self.control.call("debugPanels", json!({}))?;
        check(
            "Peek takes the place of the Control Request card",
            panels["peek"]["visible"] == true && panels["help"]["visible"] == false,
            panels["peek"].to_string(),
        );
        self.show("select")?;
        let panels = self.control.call("debugPanels", json!({}))?;
        check(
            "selecting the display in Peek leaves the Help Card window hidden",
            panels["viewer"]["visible"] == true && panels["help"]["visible"] == false,
            panels["help"].to_string(),
        );
        Ok(())
    }

    fn check_resume_on_collapse(&self) -> Result<()> {
        // 3. While the card is up, the agent hears the collapse and resumes on
        //    it: the card goes and the Resumed card shows.
        self.takeover(false)?;
        self.takeover(true)?;
        self.input("input", 6000)?;
        let waiting = self.client.begin("wait_for_control", self.wait(20))?;
        sleep_ms(500);
        self.show("collapse")?;
        let r = waiting.wait()?;
        let image = r.content.iter().any(|c| c.kind == "image");
        check(
            "the agent hears the collapse with a screenshot",
            r.get("state") == "user_may_be_done"
                && r.get("signal") == "viewerClosed"
                && r.get("signal_id").is_u64()
                && image,
            r.text(),
        );
        check("the card is up meanwhile", self.control_card(true)?, "");
        let r = self.resume(r.get("signal_id"))?;
        check(
            "resume ends the Takeover",
            r.get("control") == "agent" && r.get("resumed") == true,
            r.text(),
        );
        check("the card goes", self.control_card(false)?, "");
        check("the Resumed card shows", self.resumed_card(true)?, "");
        let shown = self.resumed()?;
        check(
            "it names the agent and its reason",
            shown["display"] == self.display_id
                && shown["agent"] == "Codex"
                && shown["reason"]
                    .as_str()
                    .is_some_and(|r| r.contains("inbox")),
            shown.to_string(),
        );
        self.snap("takeoverend");
        self.show("resumed-ok")?;
        check("OK puts it away", self.resumed_card(false)?, "");
        Ok(())
    }

    fn check_idle_path(&self) -> Result<()> {
        // 4. The idle path: request_help's wait hears it, with no card; a
        //    resume while the user holds a press is refused and asks nothing.
        let waiting = self.client.begin(
        "request_help",
        json!({ "display_id": self.display_id, "reason": "Sign in to your account.", "timeout_seconds": 20 }),
    )?;
        sleep_ms(600);
        self.show("viewer")?;
        self.takeover(true)?;
        self.input("input", 20_000)?;
        let r = waiting.wait()?;
        check(
            "request_help hears the idle signal",
            r.get("state") == "user_may_be_done" && r.get("signal") == "idle",
            r.text(),
        );
        check("idle shows no card", self.control_card(false)?, "");
        let heard = r.get("signal_id").clone();
        let held = self.input("press", 0)?;
        let r = self.resume(&heard)?;
        check(
            "a resume while the user holds a press is refused",
            held["held"] == true && held["current"].is_null() && r.get("resumed") == false,
            r.text(),
        );
        self.input("release", 30_000)?;
        let r = self.client.call("wait_for_control", self.wait(1))?;
        check(
            "the release withdrew the signal; the Takeover goes on",
            r.get("control") == "user" && r.get("state").is_null(),
            r.text(),
        );
        let r = self.resume(&heard)?;
        check(
            "a resume on the withdrawn signal is refused and asks nothing",
            r.get("resumed") == false && self.control_card(false)?,
            r.text(),
        );
        self.takeover(false)?;
        self.show("collapse")?;
        Ok(())
    }
}

fn test(control: &Control, client: &McpClient, pid: u32, display_id: u64) -> Result<()> {
    let rig = Rig {
        control,
        client,
        pid,
        display_id,
    };
    rig.check_collapse_hands_back()?;
    rig.check_keep_control()?;
    rig.check_resume_on_collapse()?;
    rig.check_idle_path()?;
    Ok(())
}
