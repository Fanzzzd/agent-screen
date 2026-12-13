use super::*;
use crate::access::{Authority, Refusal};

mod access;
mod geometry;
mod handover;
mod lifecycle;
mod placement;
mod records;

#[expect(
    clippy::unnecessary_wraps,
    reason = "call sites pass the Option the API takes"
)]
fn owner(connection: u64) -> Option<Owner> {
    Some(Owner {
        session_key: "s".into(),
        client: "Codex".into(),
        title: "订机票".into(),
        connection,
    })
}

fn displays() -> Displays<()> {
    let mut d = Displays::default();
    d.add(7, "Agent Screen 1".into(), DEFAULT_SIZE, owner(1), ());
    d
}

/// Claim and confirm, as `place_window` does around the move.
fn over(
    d: &mut Displays<()>,
    id: DisplayId,
    target: WindowTarget,
    authority: &Authority,
) -> Result<(), Refusal> {
    let ticket = d.hand_over(id, target, authority, None)?;
    d.confirm_hand_over(id, target, &ticket)?;
    assert!(d.commit_hand_over(id, &ticket, None));
    Ok(())
}

fn users(window: WindowId) -> WindowTarget {
    WindowTarget {
        pid: 60,
        window_id: window,
    }
}

fn safari() -> Authority {
    Authority::Grant {
        bundle_id: Some("com.apple.Safari".into()),
    }
}

fn grant_safari(d: &mut Displays<()>) {
    d.access_mut(7).unwrap().grant_apps([crate::access::AppId {
        bundle_id: "com.apple.Safari".into(),
        name: "Safari".into(),
    }]);
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "call sites pass the Option the API takes"
)]
fn session_owner(key: &str, connection: u64, title: &str) -> Option<Owner> {
    Some(Owner {
        session_key: key.into(),
        client: "Codex".into(),
        title: title.into(),
        connection,
    })
}

/// Session "s" uses displays 7 and 8; session "t" uses 9.
fn two_of_one_session() -> Displays<()> {
    let mut d = displays();
    d.add(
        8,
        "Agent Screen 2".into(),
        DEFAULT_SIZE,
        session_owner("s", 1, "退票"),
        (),
    );
    d.add(
        9,
        "Agent Screen 3".into(),
        DEFAULT_SIZE,
        session_owner("t", 2, "Other"),
        (),
    );
    d
}

fn launched(window: WindowId) -> WindowTarget {
    WindowTarget {
        pid: 5,
        window_id: window,
    }
}
