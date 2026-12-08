//! YOLO across Agent Screen's own update restart (ADR 0037).
//!
//! YOLO lives in memory and ends when Agent Screen restarts (ADR 0025).
//! A restart Agent Screen makes to update itself is the one exception:
//! just before it, the app writes a sealed `Ticket`, and the next launch
//! takes it, at most once, and turns YOLO back on only when `admit` says
//! so. Every check fails closed.

use crate::autonomy::YoloEnd;
use serde::Deserialize;
use serde_json::{Value, json};

/// How long a ticket stays good after it was written: an update restart
/// takes seconds, so anything older is another launch.
pub const TTL_MS: u64 = 120_000;

/// What restarted the app.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Sparkle installed an update and relaunched the app.
    Update,
    /// `AgentScreen quit --for-install`: a script replacing the app.
    Install,
}

impl Reason {
    pub fn as_str(self) -> &'static str {
        match self {
            Reason::Update => "update",
            Reason::Install => "install",
        }
    }

    pub fn parse(name: &str) -> Option<Reason> {
        match name {
            "update" => Some(Reason::Update),
            "install" => Some(Reason::Install),
            _ => None,
        }
    }
}

/// What the quitting app leaves for the next launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Ticket {
    /// Wall clock, in ms since 1970, when it was written.
    pub issued_ms: u64,
    /// `kern.bootsessionuuid` when it was written.
    pub boot: String,
    /// CoreGraphics' login session id when it was written.
    pub session: String,
    /// The version that wrote it.
    pub from_version: String,
    pub reason: Reason,
}

impl Ticket {
    pub fn to_json(&self) -> Value {
        json!({
            "issuedMs": self.issued_ms,
            "boot": self.boot,
            "session": self.session,
            "fromVersion": self.from_version,
            "reason": self.reason.as_str(),
        })
    }

    /// The ticket `to_json` wrote, or None for anything else: a field
    /// missing, repeated, unknown or of the wrong type, or a reason this
    /// version doesn't know.
    pub fn from_json(text: &str) -> Option<Ticket> {
        // An object only: serde's derived struct would also read an array.
        if !text.trim_start().starts_with('{') {
            return None;
        }
        let wire: Wire = serde_json::from_str(text).ok()?;
        Some(Ticket {
            issued_ms: wire.issued_ms,
            boot: wire.boot,
            session: wire.session,
            from_version: wire.from_version,
            reason: Reason::parse(&wire.reason)?,
        })
    }
}

/// `Ticket::to_json`'s shape, exactly: serde's derived struct refuses an
/// unknown field and a repeated one.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Wire {
    issued_ms: u64,
    boot: String,
    session: String,
    from_version: String,
    reason: String,
}

/// The launch reading a ticket.
pub struct Now<'a> {
    /// Wall clock, in ms since 1970.
    pub wall_ms: u64,
    pub boot: &'a str,
    pub session: &'a str,
    /// The login session is the one on the console, not switched out.
    pub on_console: bool,
    /// The screen is locked.
    pub locked: bool,
}

/// Why a ticket doesn't turn YOLO back on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    Expired,
    FromTheFuture,
    OtherBoot,
    OtherSession,
    Locked,
    NotOnConsole,
    /// The Autonomy setting's seal didn't check.
    SettingRejected,
    /// The Autonomy setting says YOLO ended before the restart, or was
    /// never on: only a record written while YOLO was on says
    /// `yoloEnded: "restarted"`.
    YoloEnded,
}

impl Refusal {
    pub fn as_str(self) -> &'static str {
        match self {
            Refusal::Expired => "expired",
            Refusal::FromTheFuture => "fromTheFuture",
            Refusal::OtherBoot => "otherBoot",
            Refusal::OtherSession => "otherSession",
            Refusal::Locked => "locked",
            Refusal::NotOnConsole => "notOnConsole",
            Refusal::SettingRejected => "settingRejected",
            Refusal::YoloEnded => "yoloEnded",
        }
    }
}

/// Whether `ticket` turns YOLO back on at launch `now`. Ok only within
/// `TTL_MS` of it, in the same boot and login session, on the console,
/// with the screen unlocked, the Autonomy setting's seal good and the
/// setting's `yolo_ended` saying YOLO was on at the restart, so a ticket
/// that outlived a Stop never passes. A boot or session id that is empty
/// on either side never matches.
pub fn admit(
    ticket: &Ticket,
    now: &Now<'_>,
    setting_good: bool,
    yolo_ended: Option<YoloEnd>,
) -> Result<(), Refusal> {
    if !setting_good {
        return Err(Refusal::SettingRejected);
    }
    if yolo_ended != Some(YoloEnd::Restarted) {
        return Err(Refusal::YoloEnded);
    }
    if now.locked {
        return Err(Refusal::Locked);
    }
    if !now.on_console {
        return Err(Refusal::NotOnConsole);
    }
    if ticket.boot.is_empty() || now.boot.is_empty() || ticket.boot != now.boot {
        return Err(Refusal::OtherBoot);
    }
    if ticket.session.is_empty() || now.session.is_empty() || ticket.session != now.session {
        return Err(Refusal::OtherSession);
    }
    if now.wall_ms < ticket.issued_ms {
        return Err(Refusal::FromTheFuture);
    }
    if now.wall_ms - ticket.issued_ms > TTL_MS {
        return Err(Refusal::Expired);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_800_000_000_000;
    /// What the setting says while YOLO is on.
    const LEFT_ON: Option<YoloEnd> = Some(YoloEnd::Restarted);

    fn ticket() -> Ticket {
        Ticket {
            issued_ms: T0,
            boot: "boot-a".into(),
            session: "session-a".into(),
            from_version: "0.9.0".into(),
            reason: Reason::Update,
        }
    }

    fn now(wall_ms: u64) -> Now<'static> {
        Now {
            wall_ms,
            boot: "boot-a",
            session: "session-a",
            on_console: true,
            locked: false,
        }
    }

    #[test]
    fn a_ticket_from_this_sitting_is_admitted_up_to_its_ttl() {
        let t = ticket();
        assert_eq!(admit(&t, &now(T0), true, LEFT_ON), Ok(()));
        assert_eq!(admit(&t, &now(T0 + 5_000), true, LEFT_ON), Ok(()));
        assert_eq!(admit(&t, &now(T0 + TTL_MS), true, LEFT_ON), Ok(()));
        assert_eq!(
            admit(&t, &now(T0 + TTL_MS + 1), true, LEFT_ON),
            Err(Refusal::Expired)
        );
        assert_eq!(
            admit(&t, &now(T0 + 121_000), true, LEFT_ON),
            Err(Refusal::Expired)
        );
    }

    #[test]
    fn a_clock_behind_the_ticket_is_refused() {
        assert_eq!(
            admit(&ticket(), &now(T0 - 1), true, LEFT_ON),
            Err(Refusal::FromTheFuture)
        );
    }

    #[test]
    fn another_boot_or_session_is_refused_and_empty_never_matches() {
        let t = ticket();
        let mut n = now(T0);
        n.boot = "boot-b";
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::OtherBoot));
        n.boot = "";
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::OtherBoot));
        let mut n = now(T0);
        n.session = "session-b";
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::OtherSession));
        n.session = "";
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::OtherSession));

        // Empty on both sides is no match either.
        let mut empty = ticket();
        empty.boot = String::new();
        let mut n = now(T0);
        n.boot = "";
        assert_eq!(admit(&empty, &n, true, LEFT_ON), Err(Refusal::OtherBoot));
        let mut empty = ticket();
        empty.session = String::new();
        let mut n = now(T0);
        n.session = "";
        assert_eq!(admit(&empty, &n, true, LEFT_ON), Err(Refusal::OtherSession));
    }

    #[test]
    fn a_locked_screen_another_console_or_a_rejected_setting_is_refused() {
        let t = ticket();
        let mut n = now(T0);
        n.locked = true;
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::Locked));
        let mut n = now(T0);
        n.on_console = false;
        assert_eq!(admit(&t, &n, true, LEFT_ON), Err(Refusal::NotOnConsole));
        assert_eq!(
            admit(&t, &now(T0), false, LEFT_ON),
            Err(Refusal::SettingRejected)
        );
        // The setting is checked before anything else.
        let mut n = now(T0 + TTL_MS + 1);
        n.locked = true;
        assert_eq!(admit(&t, &n, false, LEFT_ON), Err(Refusal::SettingRejected));
    }

    #[test]
    fn a_setting_where_yolo_ended_refuses_a_surviving_ticket() {
        let t = ticket();
        // A sealed Ask after Stop, or a setting YOLO was never on in.
        for ended in [
            None,
            Some(YoloEnd::Stopped),
            Some(YoloEnd::Locked),
            Some(YoloEnd::Slept),
            Some(YoloEnd::SwitchedOut),
        ] {
            assert_eq!(
                admit(&t, &now(T0), true, ended),
                Err(Refusal::YoloEnded),
                "{ended:?}"
            );
        }
        // The seal is still checked first.
        assert_eq!(
            admit(&t, &now(T0), false, None),
            Err(Refusal::SettingRejected)
        );
    }

    #[test]
    fn a_sealed_ask_setting_with_no_yolo_end_refuses_admission() {
        let ask = crate::autonomy::Setting::from_json(
            r#"{"mode":"ask","protected":[],"yoloEnded":null,"allowUserDisplays":false,"unrestricted":false}"#,
        );
        assert_eq!(ask.yolo_ended, None);
        assert_eq!(
            admit(&ticket(), &now(T0), true, ask.yolo_ended),
            Err(Refusal::YoloEnded)
        );
    }

    #[test]
    fn every_refusal_has_a_name() {
        let all = [
            Refusal::Expired,
            Refusal::FromTheFuture,
            Refusal::OtherBoot,
            Refusal::OtherSession,
            Refusal::Locked,
            Refusal::NotOnConsole,
            Refusal::SettingRejected,
            Refusal::YoloEnded,
        ];
        let names: std::collections::BTreeSet<&str> = all.iter().map(|r| r.as_str()).collect();
        assert_eq!(names.len(), all.len());
    }

    #[test]
    fn a_ticket_round_trips_through_json() {
        for reason in [Reason::Update, Reason::Install] {
            let t = Ticket { reason, ..ticket() };
            let text = t.to_json().to_string();
            assert_eq!(Ticket::from_json(&text), Some(t));
        }
    }

    #[test]
    fn json_with_a_field_missing_wrong_or_unknown_is_refused() {
        let good = ticket().to_json();
        for key in ["issuedMs", "boot", "session", "fromVersion", "reason"] {
            let mut v = good.clone();
            v.as_object_mut().unwrap().remove(key);
            assert_eq!(Ticket::from_json(&v.to_string()), None, "{key}");
        }
        let mut v = good.clone();
        v["reason"] = json!("reboot");
        assert_eq!(Ticket::from_json(&v.to_string()), None);
        let mut v = good.clone();
        v["issuedMs"] = json!("1800000000000");
        assert_eq!(Ticket::from_json(&v.to_string()), None);
        let mut v = good.clone();
        v["issuedMs"] = json!(-1);
        assert_eq!(Ticket::from_json(&v.to_string()), None);
        let mut v = good;
        v["boot"] = json!(null);
        assert_eq!(Ticket::from_json(&v.to_string()), None);
        assert_eq!(Ticket::from_json("not json"), None);
        assert_eq!(Ticket::from_json("[]"), None);
    }

    #[test]
    fn json_with_an_unknown_or_repeated_field_is_refused() {
        let mut v = ticket().to_json();
        v["extra"] = json!(true);
        assert_eq!(Ticket::from_json(&v.to_string()), None);
        let good = ticket().to_json().to_string();
        let body = good.trim_start_matches('{');
        let repeated = format!(r#"{{"boot":"boot-b",{body}"#);
        assert_eq!(Ticket::from_json(&repeated), None);
        let repeated = format!(r#"{{"issuedMs":{T0},{body}"#);
        assert_eq!(Ticket::from_json(&repeated), None);
        let array = format!(r#"[{T0},"boot-a","session-a","0.9.0","update"]"#);
        assert_eq!(Ticket::from_json(&array), None);
    }
}
