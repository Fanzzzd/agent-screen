//! The records the app keeps, and the text each is kept as. The text is
//! what the JSON file of the same name held before (ADR 0035), so a
//! legacy file imported verbatim decodes as its record.

use crate::{Record, Scope};
use agent_screen_model::app_notes::AppNotes;
use agent_screen_model::autonomy::Setting;
use agent_screen_model::display_drag::Layouts;
use agent_screen_model::landing::{BadUnits, RecentMirrors, StoredSets};
use agent_screen_model::model::SerialSizes;
use agent_screen_model::remote_phone::RemotePhones;
use agent_screen_model::report::Reports;
use agent_screen_model::update::Channel;
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn parse(text: &str) -> Option<Value> {
    serde_json::from_str(text).ok()
}

impl Record for Layouts {
    const KEY: &'static str = "display-layouts";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(text)
    }
    fn encode(&self) -> String {
        serde_json::json!(self).to_string()
    }
}

/// The Autonomy Mode setting (ADR 0025).
impl Record for Setting {
    const KEY: &'static str = "autonomy";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Self::from_json(text))
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// Permissions this instance has previously observed granted:
/// `{"screen": true, "accessibility": true}`. Losing one later signals a
/// likely stale or revoked TCC entry. Cleared on Reset Permissions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PermissionsSeen {
    pub screen: bool,
    pub accessibility: bool,
}

impl Record for PermissionsSeen {
    const KEY: &'static str = "permissions-seen";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let value = parse(text)?;
        Some(Self {
            screen: value
                .get("screen")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            accessibility: value
                .get("accessibility")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        })
    }
    fn encode(&self) -> String {
        json!({ "screen": self.screen, "accessibility": self.accessibility }).to_string()
    }
}

/// Whether returned windows wait on the Transit Display (ADR 0031):
/// `{"on": true}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Transit {
    pub on: bool,
}

impl Record for Transit {
    const KEY: &'static str = "transit";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let on = parse(text)?.get("on")?.as_bool()?;
        Some(Self { on })
    }
    fn encode(&self) -> String {
        json!({ "on": self.on }).to_string()
    }
}

/// Whether the user folded the Viewer's sidebar away: `{"folded": true}`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ViewerSidebar {
    pub folded: bool,
}

impl Record for ViewerSidebar {
    const KEY: &'static str = "viewer-sidebar";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let folded = parse(text)?.get("folded")?.as_bool()?;
        Some(Self { folded })
    }
    fn encode(&self) -> String {
        json!({ "folded": self.folded }).to_string()
    }
}

/// Bug reports' setting, consents and the reports opened (ADR 0024).
impl Record for Reports {
    const KEY: &'static str = "reports";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        parse(text).map(|value| Self::from_json(&value))
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// The update channel: `{"channel": "stable"}`. One this version doesn't
/// know reads as Stable.
impl Record for Channel {
    const KEY: &'static str = "update-channel";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let value = parse(text)?;
        Some(
            value
                .get("channel")
                .and_then(Value::as_str)
                .and_then(Self::parse)
                .unwrap_or_default(),
        )
    }
    fn encode(&self) -> String {
        json!({ "channel": self.as_str() }).to_string()
    }
}

/// The last version the Update card told the user about: `{"told": v}`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UpdateTold(pub String);

impl Record for UpdateTold {
    const KEY: &'static str = "update-told";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        let told = parse(text)?.get("told")?.as_str()?.to_string();
        Some(Self(told))
    }
    fn encode(&self) -> String {
        json!({ "told": self.0 }).to_string()
    }
}

/// The phones the user dismissed, as `Phones::dismissed_to_json` writes
/// them and `Phones::load_dismissed_json` reads them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DismissedPhones(pub Value);

impl Record for DismissedPhones {
    const KEY: &'static str = "dismissed-phones";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        parse(text).map(DismissedPhones)
    }
    fn encode(&self) -> String {
        self.0.to_string()
    }
}

/// User-configured remote phones reachable over EraMesh or Tailscale (ADR 0035).
impl Record for RemotePhones {
    const KEY: &'static str = "remote-phones";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        parse(text).map(|v| Self::from_json(&v))
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// The wallpaper Agent Displays wear, as `wallpaper::Choice::as_str` says
/// it: plain text, not JSON.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DesktopPicture(pub String);

impl Record for DesktopPicture {
    const KEY: &'static str = "desktop-picture";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Some(Self(text.to_string()))
    }
    fn encode(&self) -> String {
        self.0.clone()
    }
}

/// The size each of the instance's serials was last leased for.
impl Record for SerialSizes {
    const KEY: &'static str = "serials";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(&parse(text)?)
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// Where this instance's new displays landed on the user's screen.
impl Record for BadUnits {
    const KEY: &'static str = "bad-units";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(&parse(text)?)
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// When this instance's displays landed on the user's screen lately.
impl Record for RecentMirrors {
    const KEY: &'static str = "mirrors";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(&parse(text)?)
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// The display sets Agent Screen stored an arrangement for: WindowServer's,
/// so every instance shares them.
impl Record for StoredSets {
    const KEY: &'static str = "arrangements";
    const SCOPE: Scope = Scope::Machine;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(&parse(text)?)
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}

/// ColorSync identities of Agent Screen's serials, by serial: every
/// instance's, since reclaim keeps them all (ADR 0009).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Identities(pub BTreeMap<String, String>);

impl Record for Identities {
    const KEY: &'static str = "identities";
    const SCOPE: Scope = Scope::Machine;
    fn decode(text: &str) -> Option<Self> {
        serde_json::from_str(text).ok().map(Identities)
    }
    fn encode(&self) -> String {
        serde_json::to_string_pretty(&self.0).unwrap_or_default()
    }
}

/// App Notes (ADR 0037): learned notes by bundle id and the built-in
/// notes deleted. Plain, not sealed (ADR 0036): a note is a UI tip and
/// grants agents nothing. Per instance, so the e2e instance never
/// changes the user's notes.
impl Record for AppNotes {
    const KEY: &'static str = "app-notes";
    const SCOPE: Scope = Scope::Instance;
    fn decode(text: &str) -> Option<Self> {
        Self::from_json(&parse(text)?)
    }
    fn encode(&self) -> String {
        self.to_json().to_string()
    }
}
