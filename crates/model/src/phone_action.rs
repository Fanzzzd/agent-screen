//! Phone actions shared by the control socket, Viewer and device drivers.

use crate::phone::{PhoneKey, ScrollDirection};
#[cfg(not(test))]
use crate::prelude::*;

/// A point in phone screenshot pixels.
pub type Point = (f64, f64);

/// What a request asks for, before its parameters are checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    Tap,
    DoubleTap,
    LongPress,
    Swipe,
    Scroll,
    Type,
    Key,
    LaunchApp,
    OpenUrl,
    ListApps,
}

/// A scroll intent: a direction and an amount from `at` (the screen's middle
/// when `None`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scroll {
    pub at: Option<Point>,
    pub direction: ScrollDirection,
    pub amount: Option<u32>,
}

impl Scroll {
    /// The flick that performs this scroll on a `screen` of that size, with
    /// `default_amount` when the request named none.
    pub fn to_swipe(self, default_amount: u32, screen: (u32, u32)) -> (Point, Point, u64) {
        scroll_to_swipe(
            self.at,
            self.direction,
            self.amount.unwrap_or(default_amount),
            screen,
        )
    }
}

/// An action with every parameter it needs.
#[derive(Clone, Debug, PartialEq)]
pub enum PhoneAction {
    Tap(Point),
    DoubleTap(Point),
    LongPress {
        at: Point,
        duration_ms: Option<u64>,
    },
    Swipe {
        from: Point,
        to: Point,
        duration_ms: Option<u64>,
    },
    Scroll(Scroll),
    Type(String),
    Key(PhoneKey),
    LaunchApp(String),
    OpenUrl(String),
    ListApps,
}

impl PhoneAction {
    pub const fn pointer_target(&self) -> Option<Point> {
        match self {
            Self::Tap(point)
            | Self::DoubleTap(point)
            | Self::LongPress { at: point, .. }
            | Self::Swipe { to: point, .. } => Some(*point),
            Self::Scroll(_)
            | Self::Key(_)
            | Self::Type(_)
            | Self::LaunchApp(_)
            | Self::OpenUrl(_)
            | Self::ListApps => None,
        }
    }

    pub const fn kind(&self) -> ActionKind {
        match self {
            Self::Tap(_) => ActionKind::Tap,
            Self::DoubleTap(_) => ActionKind::DoubleTap,
            Self::LongPress { .. } => ActionKind::LongPress,
            Self::Swipe { .. } => ActionKind::Swipe,
            Self::Scroll(_) => ActionKind::Scroll,
            Self::Type(_) => ActionKind::Type,
            Self::Key(_) => ActionKind::Key,
            Self::LaunchApp(_) => ActionKind::LaunchApp,
            Self::OpenUrl(_) => ActionKind::OpenUrl,
            Self::ListApps => ActionKind::ListApps,
        }
    }
}

/// Translate a high-level scroll intent (`direction`, `amount` 1..=10) into a
/// crisp touch flick `((x1, y1), (x2, y2), duration_ms)` in screenshot pixels
/// (`80..=160 ms` so native iOS/Android scroll physics handles deceleration).
///
/// Scrolling *down* reveals lower content, so the finger moves *up* (`y2 < y1`).
pub fn scroll_to_swipe(
    origin: Option<Point>,
    direction: ScrollDirection,
    amount: u32,
    screen_size: (u32, u32),
) -> (Point, Point, u64) {
    let w = f64::from(screen_size.0.max(1));
    let h = f64::from(screen_size.1.max(1));
    let (cx, cy) = origin.unwrap_or((w * 0.5, h * 0.5));
    let clamped = amount.clamp(1, 10);
    let factor = f64::from(clamped) / 5.0; // 0.2 .. 2.0
    let span_y = (h * 0.25 * factor).clamp(h * 0.10, h * 0.72);
    let span_x = (w * 0.28 * factor).clamp(w * 0.12, w * 0.76);
    let mx = (w * 0.05).max(8.0);
    let my = (h * 0.08).max(16.0);
    let clamp_x = |x: f64| x.clamp(mx, (w - mx).max(mx));
    let clamp_y = |y: f64| y.clamp(my, (h - my).max(my));

    let ((x1, y1), (x2, y2)) = match direction {
        ScrollDirection::Down => (
            (clamp_x(cx), clamp_y(cy + span_y * 0.5)),
            (clamp_x(cx), clamp_y(cy - span_y * 0.5)),
        ),
        ScrollDirection::Up => (
            (clamp_x(cx), clamp_y(cy - span_y * 0.5)),
            (clamp_x(cx), clamp_y(cy + span_y * 0.5)),
        ),
        ScrollDirection::Right => (
            (clamp_x(cx + span_x * 0.5), clamp_y(cy)),
            (clamp_x(cx - span_x * 0.5), clamp_y(cy)),
        ),
        ScrollDirection::Left => (
            (clamp_x(cx - span_x * 0.5), clamp_y(cy)),
            (clamp_x(cx + span_x * 0.5), clamp_y(cy)),
        ),
    };
    let duration = (80 + u64::from(clamped - 1) * 9).clamp(80, 160);
    ((x1.round(), y1.round()), (x2.round(), y2.round()), duration)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scroll_moves_the_finger_against_the_content() {
        let screen = (1179, 2556);
        let ((dx1, dy1), (dx2, dy2), d_min) =
            scroll_to_swipe(None, ScrollDirection::Down, 1, screen);
        assert!((dx1 - dx2).abs() < f64::EPSILON);
        assert!(dy2 < dy1, "scroll down moves finger up");
        assert_eq!(d_min, 80);

        let ((ux1, uy1), (ux2, uy2), d_max) =
            scroll_to_swipe(None, ScrollDirection::Up, 99, screen);
        assert!((ux1 - ux2).abs() < f64::EPSILON);
        assert!(uy2 > uy1, "scroll up moves finger down");
        assert_eq!(d_max, 160);

        let ((rx1, ry1), (rx2, ry2), d_right) =
            scroll_to_swipe(None, ScrollDirection::Right, 3, screen);
        assert!((ry1 - ry2).abs() < f64::EPSILON);
        assert!(rx2 < rx1, "scroll right moves finger left");
        assert!((80..=160).contains(&d_right), "got {d_right}ms");

        let ((lx1, ly1), (lx2, ly2), d_left) =
            scroll_to_swipe(None, ScrollDirection::Left, 3, screen);
        assert!((ly1 - ly2).abs() < f64::EPSILON);
        assert!(lx2 > lx1, "scroll left moves finger right");
        assert!((80..=160).contains(&d_left), "got {d_left}ms");
    }

    #[test]
    fn scroll_to_swipe_uses_the_route_default_amount_only_when_unset() {
        let screen = (1080, 2400);
        let unset = Scroll {
            at: Some((540.0, 1200.0)),
            direction: ScrollDirection::Down,
            amount: None,
        };
        assert_eq!(
            unset.to_swipe(5, screen),
            scroll_to_swipe(unset.at, ScrollDirection::Down, 5, screen)
        );
        assert_eq!(
            unset.to_swipe(3, screen),
            scroll_to_swipe(unset.at, ScrollDirection::Down, 3, screen)
        );
        let set = Scroll {
            amount: Some(9),
            ..unset
        };
        assert_eq!(
            set.to_swipe(3, screen),
            scroll_to_swipe(set.at, ScrollDirection::Down, 9, screen)
        );
    }
}
