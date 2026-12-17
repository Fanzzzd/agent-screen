use super::*;
use crate::access::{Authority, Refusal};
use crate::model::{EndReason, Home, Owner, Rect, WindowId};
use crate::request::{Answer, Kind, NamedWindow, Resolution};
use crate::session::Liveness;

mod ownership;
mod transfer;

fn owner(key: &str, client: &str, title: &str, connection: u64) -> Owner {
    Owner {
        session_key: key.into(),
        client: client.into(),
        title: title.into(),
        connection,
    }
}

/// Display 7 is Claude Code's, task B, holding the window; display 8
/// is Codex's, task A, asking.
fn two_sessions() -> Displays<()> {
    let mut d = Displays::default();
    d.add(
        7,
        "d7".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "task B", 1)),
        (),
    );
    d.add(
        8,
        "d8".into(),
        (800.0, 600.0),
        Some(owner("asker", "Codex", "task A", 2)),
        (),
    );
    d
}

fn wechat(window: WindowId) -> WindowTarget {
    WindowTarget {
        pid: 30,
        window_id: window,
    }
}

fn named(window: WindowId) -> NamedWindow {
    NamedWindow {
        target: wechat(window),
        app: "WeChat".into(),
        title: "Chats".into(),
    }
}

fn home() -> Home {
    Home {
        display: None,
        frame: Rect::new(10.0, 20.0, 900.0, 700.0),
        workspace: Some("2".into()),
        minimized: false,
        space: None,
    }
}

/// Holder session "holder" with displays 7 and 9; asker 8.
fn holder_with_two_displays() -> Displays<()> {
    let mut d = two_sessions();
    d.add(
        9,
        "d9".into(),
        (800.0, 600.0),
        Some(owner("holder", "Claude Code", "task B 2", 1)),
        (),
    );
    d
}
