#[derive(Clone, Copy, PartialEq, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }
    pub fn max_x(&self) -> f64 {
        self.x + self.width
    }
    pub fn max_y(&self) -> f64 {
        self.y + self.height
    }
    /// Whether every value is finite and the size positive.
    pub fn has_finite_area(&self) -> bool {
        [self.x, self.y, self.width, self.height]
            .iter()
            .all(|v| v.is_finite())
            && self.width > 0.0
            && self.height > 0.0
    }
    pub fn mid(&self) -> (f64, f64) {
        (self.x + self.width / 2.0, self.y + self.height / 2.0)
    }
    pub fn contains(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.max_x() && y >= self.y && y < self.max_y()
    }
    pub fn intersects(&self, other: &Self) -> bool {
        self.x < other.max_x()
            && other.x < self.max_x()
            && self.y < other.max_y()
            && other.y < self.max_y()
    }
    /// The part both share, None when they share no area.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Option<Self> {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        self.intersects(other).then(|| {
            Self::new(
                x,
                y,
                self.max_x().min(other.max_x()) - x,
                self.max_y().min(other.max_y()) - y,
            )
        })
    }
    #[must_use]
    pub fn offset(&self, dx: f64, dy: f64) -> Self {
        Self::new(self.x + dx, self.y + dy, self.width, self.height)
    }
    #[must_use]
    pub fn inset(&self, dx: f64, dy: f64) -> Self {
        Self::new(
            self.x + dx,
            self.y + dy,
            self.width - 2.0 * dx,
            self.height - 2.0 * dy,
        )
    }
    /// The nearest frame inside `area`: shifted back over the edges it
    /// crosses, and shrunk only where it is larger than `area`.
    #[must_use]
    pub fn kept_inside(&self, area: &Self) -> Self {
        let width = self.width.min(area.width);
        let height = self.height.min(area.height);
        Self::new(
            self.x.min(area.max_x() - width).max(area.x),
            self.y.min(area.max_y() - height).max(area.y),
            width,
            height,
        )
    }
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let x = self.x.min(other.x);
        let y = self.y.min(other.y);
        Self::new(
            x,
            y,
            self.max_x().max(other.max_x()) - x,
            self.max_y().max(other.max_y()) - y,
        )
    }
}

/// A window frame `place_window` asked for, in screenshot pixels from the
/// display's top-left corner. A part left out keeps the window's own.
#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub struct FrameRequest {
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub width: Option<f64>,
    pub height: Option<f64>,
}

impl FrameRequest {
    pub fn is_empty(&self) -> bool {
        self.x.is_none() && self.y.is_none() && self.width.is_none() && self.height.is_none()
    }

    /// The global frame in points for a window now at `current`, on a
    /// display at `area`, both global points; `scale` is screenshot pixels
    /// per point. The frame stays inside the display: past an edge, part of
    /// the window would show on the user's screen.
    pub fn resolve(&self, current: Rect, area: Rect, scale: f64) -> Rect {
        self.resolve_with_top_inset(current, area, scale, 0.0)
    }

    /// Resolve against the display's usable area while keeping screenshot
    /// coordinates relative to the full display, including its reserved top.
    pub fn resolve_with_top_inset(
        &self,
        current: Rect,
        area: Rect,
        scale: f64,
        reserved_top: f64,
    ) -> Rect {
        let points = |px: Option<f64>| px.map(|v| v / scale);
        let usable = usable_area(area, reserved_top);
        Rect::new(
            points(self.x).map_or(current.x, |x| area.x + x),
            points(self.y).map_or(current.y, |y| area.y + y),
            points(self.width).unwrap_or(current.width),
            points(self.height).unwrap_or(current.height),
        )
        .kept_inside(&usable)
    }
}

/// Where a display's windows may sit: all of it but the strip at the top
/// that holds the user's menu bar. A window's top edge under the strip
/// can't be clicked: a click there reaches the user's front app.
pub fn usable_area(area: Rect, reserved_top: f64) -> Rect {
    let top = reserved_top.clamp(0.0, area.height);
    Rect::new(area.x, area.y + top, area.width, area.height - top)
}

/// A global frame in points as screenshot pixels from the top-left corner
/// of the display at `area`: the space `list_windows` reports.
pub fn frame_in_shot(frame: Rect, area: Rect, scale: f64) -> Rect {
    let px = |v: f64| (v * scale).round();
    Rect::new(
        px(frame.x - area.x),
        px(frame.y - area.y),
        px(frame.width),
        px(frame.height),
    )
}

/// Screenshot pixels per display point: 1 within the image budget, less for
/// a larger display, so the agent's coordinates and its image agree.
pub fn shot_scale((width, height): (f64, f64)) -> f64 {
    const LONG_EDGE: f64 = 1568.0;
    const PIXELS: f64 = 1_150_000.0;
    (LONG_EDGE / width.max(height))
        .min((PIXELS / (width * height)).sqrt())
        .min(1.0)
}

/// Where an element is, and the part of it that shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Placed {
    whole: Rect,
    shown: Option<Rect>,
}

/// A [`Placed`] element's two frames for an agent, each as a center and size
/// in screenshot pixels.
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
pub struct PlacedInShot {
    pub at: [f64; 4],
    pub shown: [f64; 4],
}

impl Placed {
    pub const NOWHERE: &str = "the app gives the element no place; use at";
    pub const HIDDEN: &str =
        "the element is scrolled out of view. Scroll to it first, then use its number again";

    pub fn new(whole: Rect) -> Option<Self> {
        whole.has_finite_area().then_some(Self {
            whole,
            shown: Some(whole),
        })
    }

    /// Fewer points than this may be rounded away on the way to the app, and
    /// the element next to it would get the input.
    const ENOUGH: f64 = 4.0;

    /// Keep only what `frame`, such as a list around the element, shows. One
    /// without an area says nothing.
    #[must_use]
    pub fn inside(self, frame: Rect) -> Self {
        if !frame.has_finite_area() {
            return self;
        }
        let whole = self.whole;
        let enough = |shown: &Rect| {
            shown.width >= whole.width.min(Self::ENOUGH)
                && shown.height >= whole.height.min(Self::ENOUGH)
        };
        let shown = self.shown.and_then(|shown| shown.intersection(&frame));
        let shown = shown.filter(enough);
        Self { shown, ..self }
    }

    pub fn shown(&self) -> Option<Rect> {
        self.shown
    }

    /// None when nothing of it shows on the display at `area`.
    pub fn in_shot(&self, area: Rect, scale: f64) -> Option<PlacedInShot> {
        let pixels = |f: Rect| {
            let (x, y) = f.mid();
            [x - area.x, y - area.y, f.width, f.height].map(|n| n * scale)
        };
        let shown = self.inside(area).shown?;
        Some(PlacedInShot {
            at: pixels(self.whole),
            shown: pixels(shown),
        })
    }
}
