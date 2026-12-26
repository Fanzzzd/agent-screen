//! What the scripts in your own Dia share: when they may run, the agent's
//! page, and your front app and windows as you had them.

use crate::{
    Control, Value, check, e2e_eprintln, e2e_main, env_is, exact_pid, front_pid, json, probe, run,
    serve_agent_page, skip, sleep_ms, stop_test_app,
};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::process::ExitCode;
use std::sync::Arc;

pub struct DiaRun {
    /// Dia's pid.
    pub dia: i32,
    /// The app in front as the script began.
    pub original: i32,
    /// `original`, or Finder when that is Dia: the app you leave Dia for.
    pub yours: i32,
    /// Where `/agent` is served.
    pub port: u16,
    /// What the agent's page reported, in order.
    pub log: Arc<Mutex<Vec<String>>>,
}

/// Run `test` with your running Dia and `agent_page` served. Skips unless
/// `E2E_DIA=1`, and where `may_skip` does.
pub fn dia_main(
    agent_page: &'static str,
    may_skip: impl FnOnce(),
    test: impl FnOnce(&DiaRun) -> Result<()>,
) -> ExitCode {
    e2e_main(|| {
        if !env_is("E2E_DIA", "1") {
            skip("Dia is your own browser: set E2E_DIA=1 to let the script bring it forward");
        }
        may_skip();
        let Some(dia) = exact_pid("Dia") else {
            skip("Dia isn't running");
        };
        let log = Arc::default();
        let port = match serve_agent_page(agent_page, Arc::clone(&log)) {
            Ok(port) => port,
            Err(e) => {
                e2e_eprintln!("no loopback server: {e:#}");
                return ExitCode::FAILURE;
            }
        };
        run(|| {
            let original = front_pid().context("no front app")?;
            let yours = if original == dia {
                exact_pid("Finder").context("Dia is in front and Finder isn't running")?
            } else {
                original
            };
            test(&DiaRun {
                dia,
                original,
                yours,
                port,
                log,
            })
        })
    })
}

impl DiaRun {
    /// The app you were in back in front, then only the window the script
    /// `opened` closes, on the display.
    pub fn give_back(&self, opened: Option<u64>) {
        if front_pid() != Some(self.original) {
            probe(&["activate", &self.original.to_string()]).ok();
            sleep_ms(500);
        }
        if let Some(window) = opened {
            let said =
                probe(&["close", &self.dia.to_string(), &window.to_string()]).unwrap_or_default();
            sleep_ms(1000);
            check(
                "the script closes the Dia window it opened, on the display",
                said.trim() == "closed",
                said.trim(),
            );
        }
    }

    /// End display `id` of the session `key` and the test app.
    pub fn finish(&self, control: &Control, key: &str, id: &Value) {
        control
            .call("endDisplay", json!({ "sessionKey": key, "displayId": id }))
            .ok();
        stop_test_app();
        check(
            "the app you were in is in front again",
            front_pid() == Some(self.original),
            format!("front {:?}, yours {}", front_pid(), self.original),
        );
    }
}
