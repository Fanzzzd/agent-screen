//! The user ending what an agent may be using (Dismissal in `CONTEXT.md`).
//! Every button and menu item for it goes through `Shell::dismiss`, which
//! asks first while an Agent Session would lose it. Add Device removes and
//! switches phones on its own confirmation pages instead.

use super::Shell;
use crate::i18n::t;
use crate::mac::{native, permissions};
use crate::model::{DisplayId, EndReason};
use agent_screen_model::phone::PhoneId;
use gpui::{App, Context};
use std::collections::BTreeMap;
use std::path::PathBuf;

/// What the user ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Dismissal {
    /// An Agent Display closes, or a User Display detaches.
    Display(DisplayId),
    /// A Phone Screen goes from Peek until the user adds it back.
    Phone(PhoneId),
    /// The agent leaves a Phone Screen, which stays.
    PhoneAgent(PhoneId),
    /// Agent Screen quits, and every display with it.
    App,
    /// Agent Screen quits and this bundle opens.
    Reopen(PathBuf),
}

/// Agents by session, as their labels.
type Agents = BTreeMap<String, String>;

impl Shell {
    pub(crate) fn dismiss(&mut self, what: Dismissal, cx: &mut Context<Self>) {
        // Its windows need a choice each, so its own sheet asks.
        if let Dismissal::Display(id) = what
            && self
                .core
                .read(cx)
                .displays
                .get(id)
                .is_some_and(crate::model::Display::is_virtual)
        {
            return self.dismiss_display(id, cx);
        }
        let losing = self.agents_losing(&what, cx);
        if losing.is_empty() {
            return self.end(what, cx);
        }
        let agents = names(&losing);
        let (title, go) = self.question(&what, cx);
        let text = losing_text(&agents);
        cx.spawn(async move |this, cx| {
            if !native::ask(title, text, go).await {
                return;
            }
            this.update(cx, |shell, cx| {
                // An agent that came meanwhile is not one the user agreed to cut off.
                let now = shell.agents_losing(&what, cx);
                if now.keys().all(|session| losing.contains_key(session)) {
                    shell.end(what, cx);
                } else {
                    shell.dismiss(what, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    fn end(&mut self, what: Dismissal, cx: &mut Context<Self>) {
        match what {
            Dismissal::Display(id) => self
                .core
                .update(cx, |core, cx| core.end(id, EndReason::ClosedByUser, cx)),
            Dismissal::Phone(id) => self.remove_phone(&id, cx),
            Dismissal::PhoneAgent(id) => {
                self.core
                    .update(cx, |core, cx| core.disconnect_phone(&id, true, cx));
            }
            Dismissal::App => self.quit(cx),
            Dismissal::Reopen(bundle) => {
                permissions::relaunch_bundle(&bundle);
                self.quit(cx);
            }
        }
    }

    /// The agents that can't go on once `what` ends.
    fn agents_losing(&self, what: &Dismissal, cx: &App) -> Agents {
        let whole_app = matches!(what, Dismissal::App | Dismissal::Reopen(_));
        let stage = self.test_stage(cx);
        let core = self.core.read(cx);
        let displays = core.displays.list.iter().filter(|d| match what {
            Dismissal::Display(id) => d.id == *id,
            Dismissal::App | Dismissal::Reopen(_) => Some(d.id) != stage,
            Dismissal::Phone(_) | Dismissal::PhoneAgent(_) => false,
        });
        let removed = match what {
            Dismissal::Phone(id) => core.catalog.related(id),
            Dismissal::PhoneAgent(id) => vec![id.clone()],
            Dismissal::Display(_) | Dismissal::App | Dismissal::Reopen(_) => Vec::new(),
        };
        let phones = core
            .phones
            .devices
            .iter()
            .filter(|(id, _)| whole_app || removed.contains(id));
        displays
            .filter(|d| d.is_live())
            .filter_map(|d| d.owner.as_ref())
            .chain(phones.filter_map(|(_, p)| p.owner.as_ref()))
            .map(|owner| (owner.session_key.clone(), owner.label()))
            .collect()
    }

    /// The alert's title and its button.
    fn question(&self, what: &Dismissal, cx: &App) -> (String, &'static str) {
        let core = self.core.read(cx);
        let display = |id| {
            core.displays
                .get(id)
                .map(|d| d.name.clone())
                .unwrap_or_default()
        };
        let phone = |id: &PhoneId| {
            core.phones
                .get(id)
                .map(|p| p.info.name.clone())
                .unwrap_or_default()
        };
        match what {
            Dismissal::Display(id) => (
                tf!("Detach “{}”?", "断开“{}”？", display(*id)),
                t("Detach", "断开连接"),
            ),
            Dismissal::Phone(id) => (
                tf!("Remove “{}”?", "移除“{}”？", phone(id)),
                t("Remove", "移除"),
            ),
            Dismissal::PhoneAgent(id) => (
                tf!(
                    "Disconnect the agent from “{}”?",
                    "断开 Agent 对“{}”的控制？",
                    phone(id)
                ),
                t("Disconnect", "断开"),
            ),
            Dismissal::App => (
                t("Quit Agent Screen?", "退出 Agent Screen？").to_owned(),
                t("Quit", "退出"),
            ),
            Dismissal::Reopen(_) => (
                t("Reopen Agent Screen?", "重新打开 Agent Screen？").to_owned(),
                t("Reopen", "重新打开"),
            ),
        }
    }
}

/// The agents' names for the alert, each once.
fn names(agents: &Agents) -> Vec<&str> {
    let mut names: Vec<&str> = agents.values().map(String::as_str).collect();
    names.sort_unstable();
    names.dedup();
    names
}

fn listed(names: &[&str]) -> String {
    names.join(t(", ", "、"))
}

fn losing_text(names: &[&str]) -> String {
    let agents = listed(names);
    if names.len() == 1 {
        tf!(
            "{agents} is still using it and can’t go on afterwards.",
            "{agents} 仍在使用，之后将无法继续操作。"
        )
    } else {
        tf!(
            "{agents} are still using it and can’t go on afterwards.",
            "{agents} 仍在使用，之后将无法继续操作。"
        )
    }
}
