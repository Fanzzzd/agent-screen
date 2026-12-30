//! A click with the user's real pointer (ADR 0013, "Clicks"). Some apps
//! take a click sent in the background only partway: `WeCom` selects a
//! sidebar row and never opens the conversation (issue #134). Agent Screen
//! can't tell that a click had no effect; the agent sees it in a
//! screenshot and asks again with `real_input: true`. That click goes
//! through the Input Queue like a drag, and only once the user allows it.

use crate::model::{Rect, WindowTarget};
#[cfg(not(test))]
use crate::prelude::*;
use core::time::Duration;

/// The host under the pointer must still be the exact window the agent
/// aimed at. A second window of that app can be a transient search result.
pub fn check_host(expected: WindowTarget, live: WindowTarget) -> Result<(), &'static str> {
    if live == expected {
        Ok(())
    } else if live.pid == expected.pid {
        Err(
            "another window of the same app covered the click point. Close any pop-up or clear the search field, then take a screenshot and verify the target before retrying",
        )
    } else {
        Err("another app's window covered the click point")
    }
}

/// How long a loan holds each press, and waits after each release, in ms.
pub const HOLD_MS: u64 = 50;
pub const GAP_MS: u64 = 40;
// A triple click fits the shortest double-click interval: macOS's
// double-click speed setting goes down to about 0.15 s between presses.
const _: () = assert!(HOLD_MS + GAP_MS < 150);

/// How long a loan waits for its app to take `AXFrontmost` before it
/// activates the app, and how long it then waits for the activation.
pub const FRONT_WRITE_WAIT: Duration = Duration::from_millis(200);
pub const FRONT_ACTIVATE_WAIT: Duration = Duration::from_secs(1);

/// What a loan does while its app is not in front yet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ForwardStep {
    Wait,
    /// The app took the `AXFrontmost` write and stayed behind, as Dia does
    /// (issue #255): bring it through `NSRunningApplication`.
    Activate,
    GiveUp,
}

/// The loan's step `elapsed` after its `AXFrontmost` write, with the app still
/// behind; `activated` says whether it activated the app already.
pub fn forward_step(elapsed: Duration, activated: bool) -> ForwardStep {
    if !activated {
        if elapsed > FRONT_WRITE_WAIT {
            ForwardStep::Activate
        } else {
            ForwardStep::Wait
        }
    } else if elapsed > FRONT_WRITE_WAIT + FRONT_ACTIVATE_WAIT {
        ForwardStep::GiveUp
    } else {
        ForwardStep::Wait
    }
}

/// While `AeroSpace` runs: how long after a loan's AX writes it keeps
/// touching the claim file, and how long the window must then keep its
/// frame before anything is pressed.
pub const TOUCHING: Duration = Duration::from_millis(500);
const SETTLED: Duration = Duration::from_millis(300);
/// How long a loan waits for `AeroSpace` to settle before giving up.
const SETTLE_LIMIT: Duration = Duration::from_millis(1500);

pub struct ForwardChecks<'a> {
    pub aerospace: bool,
    pub loan_ok: &'a dyn Fn() -> Result<(), &'static str>,
    pub target_ok: &'a dyn Fn() -> Result<(), &'static str>,
    /// Whether the loan may still act, without blocking: asked after the
    /// checks above, which may block, right before anything is written.
    pub live: &'a dyn Fn() -> Result<(), &'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SettleStep {
    PutBack(Rect),
    Wait,
    Ready,
}

impl ForwardChecks<'_> {
    /// `AeroSpace` can move the window between `AXMain` and `AXFrontmost`.
    pub fn activation_ok(&self) -> Result<(), &'static str> {
        if self.aerospace {
            (self.loan_ok)()?;
        } else {
            (self.target_ok)()?;
        }
        (self.live)()
    }

    /// Defer `target_ok` during `AeroSpace`'s settle window so transient
    /// Space transitions or a move between `moved_from` and `target_ok`'s
    /// hit-test cannot abort before `PutBack`. `loan_ok` still runs on every
    /// tick and `target_ok` must pass before `Ready`.
    pub fn settle(
        &self,
        moved_from: impl Fn() -> Option<Rect>,
        since_activation: Duration,
        still: Duration,
    ) -> Result<SettleStep, &'static str> {
        let put_back = |frame| {
            if since_activation > SETTLE_LIMIT {
                Err("a window manager kept moving the window off the Agent Display")
            } else {
                (self.live)().map(|()| SettleStep::PutBack(frame))
            }
        };
        if !self.aerospace {
            (self.target_ok)()?;
            return Ok(SettleStep::Ready);
        }
        (self.loan_ok)()?;
        if let Some(frame) = moved_from() {
            return put_back(frame);
        }
        if since_activation < TOUCHING || still < SETTLED {
            return if since_activation > SETTLE_LIMIT {
                Err("a window manager kept moving the window off the Agent Display")
            } else {
                Ok(SettleStep::Wait)
            };
        }
        match (self.target_ok)() {
            Ok(()) => Ok(SettleStep::Ready),
            Err(why) => match moved_from() {
                Some(frame) => {
                    (self.loan_ok)()?;
                    put_back(frame)
                }
                None => Err(why),
            },
        }
    }
}

/// The `computer` actions that accept `real_input`: a complete drag, a
/// split press, which only asks, and complete clicks. The Input Queue
/// checks whether a right click can hold its menu (ADR 0028).
pub fn takes_real_input(action: &str) -> bool {
    matches!(action, "left_click_drag" | "left_mouse_down")
        || Click::of_action(action).is_some_and(|c| c.supported_on_agent_display(false))
}

/// Manual Allow restores the front without holding a context menu.
pub const NO_MENU_CLICK: &str = "A real right click on an Agent Display requires Auto or YOLO to open the grant. Ask and manual Allow (including for a Protected App) cannot keep the app in front for your next call, so the menu may close. Nothing was sent. Try act_on_element show_menu on a listed element or request_help.";

pub const UNSUPPORTED_CLICK: &str = "real_input supports left clicks and a single right click without Control. Nothing was sent. For a context menu, try act_on_element show_menu on a listed element.";

/// The region a real click compares, just before the loan clicks, with
/// what it showed when the agent asked: the element at the point, or its
/// row or cell, as accessibility frames it. Without a usable frame, a band
/// `LOOK_WIDTH` by `LOOK_SIDE` points around the point. Never the whole
/// window: a sidebar that reorders must not refuse a click in the message
/// pane beside it.
pub const LOOK_WIDTH: f64 = 300.0;
pub const LOOK_SIDE: f64 = 64.0;
/// An element taller than this, such as a whole pane, frames too much: the
/// band is compared instead.
pub const LOOK_MAX_HEIGHT: f64 = 200.0;
/// An element smaller than this either way frames too little to compare.
pub const LOOK_MIN_SIDE: f64 = 8.0;
/// A sample changed when one of its red, green and blue channels moved by
/// more than this, out of 255. Channels, not luma: system red and green
/// differ by only 26 luma levels.
pub const LOOK_LEVELS: u8 = 32;
/// The region looks different when more than this percentage of its
/// samples changed. The pixels only back up the accessibility check, and
/// a click the user allowed should not be refused for a new time stamp or
/// badge in the row: a blinking caret is well under 1 %, another chat's
/// avatar, name and preview well over.
pub const LOOK_PERCENT: usize = 10;

/// The agent's failure when the region changed: the reply tells it to look
/// again.
pub const CONTENT_CHANGED: &str =
    "what was under the point changed while the request waited for the user";

/// The region around `at`, global points, that the loan compares: the
/// accessibility frame `element` of what is at the point, when it holds the
/// point and isn't a whole pane, else the band, either cut to the window and
/// display. In the display's own whole points from its top-left corner.
pub fn look_region(at: (f64, f64), display: Rect, window: Rect, element: Option<Rect>) -> Rect {
    let left = window.x.max(display.x);
    let right = window.max_x().min(display.max_x());
    let top = window.y.max(display.y);
    let bottom = window.max_y().min(display.max_y());
    let cut = |r: Rect| {
        let (x0, x1) = (r.x.max(left), r.max_x().min(right));
        let (y0, y1) = (r.y.max(top), r.max_y().min(bottom));
        Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
    };
    let framed = element
        .filter(|e| e.contains(at) && e.height <= LOOK_MAX_HEIGHT)
        .map(cut)
        .filter(|r| r.width >= LOOK_MIN_SIDE && r.height >= LOOK_MIN_SIDE);
    let global = framed.unwrap_or_else(|| {
        // The band slides to stay inside the window rather than shrink.
        let slide = |center: f64, size: f64, lo: f64, hi: f64| {
            let size = size.min(hi - lo).max(0.0);
            ((center - size / 2.0).clamp(lo, (hi - size).max(lo)), size)
        };
        let (x, w) = slide(at.0, LOOK_WIDTH, left, right);
        let (y, h) = slide(at.1, LOOK_SIDE, top, bottom);
        Rect::new(x, y, w, h)
    });
    let (x0, x1) = (
        (global.x - display.x).ceil(),
        (global.max_x() - display.x).floor(),
    );
    let (y0, y1) = (
        (global.y - display.y).ceil(),
        (global.max_y() - display.y).floor(),
    );
    Rect::new(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}

/// How many of the region's samples, three bytes of red, green and blue
/// each, changed between `before` and `now`, and how many there are.
/// None for samples of another size, or none.
pub fn changed_samples(before: &[u8], now: &[u8]) -> Option<(usize, usize)> {
    if before.len() < 3 || before.len() != now.len() || !before.len().is_multiple_of(3) {
        return None;
    }
    let (before, _) = before.as_chunks::<3>();
    let (now, _) = now.as_chunks::<3>();
    let changed = before
        .iter()
        .zip(now)
        .filter(|(a, b)| a.iter().zip(*b).any(|(a, b)| a.abs_diff(*b) > LOOK_LEVELS))
        .count();
    Some((changed, before.len()))
}

/// Whether `now` shows what `before` showed, within `LOOK_LEVELS` and
/// `LOOK_PERCENT`. Samples of another size, or none, never match.
pub fn looks_same(before: &[u8], now: &[u8]) -> bool {
    changed_samples(before, now).is_some_and(|(changed, all)| changed * 100 <= all * LOOK_PERCENT)
}

/// What accessibility says is at the point: the hit element's role,
/// subrole, title and description, then the name of the list row, table
/// cell or link it sits in. Each is None when the app didn't answer for
/// it. In a native list the hit element is usually a static text or an
/// image whose text lives in its value, which isn't read: a preview label
/// changes with each new message. The row's name tells two rows with the
/// same avatar apart.
pub type Identity = [Option<String>; 5];
/// Where the row's name sits in an `Identity`.
pub const ITEM_NAME: usize = 4;

/// The identity, or None when the app answered for no attribute.
pub fn element_identity(parts: Identity) -> Option<Identity> {
    parts.iter().any(Option::is_some).then_some(parts)
}

/// A row's name, from its texts in depth-first pre-order: the first that
/// can name a row (`names_row`). The name usually comes first; a time
/// stamp, an unread count or a day before it is skipped, as it would
/// change while the request waits.
pub fn item_name(texts: &[String]) -> Option<&str> {
    texts.iter().map(|t| t.trim()).find(|t| names_row(t))
}

/// Whether a text can be a row's name: it has a letter, and isn't a time,
/// date, count or day. "项目组2024" and "张三2" can; "10:30 AM",
/// 下午3:05, "2m", 3分钟前, 2024/11/08, 11月8日 and 昨天 can't.
pub fn names_row(text: &str) -> bool {
    let text = text.trim();
    if !text.chars().any(char::is_alphabetic) || day_word(text) {
        return false;
    }
    if !text.chars().any(|c| c.is_ascii_digit()) {
        return true;
    }
    // What's left of a time or date once its numbers, separators and
    // units go is nothing, a unit letter or a day.
    let mut rest = text.to_lowercase();
    for unit in [
        "分钟前",
        "小时前",
        "天前",
        "秒前",
        "秒",
        "上午",
        "下午",
        "凌晨",
        "中午",
        "晚上",
        "早上",
        "ago",
        "mins",
        "min",
        "hrs",
        "hr",
        "secs",
        "sec",
        "am",
        "pm",
    ] {
        rest = rest.replace(unit, " ");
    }
    let rest: String = rest
        .chars()
        .filter(|c| !c.is_ascii_digit() && !c.is_whitespace() && !":/.-年月日号".contains(*c))
        .collect();
    !(rest.chars().all(|c| "smhd".contains(c)) || day_word(&rest))
}

/// A word a list shows for a day instead of a date: the whole text, so
/// 周天明 stays a name.
fn day_word(text: &str) -> bool {
    const WORDS: [&str; 27] = [
        "now",
        "just now",
        "today",
        "yesterday",
        "tomorrow",
        "monday",
        "tuesday",
        "wednesday",
        "thursday",
        "friday",
        "saturday",
        "sunday",
        "mon",
        "tue",
        "wed",
        "thu",
        "fri",
        "sat",
        "sun",
        "刚刚",
        "今天",
        "昨天",
        "前天",
        "明天",
        "上午",
        "下午",
        "晚上",
    ];
    let lower = text.trim().to_lowercase();
    if WORDS.contains(&lower.as_str()) {
        return true;
    }
    // 星期一, 周三, 礼拜天.
    let chars: Vec<char> = lower.chars().collect();
    let weekday = |c: char| "一二三四五六日天".contains(c);
    match chars.as_slice() {
        ['周', d] => weekday(*d),
        ['星', '期', d] | ['礼', '拜', d] => weekday(*d),
        _ => false,
    }
}

/// Whether the element at the point may still be the one the agent aimed
/// at. Accessibility is the main guard against a list that reordered, but
/// an app that times out says nothing: an unknown element on either side,
/// or an attribute only one read returned, leaves the pixels to decide.
/// Only an attribute both reads returned, with different values, refuses.
/// When both name the row, the hit element's title and description are
/// left out: a link spanning a web row has the whole row's text there,
/// unread count and time included.
pub fn same_element(before: Option<&Identity>, now: Option<&Identity>) -> bool {
    let (Some(before), Some(now)) = (before, now) else {
        return true;
    };
    let named = before[ITEM_NAME].is_some() && now[ITEM_NAME].is_some();
    before
        .iter()
        .zip(now)
        .enumerate()
        .filter(|&(i, _)| !(named && (i == 2 || i == 3)))
        .all(|(_, pair)| match pair {
            (Some(a), Some(b)) => a == b,
            _ => true,
        })
}

/// What the success reply says of the wait, in tenths of a second.
#[expect(
    clippy::cast_precision_loss,
    reason = "tenths of a second since the ask"
)]
pub fn waited_seconds(asked_ms: u64, now_ms: u64) -> f64 {
    (now_ms.saturating_sub(asked_ms) / 100) as f64 / 10.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Button {
    Left,
    Right,
    Middle,
}

impl Button {
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "middle" => Some(Self::Middle),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Middle => "middle",
        }
    }
}

/// What the approval card calls a click.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verb {
    Click,
    DoubleClick,
    TripleClick,
    RightClick,
    MiddleClick,
}

/// One event of a click, in the order it goes out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// The pointer goes to the point.
    Move,
    /// A press, with its click state: 1 for the first press, 2 for the
    /// second of a double click.
    Down(i64),
    /// The release of the press with the same click state.
    Up(i64),
}

/// One complete click: a button pressed and released `count` times.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Click {
    pub button: Button,
    pub count: u8,
}

impl Click {
    /// Control-left is another way to open a menu. Require an explicit
    /// single right click so the queue can apply the hold rule.
    pub fn supported_on_agent_display(self, control: bool) -> bool {
        !control
            && (self.button == Button::Left || (self.button == Button::Right && self.count == 1))
    }

    /// A click the queue can run: one to three presses of one button.
    pub fn new(button: Button, count: i64) -> Option<Self> {
        let count = u8::try_from(count).ok().filter(|c| (1..=3).contains(c))?;
        Some(Self { button, count })
    }

    /// The click a `computer` action makes.
    pub fn of_action(action: &str) -> Option<Self> {
        let (button, count) = match action {
            "left_click" => (Button::Left, 1),
            "right_click" => (Button::Right, 1),
            "middle_click" => (Button::Middle, 1),
            "double_click" => (Button::Left, 2),
            "triple_click" => (Button::Left, 3),
            _ => return None,
        };
        Self::new(button, count)
    }

    /// The pointer moves to the point first. Then each press is released
    /// before the next, and each pair carries the next click state, so the
    /// app reads a double click as one.
    pub fn events(self) -> Vec<Event> {
        let mut events = vec![Event::Move];
        for state in 1..=i64::from(self.count) {
            events.push(Event::Down(state));
            events.push(Event::Up(state));
        }
        events
    }

    pub fn verb(self) -> Verb {
        match (self.button, self.count) {
            (Button::Right, _) => Verb::RightClick,
            (Button::Middle, _) => Verb::MiddleClick,
            (Button::Left, 2) => Verb::DoubleClick,
            (Button::Left, 3) => Verb::TripleClick,
            (Button::Left, _) => Verb::Click,
        }
    }
}

/// The queue's token for a click: the same click on the same window, at
/// the same whole point with the same modifiers, finds its request again.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a rounded screen point fits i64"
)]
pub fn operation(window: u32, at: (f64, f64), click: Click, modifiers: i64) -> String {
    format!(
        "click:{window}:{},{}:{}:{}:{modifiers}",
        at.0.round() as i64,
        at.1.round() as i64,
        click.button.name(),
        click.count
    )
}

/// The operation token of a real click on a numbered element. It never
/// equals [`operation`]: a click at the same point is another request.
pub fn element_operation(display: u32, window: u32, element: u64, click: Click) -> String {
    format!(
        "element-click:{display}:{window}:{element}:{}:{}",
        click.button.name(),
        click.count
    )
}

/// A click goes only where the agent may click: inside its Agent Display
/// and inside the window it aimed at, both in global points.
pub fn contained(at: (f64, f64), display: Rect, window: Rect) -> bool {
    display.contains(at) && window.contains(at)
}

/// The point as the card shows it, in whole points from the display's
/// top-left corner.
#[expect(
    clippy::cast_possible_truncation,
    reason = "a rounded screen point fits i64"
)]
pub fn display_point(at: (f64, f64), display: Rect) -> (i64, i64) {
    (
        (at.0 - display.x).round() as i64,
        (at.1 - display.y).round() as i64,
    )
}

/// A window title short enough for the card's one line, or None for an
/// untitled window.
pub fn short_title(title: &str, max: usize) -> Option<String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
        return None;
    }
    if title.chars().count() <= max {
        return Some(title);
    }
    let cut: String = title.chars().take(max.saturating_sub(1)).collect();
    Some(format!("{}…", cut.trim_end()))
}

#[cfg(test)]
mod tests;
