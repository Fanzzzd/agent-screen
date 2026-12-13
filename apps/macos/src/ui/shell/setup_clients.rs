use super::{Shell, open_with, shown_client};
use crate::i18n::t;
use crate::mac::native;
use crate::ui::setup;
use gpui::{AppContext, Context};
use std::ffi::OsStr;

/// `Shell::agents_busy` for a Connect of every detected client.
const ALL_CLIENTS: &str = "all";

/// Where the Agents section reads and writes clients' configs: the home
/// `AGENTSCREEN_AGENTS_HOME` names in a build with test hooks, so a test
/// never touches the user's configs; otherwise this user's.
fn agents_env() -> agent_screen_mcp::install::Env {
    use agent_screen_mcp::install::Env;
    match agents_test_home() {
        Some(home) => Env::for_home(home),
        None => Env::current(),
    }
}

pub(super) fn agents_test_home() -> Option<std::path::PathBuf> {
    agents_home_for(
        crate::control::debug_methods(),
        std::env::var_os("AGENTSCREEN_AGENTS_HOME"),
    )
}

/// The registry clients whose sessions loaded the tools from this app
/// process: "Live now". A time saved by an earlier run says nothing about
/// a connection now.
pub(super) fn live_clients(agent_ready: &[String]) -> Vec<&'static str> {
    agent_ready
        .iter()
        .filter_map(|name| agent_screen_mcp::install::client_for_info(name).map(|c| c.id))
        .collect()
}

/// The test home: only with test hooks, and only a named, absolute one.
pub(super) fn agents_home_for(
    hooks: bool,
    home: Option<std::ffi::OsString>,
) -> Option<std::path::PathBuf> {
    let home = std::path::PathBuf::from(home.filter(|h| !h.is_empty())?);
    (hooks && home.is_absolute()).then_some(home)
}

impl Shell {
    /// Every agent client's state, off the main thread: Claude Code's
    /// config holds every project's history and can be large. Runs when
    /// Settings opens and after each Connect or Disconnect.
    pub(super) fn probe_agents(cx: &mut Context<Self>) {
        cx.spawn(async move |shell, cx| {
            let probed = cx
                .background_spawn(async {
                    let exe = std::env::current_exe().unwrap_or_default();
                    agent_screen_mcp::install::status(&exe, &agents_env())
                        .into_iter()
                        .map(|s| (s.client, s.detected, s.state))
                        .collect::<Vec<_>>()
                })
                .await;
            shell
                .update(cx, |shell, cx| {
                    use agent_screen_mcp::install::State;
                    shell.registered = probed
                        .iter()
                        .filter(|(_, _, state)| *state == State::Connected)
                        .map(|(client, _, _)| client.name)
                        .collect();
                    shell.agents = Some(
                        probed
                            .into_iter()
                            .filter(|(_, detected, state)| {
                                *detected || *state != State::NotConnected
                            })
                            .map(|(client, _, state)| (client, state))
                            .collect(),
                    );
                    shell.push_setup(cx);
                    if std::mem::take(&mut shell.connect_after_probe) {
                        shell.connect_client(None, cx);
                    }
                })
                .ok();
        })
        .detach();
    }

    /// Connect: register the MCP server with `id`'s client, or with
    /// every detected client not connected yet, then read the states
    /// again. A failure shows under its row; nothing asks in a modal.
    pub(crate) fn connect_client(&mut self, id: Option<&'static str>, cx: &mut Context<Self>) {
        use agent_screen_mcp::install::{self, Options, State};
        if self.agents_busy.is_some() || self.previews.agents.is_some() {
            return;
        }
        let clients: Vec<&'static install::Client> = match id {
            Some(id) => install::client(id).into_iter().collect(),
            None => self
                .agents
                .iter()
                .flatten()
                .filter(|(_, state)| matches!(state, State::NotConnected | State::StalePath(_)))
                .map(|(client, _)| *client)
                .collect(),
        };
        if clients.is_empty() {
            return;
        }
        self.agents_busy = Some(id.unwrap_or(ALL_CLIENTS));
        for c in &clients {
            self.agent_errors.retain(|(id, _)| *id != c.id);
        }
        self.push_setup(cx);
        cx.spawn(async move |shell, cx| {
            let failed: Vec<(&'static str, String)> = cx
                .background_spawn(async move {
                    let exe = std::env::current_exe().unwrap_or_default();
                    let options = Options {
                        clients: Some(clients),
                        ..Options::default()
                    };
                    let report = install::install(&exe, &agents_env(), &options);
                    for o in &report.outcomes {
                        match &o.result {
                            Ok(done) => log::info!("{}: {done}", o.client.name),
                            Err(error) => log::warn!("{}: {error}", o.client.name),
                        }
                    }
                    report
                        .outcomes
                        .into_iter()
                        .filter_map(|o| o.result.err().map(|e| (o.client.id, e)))
                        .collect()
                })
                .await;
            shell
                .update(cx, |shell, cx| {
                    shell.agents_busy = None;
                    shell.agent_errors.extend(failed);
                    Self::probe_agents(cx);
                })
                .ok();
        })
        .detach();
    }

    /// Disconnect: take Agent Screen's entry out of `id`'s config.
    pub(crate) fn disconnect_client(&mut self, id: &'static str, cx: &mut Context<Self>) {
        use agent_screen_mcp::install;
        if self.agents_busy.is_some() || self.previews.agents.is_some() {
            return;
        }
        let Some(client) = install::client(id) else {
            return;
        };
        self.agents_busy = Some(id);
        self.agent_errors.retain(|(c, _)| *c != id);
        self.push_setup(cx);
        cx.spawn(async move |shell, cx| {
            let failed: Vec<(&'static str, String)> = cx
                .background_spawn(async move {
                    let exe = std::env::current_exe().unwrap_or_default();
                    install::uninstall(&exe, &agents_env(), Some(&[client]), false)
                        .into_iter()
                        .filter_map(|r| r.result.err().map(|e| (r.client.id, e)))
                        .collect()
                })
                .await;
            shell
                .update(cx, |shell, cx| {
                    shell.agents_busy = None;
                    shell.agent_errors.extend(failed);
                    Self::probe_agents(cx);
                })
                .ok();
        })
        .detach();
    }

    /// Show the config file of a client whose config can't be read.
    #[expect(
        clippy::unused_self,
        reason = "the setup window calls it on the Shell it was told through"
    )]
    pub(crate) fn reveal_config(&self, id: &'static str) {
        if let Some(client) = agent_screen_mcp::install::client(id) {
            open_with(&[OsStr::new("-R"), client.config(&agents_env()).as_os_str()]);
        }
    }

    pub(crate) fn copy_snippet(
        &mut self,
        kind: agent_screen_mcp::install::Snippet,
        cx: &mut Context<Self>,
    ) {
        let exe = std::env::current_exe().unwrap_or_default();
        native::copy(&agent_screen_mcp::install::snippet(kind, &exe));
        self.snippet_copied = Some(kind);
        self.push_setup(cx);
    }

    pub(crate) fn copy_test_prompt(&mut self, cx: &mut Context<Self>) {
        native::copy(setup::TEST_PROMPT());
        self.prompt_copied = true;
        self.push_setup(cx);
    }

    /// The Agents section's rows, as the probe last read them, live or
    /// configured by whether one of the client's sessions loaded the tools
    /// from this app process.
    pub(super) fn agent_rows(&self) -> Option<Vec<setup::AgentRow>> {
        let live = live_clients(&self.agent_ready);
        let rows = self
            .agents
            .as_ref()?
            .iter()
            .map(|(client, state)| setup::AgentRow {
                id: client.id,
                name: client.name,
                restart: client.restart,
                pill: setup::pill_of(state, live.contains(&client.id)),
                error: setup::row_error(
                    state,
                    self.agent_errors
                        .iter()
                        .rev()
                        .find(|(id, _)| *id == client.id)
                        .map(|(_, e)| e.clone()),
                ),
            });
        Some(rows.collect())
    }

    /// The test prompt: once permissions are ready and a client runs this
    /// copy, until an agent loads the tools, then green for the rest of the
    /// run.
    pub(super) fn test_prompt(&mut self, ready: bool, configured: bool) -> setup::Prompt {
        if let Some(agent) = self.agents_ready()
            && self.prompt_shown
        {
            return setup::Prompt::Done(agent);
        }
        if ready && configured && self.agent_ready.is_empty() && self.tools_never {
            self.prompt_shown = true;
            return setup::Prompt::Waiting {
                copied: self.prompt_copied,
            };
        }
        setup::Prompt::Hidden
    }

    pub(crate) fn last_agent_ready(&self) -> Option<String> {
        self.agents_ready()
    }

    /// The agents that loaded the tools since Agent Screen started, by name.
    pub(super) fn agents_ready(&self) -> Option<String> {
        let names: Vec<String> = self.agent_ready.iter().map(|c| shown_client(c)).collect();
        match names.as_slice() {
            [] => None,
            [one] => Some(one.clone()),
            [rest @ .., last] => Some(format!("{} {} {last}", rest.join(", "), t("and", "和"))),
        }
    }

    /// An agent's MCP server listed the tools: setup worked on its side.
    pub(crate) fn agent_ready(&mut self, client: String, cx: &mut Context<Self>) {
        log::info!("{client} loaded the tools");
        native::remember_tools_loaded(&client);
        self.tools_last = native::tools_last_loaded();
        if !self.agent_ready.contains(&client) {
            self.agent_ready.push(client);
        }
        self.push_setup(cx);
    }
}
