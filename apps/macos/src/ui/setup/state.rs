//! What Settings holds besides its panes: the agent clients as the shell last read them, the Agent Displays Overview lists, and the inline steps of Reset Permissions, Move to Applications and Updates.

use super::Pill;
use crate::i18n::t;
use crate::mac::aerospace::Ignoring;
use crate::ui::theme::Theme;
use gpui::Hsla;

/// Reset Permissions: asked inline in the Permissions pane first.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum ResetStep {
    #[default]
    Idle,
    Confirm,
    Failed(String),
}

/// The update Sparkle downloaded, and whether it runs at all.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct UpdateState {
    pub available: bool,
    pub pending: Option<String>,
    /// The update the user follows on the Update card.
    pub stage: Option<agent_screen_model::update::Stage>,
    /// Agent Displays agents use, which a restart ends.
    pub agents_using: usize,
}

/// The agent clients as the shell last read them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Agents {
    /// None until the first probe ends.
    pub rows: Option<Vec<AgentRow>>,
    /// The client a Connect or Disconnect runs for, or "all".
    pub busy: Option<&'static str>,
    /// The snippet Other MCP Clients last copied.
    pub copied: Option<agent_screen_mcp::install::Snippet>,
    pub prompt: Prompt,
    /// The test prompt was copied, for the wizard's step 3.
    pub prompt_copied: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AgentRow {
    pub id: &'static str,
    pub name: &'static str,
    /// It loads servers only when it starts.
    pub restart: bool,
    pub pill: Pill,
    /// Its last Connect or Disconnect failed.
    pub error: Option<String>,
}

/// A client's pill from its config's state, and whether one of its
/// sessions loaded the tools from this copy.
pub(crate) fn pill_of(state: &agent_screen_mcp::install::State, live: bool) -> Pill {
    use agent_screen_mcp::install::State;
    match state {
        State::Connected if live => Pill::Live,
        State::Connected => Pill::Configured,
        State::StalePath(_) => Pill::Stale,
        State::NotConnected => Pill::NotConnected,
        State::InvalidConfig(_) => Pill::Invalid,
    }
}

/// The line under a client: why its last Connect failed, else why its
/// config can't be read.
pub(crate) fn row_error(
    state: &agent_screen_mcp::install::State,
    action: Option<String>,
) -> Option<String> {
    use agent_screen_mcp::install::State;
    action.or_else(|| match state {
        State::InvalidConfig(e) => Some(e.clone()),
        _ => None,
    })
}

/// AeroSpace leaves Agent Displays to it: not set up, whether its build
/// has the option or not (Set Up… explains either).
pub(crate) fn aerospace_unset(ignoring: Option<Ignoring>) -> bool {
    matches!(ignoring, Some(Ignoring::Available | Ignoring::Unsupported))
}

/// The test prompt, before or after an agent loads the tools.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum Prompt {
    #[default]
    Hidden,
    Waiting {
        copied: bool,
    },
    /// The agent that loaded the tools.
    Done(String),
}

/// An Agent Display as Overview lists it: its label and its state in
/// Peek's words.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct LiveDisplay {
    pub label: String,
    pub status: String,
    pub tone: StatusTone,
}

/// A state's color, picked by the window's theme.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StatusTone {
    Green,
    Orange,
    Accent,
    Secondary,
}

impl StatusTone {
    pub(super) fn color(self, theme: &Theme) -> Hsla {
        match self {
            Self::Green => theme.green,
            Self::Orange => theme.orange,
            Self::Accent => theme.accent,
            Self::Secondary => theme.secondary,
        }
    }
}

/// What to ask an agent first.
#[expect(
    non_snake_case,
    reason = "localized constant-like helper retains historical TEST_PROMPT name across callers"
)]
pub(crate) fn TEST_PROMPT() -> &'static str {
    t(
        "Use Agent Screen to open Calculator and compute 12 × 34",
        "用 Agent Screen 打开计算器算 12 × 34",
    )
}

/// `debugShow setup-agents-…`: made-up rows, one of each state for
/// `setup-agents-mixed`, configured ones for the test prompt.
pub(crate) fn preview_rows(surface: &str) -> Vec<AgentRow> {
    let row = |id: &'static str, pill: Pill, error: Option<&str>| {
        let client = agent_screen_mcp::install::client(id).expect("a client in the registry");
        AgentRow {
            id,
            name: client.name,
            restart: client.restart,
            pill,
            error: error.map(str::to_string),
        }
    };
    if surface != "setup-agents-mixed" {
        return vec![
            row("claude-code", Pill::Configured, None),
            row("codex", Pill::Configured, None),
        ];
    }
    vec![
        row("claude-code", Pill::Live, None),
        row("codex", Pill::Configured, None),
        row("claude-desktop", Pill::Configured, None),
        row("cursor", Pill::Stale, None),
        row(
            "zed",
            Pill::Invalid,
            Some("settings.json was left as it is: expected a value at line 4"),
        ),
        row("gemini-cli", Pill::NotConnected, None),
        row("opencode", Pill::NotConnected, None),
    ]
}

/// Move to Applications, while the bundle runs from a temporary place.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) enum MoveStep {
    #[default]
    Idle,
    /// Applications has an Agent Screen: replace it?
    AskReplace,
    Copying,
    Failed(String),
}
