//! Agent Displays park on the side of the user's screens Settings picks
//! (ADR 0026). Set to left, a new display parks at the top-left corner
//! or beside the Agent Displays there, shares no edge with a user display,
//! and leaves the right outer edge to the displays already there, where
//! Universal Control attaches a Mac linked on the right. Set back to right
//! while it is in use, it stays where it is; once it ends, it crosses to
//! the right, and the next display parks there.
//!
//! Then Auto (ADR 0026): with no side file and a made-up Universal Control
//! peer on the right (`AGENTSCREEN_TEST_UC_PEER`), the app parks on the left
//! by itself and writes `{"side": "left", "mode": "auto"}`, which AeroSpace's
//! closet reads; Right picked by hand stays right and reports the conflict;
//! Auto again goes back to the left.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e parkside
//!
//! Makes 2 displays at most, one at a time; the second is usually the
//! first, reused. The e2e instance's side is right again at the end.

#![expect(
    clippy::float_cmp,
    reason = "window frames are whole points read back from the system, so exact equality is the check"
)]

use std::process::ExitCode;

use agent_screen_model::model::DisplayRole;
use agent_screen_tests::{
    Control, Value, check, create_display_default as create, e2e_println, json, park_side_file,
    run_e2e, sh, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};

fn main() -> ExitCode {
    run_e2e(|| {
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test().and_then(|()| auto());
        // Right again, whatever happened, for the scripts after this one.
        if let Ok(control) = Control::connect() {
            set_side(&control, "right").ok();
        }
        stop_test_app();
        result
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Shown {
    id: u64,
    role: DisplayRole,
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}

impl Shown {
    fn max_x(&self) -> f64 {
        self.x + self.width
    }
    fn max_y(&self) -> f64 {
        self.y + self.height
    }
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "display ids and vendor codes are small whole numbers printed as floats"
)]
/// Every online display, AeroSpace's closet left out.
fn online() -> Result<Vec<Shown>> {
    let out = sh(
        "/usr/bin/swift",
        &[
            "-e",
            "import CoreGraphics
var ids = [CGDirectDisplayID](repeating: 0, count: 32); var n: UInt32 = 0
CGGetOnlineDisplayList(32, &ids, &n)
for d in ids.prefix(Int(n)) { let b = CGDisplayBounds(d)
print(d, CGDisplayVendorNumber(d), CGDisplayModelNumber(d), b.origin.x, b.origin.y, b.width, b.height) }",
        ],
    )?;
    Ok(out
        .lines()
        .filter_map(|l| {
            let v: Vec<f64> = l
                .split_whitespace()
                .filter_map(|p| p.parse().ok())
                .collect();
            let [id, vendor, model, x, y, width, height] = v[..] else {
                return None;
            };
            let role = DisplayRole::from_hardware(vendor as u32, model as u32, false);
            (role != DisplayRole::Closet).then_some(Shown {
                id: id as u64,
                role,
                x,
                y,
                width,
                height,
            })
        })
        .collect())
}

fn set_side(control: &Control, side: &str) -> Result<String> {
    Ok(choose(control, side)?["side"]
        .as_str()
        .unwrap_or_default()
        .to_string())
}

/// Pick Auto, Left or Right as the selector does; the reply has the side
/// in effect, the mode and the side Universal Control asks for.
fn choose(control: &Control, choice: &str) -> Result<Value> {
    control.call(
        "debugShow",
        json!({ "surface": format!("displays-{choice}") }),
    )
}

/// Auto with a made-up peer on the right, from no side file.
fn auto() -> Result<()> {
    stop_test_app();
    let file = park_side_file()?;
    fs_err::remove_file(&file).ok();
    start_test_app(&[
        ("AGENTSCREEN_LANG", "en"),
        ("AGENTSCREEN_TEST_UC_PEER", "right"),
    ])?;
    let control = Control::connect()?;
    // The first read runs at launch, off the main thread.
    let mut state = Value::Null;
    for _ in 0..40 {
        state = choose(&control, "auto")?;
        if state["side"] == "left" && state["saved"] == true {
            break;
        }
        sleep_ms(250);
    }
    check(
        "Auto parks on the left, away from a Mac linked on the right",
        state["mode"] == "auto" && state["side"] == "left" && state["recommended"] == "left",
        state.to_string(),
    );
    let text = fs_err::read_to_string(&file).unwrap_or_default();
    let stored: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    check(
        "the file names the side in effect for AeroSpace, in Auto",
        stored["side"] == "left" && stored["mode"] == "auto",
        text,
    );
    let manual = choose(&control, "right")?;
    check(
        "Right picked by hand stays right though the peer is there",
        manual["mode"] == "manual" && manual["side"] == "right" && manual["recommended"] == "left",
        manual.to_string(),
    );
    sleep_ms(1000);
    let still = choose(&control, "right")?;
    check(
        "Auto doesn't take a manual side back",
        still["changed"] == false && still["side"] == "right",
        still.to_string(),
    );
    let back = choose(&control, "auto")?;
    check(
        "Auto again goes back to the left",
        back["changed"] == true && back["mode"] == "auto" && back["side"] == "left",
        back.to_string(),
    );
    Ok(())
}

/// Touching along a segment of positive length, not just at a corner.
fn shares_edge(a: &Shown, b: &Shown) -> bool {
    let overlap = |a0: f64, a1: f64, b0: f64, b1: f64| a1.min(b1) > a0.max(b0);
    ((a.x == b.max_x() || a.max_x() == b.x) && overlap(a.y, a.max_y(), b.y, b.max_y()))
        || ((a.y == b.max_y() || a.max_y() == b.y) && overlap(a.x, a.max_x(), b.x, b.max_x()))
}

// Another instance may occupy the corner. Follow only the contiguous
// row that meets it, leaving higher rows out of the anchor.
fn check_left_corner(before: &[Shown], after: &[Shown], one: Shown, left: f64, top: f64) {
    let mut anchor = left;
    while let Some(neighbor) = before.iter().find(|d| {
        d.role == DisplayRole::Agent && d.max_x() == anchor && d.x < anchor && d.max_y() == top
    }) {
        anchor = neighbor.x;
    }
    check(
        "it meets the first free corner on the left",
        one.max_x() == anchor && one.max_y() == top,
        format!("{one:?}, expected corner ({anchor}, {top})"),
    );
    check(
        "existing displays keep their positions",
        before.iter().all(|d| after.contains(d)),
        format!("before {before:?}, after {after:?}"),
    );
}

fn test() -> Result<()> {
    let control = Control::connect()?;
    // A run that stopped halfway may have left the e2e instance on left.
    set_side(&control, "right")?;
    let before = online()?;
    let users: Vec<Shown> = before
        .iter()
        .copied()
        .filter(|d| d.role == DisplayRole::User)
        .collect();
    let left = users.iter().map(|d| d.x).fold(f64::MAX, f64::min);
    let right = users.iter().map(Shown::max_x).fold(f64::MIN, f64::max);
    // The top of the leftmost and of the rightmost user display, the
    // topmost one's when several end there.
    let top_at = |edge: &dyn Fn(&Shown) -> bool| {
        users
            .iter()
            .filter(|d| edge(d))
            .map(|d| d.y)
            .fold(f64::MAX, f64::min)
    };
    let top_left = top_at(&|d| d.x == left);
    let top_right = top_at(&|d| d.max_x() == right);

    let side = set_side(&control, "left")?;
    check("Settings' side is left", side == "left", &side);

    let a = Control::connect()?;
    let first = create(&a, "a")?;
    sleep_ms(1500);
    let after = online()?;
    let one = after
        .iter()
        .find(|d| d.id == first)
        .copied()
        .context("first display")?;
    check(
        "the display is left of the user's displays, no lower than the leftmost's top",
        one.max_x() <= left && one.max_y() <= top_left,
        format!("{one:?}, user's displays span x {left}..{right}, leftmost top {top_left}"),
    );
    check_left_corner(&before, &after, one, left, top_left);
    check(
        "it shares no edge with a user display",
        users.iter().all(|u| !shares_edge(&one, u)),
        format!("{one:?} {users:?}"),
    );
    let widest = after.iter().map(Shown::max_x).fold(f64::MIN, f64::max);
    check(
        "it doesn't hold the right outer edge",
        one.max_x() < widest,
        format!("{one:?}, rightmost edge {widest}"),
    );
    // The default instance's displays park by its own setting.
    let others_right: Vec<&Shown> = after
        .iter()
        .filter(|d| d.role == DisplayRole::Agent && d.id != first && d.max_x() == widest)
        .collect();
    if !others_right.is_empty() {
        e2e_println!("  note: another instance's display holds the right edge: {others_right:?}");
    }

    let side = set_side(&control, "right")?;
    check("Settings' side is right again", side == "right", &side);
    sleep_ms(1500);
    let still = online()?.into_iter().find(|d| d.id == first);
    check(
        "the display in use stays where it is",
        still == Some(one),
        format!("{still:?}, was {one:?}"),
    );

    a.call(
        "endDisplay",
        json!({ "sessionKey": "a", "displayId": first }),
    )?;
    // Ended, it is released or kept as a spare; a spare crosses over.
    let mut ended = None;
    for _ in 0..40 {
        sleep_ms(250);
        ended = online()?.into_iter().find(|d| d.id == first);
        if ended.is_none_or(|d| d.x >= right) {
            break;
        }
    }
    check(
        "once it ends it is gone or parked right of the user's displays",
        ended.is_none_or(|d| d.x >= right && d.max_y() <= top_right),
        format!("{ended:?}, user's displays end at x {right}, rightmost top {top_right}"),
    );
    if let Some(d) = ended {
        check(
            "the spare shares no edge with a user display",
            users.iter().all(|u| !shares_edge(&d, u)),
            format!("{d:?} {users:?}"),
        );
    }

    let b = Control::connect()?;
    let second = create(&b, "b")?;
    sleep_ms(1500);
    let two = online()?
        .into_iter()
        .find(|d| d.id == second)
        .context("second display")?;
    check(
        "the next display parks right of the user's displays",
        two.x >= right && two.max_y() <= top_right,
        format!("{two:?}, user's displays end at x {right}, rightmost top {top_right}"),
    );
    check(
        "it shares no edge with a user display",
        users.iter().all(|u| !shares_edge(&two, u)),
        format!("{two:?} {users:?}"),
    );
    e2e_println!(
        "  second display {} the first",
        if second == first { "reused" } else { "is not" }
    );
    b.call(
        "endDisplay",
        json!({ "sessionKey": "b", "displayId": second }),
    )?;
    Ok(())
}
