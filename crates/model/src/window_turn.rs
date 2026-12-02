//! The `turns` entry: which other Agent Session has a window the reader
//! wants, and what that session is doing.
//!
//! A reply about a window another live session holds carries one entry in
//! a `turns` array, with fixed short keys, every value from the reader's
//! side:
//!
//! - `w`: the window id; `app`: its app's name.
//! - `st`: `held` when the reader has not asked for it (launch_app found
//!   it), `wait` when the reader asked with place_window.
//! - `peer`: the holder's Display Label, its task title cut at
//!   [`TITLE_MAX`] characters.
//! - `pst`: the holder's state. `use` while a call runs, within
//!   [`IDLE_MS`] of its last call, and in its Disconnect Grace; `idle`
//!   after that; `user` while the user has taken over its display.
//! - `s`: seconds in that state, from the holder's session: how long its
//!   call has run, how long since its last call, or how long since its
//!   connection closed.
//!
//! No entry when no other session is involved: the reader's own displays,
//! a Review Display (its window is the user's to give, ADR 0017) and the
//! user's windows. Object replies carry the array as a `turns` key; a
//! reply made of text carries it as one `turns: [...]` line ([`line`]).

use crate::held::{Held, Place};
use crate::model::{Displays, WindowId};
use crate::session::Liveness;
use serde_json::Value;

/// A holder with no call for this long is `idle`.
pub const IDLE_MS: u64 = 30_000;

/// The most characters of a task title in `peer`.
pub const TITLE_MAX: usize = 40;

/// How the reader stands to the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum St {
    /// Another session has it; the reader has not asked for it.
    Held,
    /// The reader asked for it with place_window; another session has it.
    Wait,
}

impl St {
    pub fn as_str(self) -> &'static str {
        match self {
            St::Held => "held",
            St::Wait => "wait",
        }
    }
}

/// What the holder is doing with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pst {
    Use,
    Idle,
    User,
}

impl Pst {
    pub fn as_str(self) -> &'static str {
        match self {
            Pst::Use => "use",
            Pst::Idle => "idle",
            Pst::User => "user",
        }
    }
}

/// One window another session has, as the reader sees it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    pub w: WindowId,
    pub app: String,
    pub st: St,
    pub peer: String,
    pub pst: Pst,
    pub s: u64,
}

impl Entry {
    /// The entry as compact JSON, keys in their fixed order.
    pub fn json(&self) -> String {
        let text = |s: &str| Value::String(s.to_string()).to_string();
        format!(
            r#"{{"w":{},"app":{},"st":"{}","peer":{},"pst":"{}","s":{}}}"#,
            self.w,
            text(&self.app),
            self.st.as_str(),
            text(&self.peer),
            self.pst.as_str(),
            self.s
        )
    }
}

/// The `turns` array, for an object reply's `turns` key.
pub fn value(entries: &[Entry]) -> Value {
    serde_json::from_str(&array(entries)).unwrap_or(Value::Null)
}

/// The `turns` line for a reply made of text, or an error's text.
pub fn line(entries: &[Entry]) -> String {
    format!("turns: {}", array(entries))
}

fn array(entries: &[Entry]) -> String {
    let items: Vec<String> = entries.iter().map(Entry::json).collect();
    format!("[{}]", items.join(","))
}

/// A Display Label for `peer`: "Claude Code · Book flights", the title cut
/// at [`TITLE_MAX`] characters.
pub fn peer(client: &str, title: &str) -> String {
    let title: String = title.chars().take(TITLE_MAX).collect();
    format!("{client} · {}", title.trim_end())
}

/// The holder's state and its seconds in it, from its session's liveness
/// and whether the user has taken over its display.
pub fn holder_state(liveness: &Liveness, takeover: bool) -> (Pst, u64) {
    let (busy, secs) = match *liveness {
        Liveness::InFlight { busy_secs } => (true, busy_secs),
        // Its Disconnect Grace: it may come back in a moment.
        Liveness::Disconnected { disconnected_secs } => (true, disconnected_secs),
        Liveness::Idle { idle_secs } => (idle_secs * 1000 < IDLE_MS, idle_secs),
    };
    let pst = if takeover {
        Pst::User
    } else if busy {
        Pst::Use
    } else {
        Pst::Idle
    };
    (pst, secs)
}

impl<H> Displays<H> {
    /// The `turns` entry for window `window` of `app` that `held` names, at
    /// monotonic `now_ms`, read fresh from the holder's display. None when
    /// no other live session holds it: a Review Display, or a holder that
    /// has ended.
    pub fn turn_entry(
        &self,
        held: &Held,
        window: WindowId,
        app: &str,
        st: St,
        now_ms: u64,
    ) -> Option<Entry> {
        if held.place == Place::Review {
            return None;
        }
        let d = self.get(held.display).filter(|d| d.is_live())?;
        let owner = d.owner.as_ref()?;
        let status = self.holder_status_at(d.id, now_ms)?;
        let (pst, s) = holder_state(&status.liveness, d.takeover);
        Some(Entry {
            w: window,
            app: app.to_string(),
            st,
            peer: peer(&owner.client, &owner.title),
            pst,
            s,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{EndReason, Origin, Owner, WindowTarget};

    fn owner(key: &str, client: &str, title: &str, connection: u64) -> Owner {
        Owner {
            session_key: key.into(),
            client: client.into(),
            title: title.into(),
            connection,
        }
    }

    /// Display 7 is Claude Code's, "Watch WeCom", holding WeCom's window;
    /// display 8 is Codex's, asking.
    fn two_sessions() -> Displays<()> {
        let mut d = Displays::default();
        d.add(
            7,
            "d7".into(),
            (800.0, 600.0),
            Some(owner("holder", "Claude Code", "Watch WeCom", 1)),
            (),
        );
        d.add(
            8,
            "d8".into(),
            (800.0, 600.0),
            Some(owner("asker", "Codex", "Send report", 2)),
            (),
        );
        d.get_mut(7).unwrap().claim(wecom(), Origin::Launched, None);
        d
    }

    fn wecom() -> WindowTarget {
        WindowTarget {
            pid: 30,
            window_id: 123,
        }
    }

    fn entry_at(d: &Displays<()>, st: St, now_ms: u64) -> Option<Entry> {
        let held = d.held_by(8, wecom(), Some(7))?;
        d.turn_entry(&held, 123, "WeCom", st, now_ms)
    }

    #[test]
    fn a_waiter_reads_the_holder_and_its_state_in_the_plans_bytes() {
        let mut d = two_sessions();
        d.sessions.note_call_start("holder", 1_000);
        d.sessions.note_call_end("holder", 2_000);
        let entry = entry_at(&d, St::Wait, 2_000 + 20_000).unwrap();
        assert_eq!(
            entry,
            Entry {
                w: 123,
                app: "WeCom".into(),
                st: St::Wait,
                peer: "Claude Code · Watch WeCom".into(),
                pst: Pst::Use,
                s: 20,
            }
        );
        // The plan's waiter example, byte for byte, with `s` at 40 and the
        // holder idle by then.
        let idle = entry_at(&d, St::Wait, 2_000 + 40_000).unwrap();
        let field = format!(r#""turns":{}"#, array(std::slice::from_ref(&idle)));
        assert_eq!(
            field,
            r#""turns":[{"w":123,"app":"WeCom","st":"wait","peer":"Claude Code · Watch WeCom","pst":"idle","s":40}]"#
        );
        // The plan counts 100 bytes for this entry with `pst` "use".
        assert_eq!(field.len(), 101);
        assert_eq!(
            line(&[idle]),
            r#"turns: [{"w":123,"app":"WeCom","st":"wait","peer":"Claude Code · Watch WeCom","pst":"idle","s":40}]"#
        );
    }

    #[test]
    fn a_launch_reads_held_while_the_holders_call_runs() {
        let mut d = two_sessions();
        d.sessions.note_call_start("holder", 5_000);
        let entry = entry_at(&d, St::Held, 5_000 + 45_000).unwrap();
        assert_eq!((entry.st, entry.pst, entry.s), (St::Held, Pst::Use, 45));
        let field = format!(r#""turns":{}"#, array(&[entry]));
        assert_eq!(
            field,
            r#""turns":[{"w":123,"app":"WeCom","st":"held","peer":"Claude Code · Watch WeCom","pst":"use","s":45}]"#
        );
        assert!(field.len() <= 106, "{} bytes", field.len());
    }

    #[test]
    fn a_takeover_reads_user_and_a_closed_connection_reads_use() {
        let mut d = two_sessions();
        d.sessions.note_call_start("holder", 0);
        d.sessions.note_call_end("holder", 0);
        d.get_mut(7).unwrap().takeover = true;
        assert_eq!(entry_at(&d, St::Wait, 90_000).unwrap().pst, Pst::User);
        d.get_mut(7).unwrap().takeover = false;
        assert_eq!(d.connection_disconnected(1, 100_000), 1);
        let entry = entry_at(&d, St::Wait, 101_000).unwrap();
        assert_eq!((entry.pst, entry.s), (Pst::Use, 1));
    }

    #[test]
    fn the_idle_line_is_thirty_seconds() {
        let idle = |secs| holder_state(&Liveness::Idle { idle_secs: secs }, false);
        assert_eq!(idle(29), (Pst::Use, 29));
        assert_eq!(idle(30), (Pst::Idle, 30));
        assert_eq!(
            holder_state(&Liveness::InFlight { busy_secs: 300 }, false),
            (Pst::Use, 300)
        );
    }

    #[test]
    fn no_entry_when_no_other_session_is_involved() {
        let mut d = two_sessions();
        // The asker's own display holds nothing against it.
        assert!(d.held_by(7, wecom(), Some(7)).is_none());
        // A Review Display's window is the user's to give.
        d.end(7, EndReason::Finished);
        let held = d.held_by(8, wecom(), Some(7)).unwrap();
        assert_eq!(held.place, Place::Review);
        assert_eq!(d.turn_entry(&held, 123, "WeCom", St::Wait, 0), None);
    }

    #[test]
    fn a_holder_that_ended_since_the_ask_gives_no_entry() {
        let mut d = two_sessions();
        let held = d.held_by(8, wecom(), Some(7)).unwrap();
        d.end(7, EndReason::Finished);
        assert_eq!(d.turn_entry(&held, 123, "WeCom", St::Wait, 0), None);
    }

    #[test]
    fn peer_cuts_the_title_at_forty_characters_and_escapes_text() {
        let long = "Compare the quarterly numbers across all regional offices";
        let p = peer("Codex", long);
        assert_eq!(p, "Codex · Compare the quarterly numbers across all");
        assert_eq!(peer("Codex", "Book flights  "), "Codex · Book flights");
        let entry = Entry {
            w: 1,
            app: "Say \"hi\"".into(),
            st: St::Held,
            peer: peer("Codex", "任务"),
            pst: Pst::Idle,
            s: 0,
        };
        let parsed: Value = serde_json::from_str(&entry.json()).unwrap();
        assert_eq!(parsed["app"], "Say \"hi\"");
        assert_eq!(parsed["peer"], "Codex · 任务");
        assert_eq!(value(&[entry])[0]["st"], "held");
    }
}
