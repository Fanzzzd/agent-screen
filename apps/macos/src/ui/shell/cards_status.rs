use super::{Shell, offset, open_with, rect};
use crate::i18n::t;
use crate::mac::native;
use crate::ui::cards;
use agent_screen_model::report::{Filed, Filing, Via};
use gpui::Context;
use std::ffi::OsStr;

/// The repository's bug report form, which asks for the diagnostics.
const REPORT_FORM: &str =
    "https://github.com/Fanzzzd/agent-screen/issues/new?template=bug_report.yml";

/// The report `debugShow report-card` shows, as a real one reads on the
/// card: redacted, the agent's fields first. Reports are written in English.
const PREVIEW_BODY: &str = "### Title

computer left_click on a button in [window title] did nothing

### Steps to reproduce

1. Opened [file] in [window title]
2. `computer` {\"action\":\"left_click\",\"coordinate\":[412,288],\"display_id\":5} → ok

### Expected

The button at 412, 288 is pressed.

### Actual

Nothing happened; the window at [host] kept its state.

### Anything else

Filed by the agent with report_issue. Reproducible: always. AeroSpace: no.
Report fingerprint: agentscreen-0f3a9c21b7d4

### App and MCP diagnostics, versions and builds

Agent Screen 0.1.41 (e3ac2970127c)

{ \"report_schema_version\": 1, \"collector\": \"mcp\" }

### macOS version

26.1

### MCP client and agent

codex-mcp-client 0.50.0";

impl Shell {
    /// Show the crash card while the last launch's crash waits and no Help
    /// Card, Resumed card, Bug Report Card or Peek shows. Shown once, it
    /// counts as seen: a later launch drops the crash.
    pub(super) fn sync_crash_card(&mut self, _cx: &mut Context<Self>) {
        let Some((_, window)) = self.crash_card.clone() else {
            return;
        };
        let want = self.crash.is_some()
            && self.card_shown.is_none()
            && !self.resumed_card_shown
            && self.report_shown.is_none()
            && !self.update_card_shown
            && !self.peek.shown();
        if want == self.crash_card_shown {
            return;
        }
        self.crash_card_shown = want;
        if !want {
            native::order_out(&window);
            return;
        }
        let Some((screen, _)) = self.host_screen() else {
            tracing::debug!("crash card: no screen to show it on");
            self.crash_card_shown = false;
            return;
        };
        if !self.previews.crash {
            crate::crash::mark_shown();
        }
        self.drop_status_card(window, screen, f64::from(cards::crash::height()));
    }

    pub(super) fn drop_status_card(
        &self,
        window: objc2::rc::Retained<objc2_app_kit::NSWindow>,
        screen: objc2_foundation::NSRect,
        h: f64,
    ) {
        let w = f64::from(cards::help::WIDTH);
        let anchor = self.anchor();
        let (mid, top) = (
            anchor.origin.x + anchor.size.width / 2.0,
            anchor.origin.y - 6.0,
        );
        let x = (mid - w / 2.0)
            .min(screen.origin.x + screen.size.width - w - 8.0)
            .max(screen.origin.x + 8.0);
        let frame = rect(x.round(), (top - h).round(), w, h);
        native::later(move || {
            native::set_alpha(&window, 0.0);
            native::set_frame(&window, offset(frame, 10.0));
            native::order_front(&window);
            native::animate(&window, frame, 1.0, 0.24);
        });
    }

    /// Report… on the crash card: the crash goes, and its report, redacted
    /// off the main thread, waits on the Bug Report Card for the user to
    /// review. Nothing leaves the Mac before Open on GitHub there. A
    /// preview's report opens nothing.
    pub(crate) fn report_crash(&mut self, cx: &mut Context<Self>) {
        let Some(record) = self.crash.take() else {
            return;
        };
        let preview = std::mem::take(&mut self.previews.crash);
        if !preview {
            crate::crash::resolve();
        }
        let aerospace = self.aerospace_running();
        self.sync_card(cx);
        cx.spawn(async move |this, cx| {
            let filing = cx
                .background_executor()
                .spawn(async move { crate::crash::filing(&record, aerospace) })
                .await;
            this.update(cx, |shell, cx| {
                let id = shell.reports.queue(filing);
                if preview {
                    shell.previews.reports.insert(id);
                }
                tracing::info!("a crash report waits on the Bug Report Card");
                shell.sync_card(cx);
            })
            .ok();
        })
        .detach();
    }

    /// Dismiss on the crash card: the crash goes unreported.
    pub(crate) fn dismiss_crash(&mut self, cx: &mut Context<Self>) {
        if self.crash.take().is_some() && !std::mem::take(&mut self.previews.crash) {
            crate::crash::resolve();
        }
        self.sync_card(cx);
    }

    /// The crash card for `debugShow`, with a sample panic that is on no
    /// disk.
    pub(super) fn preview_crash_card(&mut self, cx: &mut Context<Self>) {
        self.crash = Some(agent_screen_model::crash::Record::panic(
            &agent_screen_mcp::diagnostics::release_version(env!("CARGO_PKG_VERSION")),
            crate::reports::now_ms(),
            std::process::id(),
            "debugShow crash-card preview",
            Some(("apps/macos/src/ui/shell.rs", 1, 1)),
            "",
        ));
        self.previews.crash = true;
        self.sync_card(cx);
    }

    /// The crash card for `debugCard`.
    pub(crate) fn debug_crash(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.crash_card_shown,
            "pending": self.crash.is_some(),
            "preview": self.previews.crash,
            "record": self.crash.as_ref().map(agent_screen_model::crash::Record::to_json),
        })
    }

    /// An agent filed a bug report with `report_issue` (ADR 0024). It waits
    /// on the Bug Report Card: nothing opens until the user clicks.
    pub(crate) fn file_report(
        &mut self,
        filing: Filing,
        via: Via,
        cx: &mut Context<Self>,
    ) -> Filed {
        let filed = self.reports.file(filing, via, crate::reports::now_ms());
        match &filed {
            Filed::Waiting(_) => tracing::info!("a bug report waits on the card"),
            Filed::Send => tracing::info!("the relay may file a bug report"),
            _ => {}
        }
        crate::reports::save(&self.reports);
        self.sync_card(cx);
        filed
    }

    /// Open on GitHub on the card: the user's click opens this report's
    /// form, and only this one. A preview's report opens nothing and gives
    /// no consent.
    pub(crate) fn allow_report(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.previews.reports.remove(&id) {
            self.reports.decline(id);
        } else {
            let relay = agent_screen_mcp::report::relay_on();
            if let Some(url) = self.reports.open(id, relay, crate::reports::now_ms())
                && !url.is_empty()
            {
                crate::reports::open(&url);
            }
            crate::reports::save(&self.reports);
        }
        self.sync_card(cx);
    }

    /// Not Now on the card: the report goes unsent.
    pub(crate) fn decline_report(&mut self, id: u64, cx: &mut Context<Self>) {
        self.previews.reports.remove(&id);
        self.reports.decline(id);
        self.sync_card(cx);
    }

    /// Show Report or Hide Report on the card.
    pub(crate) fn toggle_report_details(&mut self, cx: &mut Context<Self>) {
        self.report_expanded = !self.report_expanded;
        self.sync_card(cx);
    }

    /// The setting: off drops what waits and sends nothing more.
    pub(crate) fn set_reports_automatic(&mut self, on: bool, cx: &mut Context<Self>) {
        self.reports.set_automatic(on);
        if !on {
            self.previews.reports.clear();
        }
        crate::reports::save(&self.reports);
        self.sync_card(cx);
        self.push_setup(cx);
    }

    /// A report for `debugShow` on the card, from no agent: Open on GitHub
    /// drops it unopened.
    pub(super) fn preview_report(&mut self, cx: &mut Context<Self>) {
        let id = self.reports.queue(Filing {
            agent: "Codex".into(),
            title: t(
                "computer left_click on a button in [window title] did nothing",
                "computer left_click 点击 [window title] 里的按钮无反应",
            )
            .into(),
            fingerprint: format!("agentscreen-preview-{}", self.previews.reports.len()),
            url: String::new(),
            body: PREVIEW_BODY.into(),
        });
        self.previews.reports.insert(id);
        self.sync_card(cx);
    }

    /// The Bug Report Card for the first report waiting, or hide it. It
    /// waits while the Help Card or Peek shows.
    pub(super) fn sync_report_card(&mut self, cx: &mut Context<Self>) {
        let Some((card, window)) = self.report_card.clone() else {
            return;
        };
        let free = self.card_shown.is_none() && !self.resumed_card_shown && !self.peek.shown();
        // Another report starts with its details folded.
        let front = self.reports.pending().map(|p| p.id);
        if front != self.report_shown.as_ref().map(|s| s.id) {
            self.report_expanded = false;
        }
        let want = self
            .reports
            .pending()
            .filter(|_| free)
            .map(|p| cards::report::Shown {
                id: p.id,
                agent: p.filing.agent.clone(),
                title: p.filing.title.clone(),
                body: p.filing.body.clone(),
                more: self.reports.pending_count().saturating_sub(1),
                expanded: self.report_expanded,
                relay: agent_screen_mcp::report::relay_on(),
            });
        if want == self.report_shown {
            return;
        }
        let was = self.report_shown.clone();
        self.report_shown.clone_from(&want);
        card.update(cx, |card, _, cx| {
            card.shown.clone_from(&want);
            cx.notify();
        })
        .ok();
        let Some(want) = want else {
            native::order_out(&window);
            return;
        };
        let Some((screen, _)) = self.host_screen() else {
            tracing::debug!("bug report card: no screen to show it on");
            return;
        };
        let (w, h) = (
            f64::from(cards::help::WIDTH),
            f64::from(cards::report::height(want.expanded)),
        );
        match was {
            // The same card grew or shrank: it stays where it is, with its
            // top edge in place.
            Some(was) if was.expanded != want.expanded => {
                native::later(move || {
                    let now = native::frame(&window);
                    let top = now.origin.y + now.size.height;
                    native::set_frame(&window, rect(now.origin.x, top - h, w, h));
                });
            }
            // Another report in the same card: its content changed, not its place.
            Some(_) => {}
            None => self.drop_status_card(window, screen, h),
        }
    }

    /// The Bug Report Card for `debugCard`: the report it shows, how many
    /// wait, the setting and the consent.
    pub(crate) fn debug_reports(&self) -> serde_json::Value {
        serde_json::json!({
            "shown": self.report_shown.as_ref().map(|s| s.id),
            "agent": self.report_shown.as_ref().map(|s| s.agent.clone()),
            "title": self.report_shown.as_ref().map(|s| s.title.clone()),
            "body": self.report_shown.as_ref().map(|s| s.body.clone()),
            "expanded": self.report_shown.as_ref().is_some_and(|s| s.expanded),
            "relayConsent": self.reports.relay_consent,
            "pending": self.reports.pending_count(),
            "automatic": self.reports.automatic,
            "consent": self.reports.consent,
            "reported": self.reports.reported().count(),
            "free": self.card_shown.is_none() && !self.peek.shown(),
        })
    }

    /// The official bug report: with the user's consent, put this app's
    /// read-only diagnostics on the clipboard and open the issue form. It
    /// reads only build and connection metadata, starts nothing and uploads
    /// nothing; the user pastes and submits it.
    pub(super) fn report_problem(cx: &mut Context<Self>) {
        let go = native::confirm(
            t("Report a Problem", "报告问题"),
            t(
                "Agent Screen copies its diagnostics to the clipboard and opens the bug report form on GitHub. They name this build and whether the app answered, with no screens, recordings, window titles or account details. Paste them into the form. For a problem in an agent session, also ask that agent to run get_diagnostics.",
                "Agent Screen 会把诊断信息复制到剪贴板，并在 GitHub 打开问题报告表单。诊断只包含当前构建和 app 是否响应，不含画面、录制、窗口标题或账号信息。请粘贴到表单里。如果问题出在某个 agent 会话里，也请让那个 agent 运行 get_diagnostics。",
            ),
            t("Copy Diagnostics and Open Form", "复制诊断并打开表单"),
        );
        if !go {
            return;
        }
        cx.spawn(async move |_, cx| {
            // A separate read-only connection to this app's own socket,
            // off the main thread that answers it.
            let report = cx
                .background_executor()
                .spawn(async move {
                    agent_screen_mcp::diagnostics::run_cli(true, env!("CARGO_PKG_VERSION"))
                })
                .await;
            let text = match report {
                Ok(report) => report,
                Err(error) => format!("diagnostics unavailable: {error}"),
            };
            native::copy(&text);
            open_with(&[OsStr::new(REPORT_FORM)]);
        })
        .detach();
    }
}
