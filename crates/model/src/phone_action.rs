//! A phone action, parsed once from the request an agent or the Viewer
//! builds, so each phone route only encodes it for its own wire protocol.
//!
//! The request keeps every parameter optional. [`PhoneAction::parse`] is the
//! one place that says which parameter an action needs. Durations and scroll
//! amounts stay optional: each route has its own defaults and clamps.

use crate::phone::{PhoneKey, ScrollDirection};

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

/// The request shape agent tools and the Viewer fill in.
#[derive(Clone, Debug)]
pub struct ActionRequest {
    pub kind: ActionKind,
    pub coordinate: Option<Point>,
    pub start_coordinate: Option<Point>,
    pub duration_ms: Option<u64>,
    pub scroll_direction: Option<ScrollDirection>,
    pub scroll_amount: Option<u32>,
    pub text: Option<String>,
    pub key: Option<String>,
    pub app: Option<String>,
    pub url: Option<String>,
    pub screenshot: bool,
}

impl ActionRequest {
    /// A request of `kind` with no parameters and no screenshot.
    pub const fn new(kind: ActionKind) -> Self {
        Self {
            kind,
            coordinate: None,
            start_coordinate: None,
            duration_ms: None,
            scroll_direction: None,
            scroll_amount: None,
            text: None,
            key: None,
            app: None,
            url: None,
            screenshot: false,
        }
    }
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
    /// Check `req` for the parameters its kind needs. The error names the
    /// missing one.
    pub fn parse(req: &ActionRequest) -> Result<Self, String> {
        let at = |what: &str| {
            req.coordinate
                .ok_or_else(|| format!("coordinate is required for {what}"))
        };
        Ok(match req.kind {
            ActionKind::Tap => Self::Tap(at("tap")?),
            ActionKind::DoubleTap => Self::DoubleTap(at("double_tap")?),
            ActionKind::LongPress => Self::LongPress {
                at: at("long_press")?,
                duration_ms: req.duration_ms,
            },
            ActionKind::Swipe => Self::Swipe {
                from: req
                    .start_coordinate
                    .ok_or("start_coordinate is required for swipe")?,
                to: at("swipe")?,
                duration_ms: req.duration_ms,
            },
            ActionKind::Scroll => Self::Scroll(Scroll {
                at: req.coordinate,
                direction: req
                    .scroll_direction
                    .ok_or("scroll_direction is required for scroll")?,
                amount: req.scroll_amount,
            }),
            ActionKind::Type => Self::Type(req.text.clone().ok_or("text is required for type")?),
            ActionKind::Key => {
                let raw = req.key.as_deref().ok_or("key is required for key")?;
                Self::Key(
                    PhoneKey::parse(raw).ok_or_else(|| format!("unsupported phone key: {raw}"))?,
                )
            }
            ActionKind::LaunchApp => {
                Self::LaunchApp(req.app.clone().ok_or("app is required for launch_app")?)
            }
            ActionKind::OpenUrl => {
                Self::OpenUrl(req.url.clone().ok_or("url is required for open_url")?)
            }
            ActionKind::ListApps => Self::ListApps,
        })
    }

    /// The kind this action was parsed from.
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

    fn with(kind: ActionKind, fill: impl FnOnce(&mut ActionRequest)) -> ActionRequest {
        let mut req = ActionRequest::new(kind);
        fill(&mut req);
        req
    }

    #[test]
    fn complete_requests_parse_into_their_action() {
        let at = (540.0, 1200.0);
        let cases = [
            (
                with(ActionKind::Tap, |r| r.coordinate = Some(at)),
                PhoneAction::Tap(at),
            ),
            (
                with(ActionKind::DoubleTap, |r| r.coordinate = Some(at)),
                PhoneAction::DoubleTap(at),
            ),
            (
                with(ActionKind::LongPress, |r| {
                    r.coordinate = Some(at);
                    r.duration_ms = Some(900);
                }),
                PhoneAction::LongPress {
                    at,
                    duration_ms: Some(900),
                },
            ),
            (
                with(ActionKind::Swipe, |r| {
                    r.start_coordinate = Some((1.0, 2.0));
                    r.coordinate = Some(at);
                }),
                PhoneAction::Swipe {
                    from: (1.0, 2.0),
                    to: at,
                    duration_ms: None,
                },
            ),
            (
                with(ActionKind::Scroll, |r| {
                    r.scroll_direction = Some(ScrollDirection::Left);
                    r.scroll_amount = Some(2);
                }),
                PhoneAction::Scroll(Scroll {
                    at: None,
                    direction: ScrollDirection::Left,
                    amount: Some(2),
                }),
            ),
            (
                with(ActionKind::Type, |r| r.text = Some(String::new())),
                PhoneAction::Type(String::new()),
            ),
            (
                with(ActionKind::Key, |r| r.key = Some(" Return ".into())),
                PhoneAction::Key(PhoneKey::Enter),
            ),
            (
                with(ActionKind::LaunchApp, |r| r.app = Some("com.a".into())),
                PhoneAction::LaunchApp("com.a".into()),
            ),
            (
                with(ActionKind::OpenUrl, |r| {
                    r.url = Some("https://a".into());
                    r.app = Some("ignored".into());
                }),
                PhoneAction::OpenUrl("https://a".into()),
            ),
            (
                ActionRequest::new(ActionKind::ListApps),
                PhoneAction::ListApps,
            ),
        ];
        for (req, want) in cases {
            let got = PhoneAction::parse(&req).expect("complete request parses");
            assert_eq!(got.kind(), req.kind);
            assert_eq!(got, want);
        }
    }

    #[test]
    fn a_missing_parameter_is_named() {
        let cases = [
            (
                ActionRequest::new(ActionKind::Tap),
                "coordinate is required for tap",
            ),
            (
                ActionRequest::new(ActionKind::DoubleTap),
                "coordinate is required for double_tap",
            ),
            (
                ActionRequest::new(ActionKind::LongPress),
                "coordinate is required for long_press",
            ),
            (
                with(ActionKind::Swipe, |r| r.coordinate = Some((1.0, 1.0))),
                "start_coordinate is required for swipe",
            ),
            (
                with(ActionKind::Swipe, |r| r.start_coordinate = Some((1.0, 1.0))),
                "coordinate is required for swipe",
            ),
            (
                with(ActionKind::Scroll, |r| r.scroll_amount = Some(3)),
                "scroll_direction is required for scroll",
            ),
            (
                ActionRequest::new(ActionKind::Type),
                "text is required for type",
            ),
            (
                ActionRequest::new(ActionKind::Key),
                "key is required for key",
            ),
            (
                with(ActionKind::Key, |r| r.key = Some("no_such_key".into())),
                "unsupported phone key: no_such_key",
            ),
            (
                ActionRequest::new(ActionKind::LaunchApp),
                "app is required for launch_app",
            ),
            (
                ActionRequest::new(ActionKind::OpenUrl),
                "url is required for open_url",
            ),
        ];
        for (req, why) in cases {
            assert_eq!(PhoneAction::parse(&req), Err(why.to_string()));
        }
    }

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
