use super::*;
use crate::model::Rect;

mod detection_and_guard;
mod stored_arrangements;

fn screen(id: u32, role: Role, x: f64, y: f64, w: f64, h: f64) -> Screen {
    Screen {
        id,
        rect: Rect::new(x, y, w, h),
        role,
    }
}
const OURS: Role = Role::Ours { order: 0 };

/// The built-in display at its real mode, 1728x1117 points (#220).
fn built_in() -> Screen {
    screen(1, Role::User, 0., 0., 1728., 1117.)
}

/// `x,y` and `WxH` of a log field like `at=0,0` or `0,0 1280x800`.
fn rect(at: &str, size: &str) -> Rect {
    let (x, y) = at.split_once(',').unwrap();
    let (w, h) = size.split_once('x').unwrap();
    Rect::new(
        x.parse().unwrap(),
        y.parse().unwrap(),
        w.parse().unwrap(),
        h.parse().unwrap(),
    )
}

fn field<'a>(line: &'a str, name: &str) -> &'a str {
    line.split(' ')
        .find_map(|w| w.strip_prefix(name))
        .unwrap_or_else(|| panic!("{name} in {line}"))
}

/// A `created` line: the display and where macOS put it.
fn created(line: &str) -> Screen {
    Screen {
        id: field(line, "display=").parse().unwrap(),
        rect: rect(field(line, "at="), field(line, "size=")),
        role: OURS,
    }
}

const SESSION: &str = "5E5510N";

fn now(units: &[u32], secs: u64) -> Now<'static> {
    Now {
        next_unit: next_unit(units),
        online: units.len(),
        session: SESSION,
        secs,
        wall: secs,
    }
}

/// Seconds into the day of a log line's time, `2026-11-18 09:58:16.787`.
fn secs_of(line: &str) -> u64 {
    let hms: Vec<u64> = line[11..19]
        .split(':')
        .map(|n| n.parse().unwrap())
        .collect();
    hms[0] * 3600 + hms[1] * 60 + hms[2]
}
