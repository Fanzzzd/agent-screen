use super::*;
use crate::model::{DisplayId, Displays, Disposition, EndReason, Origin, Owner, WindowTarget};

mod entries;
mod lookups;
mod negotiation;
mod restart;
mod rules;
mod say;
mod transfer;
mod wait;

const IDLE: u64 = IDLE_MS;

fn owner(key: &str, client: &str, title: &str, connection: u64) -> Owner {
    Owner {
        session_key: key.into(),
        client: client.into(),
        title: title.into(),
        connection,
    }
}

/// Display 7 is Claude Code's, "Watch `WeCom`", holding `WeCom`'s window;
/// display 8 is Codex's, "Send report"; display 9 is Cursor's.
fn sessions() -> Displays<()> {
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
    d.add(
        9,
        "d9".into(),
        (800.0, 600.0),
        Some(owner("third", "Cursor", "Third", 3)),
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

fn json(entries: &[Entry]) -> String {
    format!(r#""turns":{}"#, serde_json::to_string(entries).unwrap())
}

fn free() -> Usage {
    Usage::default()
}

fn at(touch: u64) -> Usage {
    Usage {
        last_touch_ms: Some(touch),
        ..Usage::default()
    }
}

fn avail(
    turn: Turn,
    u: &Usage,
    released: bool,
    holder: Holder,
    idle_ms: u64,
    now_ms: u64,
) -> Avail {
    avail_with_promise(turn, u, released, None, false, holder, idle_ms, now_ms)
}

fn transfer(
    d: &mut Displays<()>,
    from: DisplayId,
    to: DisplayId,
    target: WindowTarget,
    app: &str,
    now_ms: u64,
) -> Result<crate::held::Transfer, String> {
    d.turn_transfer_on_review(from, to, target, app, now_ms, false)
}

fn leave_waiter(turns: &mut Turns, window: WindowId, waiter: DisplayId, now_ms: u64) {
    if let Some(tok) = turns.waiter_token(window, waiter) {
        assert!(turns.leave_call_token(window, waiter, tok, now_ms));
    }
}

fn mv(d: &mut Displays<()>, to: DisplayId, why: Why, now: u64) {
    assert!(d.turn_moved_if(123, to, why, None, now, None, None));
}

/// The app restarted: displays 17 ("asker") and 18 ("holder") are new,
/// and each adopted the apps its session started.
fn restarted() -> Displays<()> {
    let mut d = Displays::default();
    d.add(
        17,
        "d17".into(),
        (800.0, 600.0),
        Some(owner("asker", "Codex", "Send report", 4)),
        (),
    );
    d.get_mut(17).unwrap().started.insert(30);
    d
}

fn saved(window: WindowId, pid: i32, turn: Turn, from: Option<&str>) -> Saved {
    Saved {
        holder: 8,
        window,
        pid,
        app: "WeCom".into(),
        turn,
        from: from.map(str::to_string),
        purpose: None,
    }
}
