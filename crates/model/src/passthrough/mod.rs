//! Viewer Passthrough (ADR 0029): while the user's pointer is over the
//! Viewer's picture of a display they may operate, the real pointer is on
//! that Agent Display at the matching point, and their input is native HID.
//! A display the user already operates takes the pointer on hover; a live
//! agent display takes it only at the user's first press or scroll, which
//! starts the Takeover, so an agent at work never sees the user's pointer.
//!
//! One state holds it. `drawn`, the cursor the Viewer draws, is the only
//! source of position: every display point is mapped from it, and every
//! leave warps the system cursor back to it. Each step returns its effects
//! as data, so the macOS side only interprets them.
//!
//! All points and rectangles are in global screen points with the origin
//! at the top left of the main display and y growing down, the space of
//! event locations and cursor warps. `picture` is where the Viewer shows
//! the display on the user's screen; `display` is the Agent Display's
//! bounds.

use crate::model::{DisplayId, Rect};
#[cfg(not(test))]
use crate::prelude::*;

mod report;
mod viewer;
pub use report::{Activity, REPORT_EVERY, Reporter};
pub use viewer::{Blocker, Picture, Viewer};

/// A point in global screen points.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Point {
    pub x: f64,
    pub y: f64,
}

impl Point {
    pub const fn new(x: f64, y: f64) -> Self {
        Self { x, y }
    }
}

/// Where the picture sits on the user's screen and where the display it
/// shows sits, read at the time of each step: the Viewer may move or
/// resize while Passthrough is on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Geometry {
    pub picture: Rect,
    pub display: Rect,
}

impl Geometry {
    /// The Viewer draws its own menu strip. Trim both rectangles by the
    /// same fraction so the remaining display points keep their mapping.
    #[must_use]
    pub fn below_menu(self, menu_height: f64) -> Self {
        if self.display.height <= 0.0 || menu_height <= 0.0 {
            return self;
        }
        let cut = menu_height.min(self.display.height);
        let trim = |r: Rect, top: f64| Rect::new(r.x, r.y + top, r.width, r.height - top);
        Self {
            picture: trim(
                self.picture,
                self.picture.height * cut / self.display.height,
            ),
            display: trim(self.display, cut),
        }
    }
}

/// How far inside the display's bounds a display point stays, so the
/// pointer never lands on another display's edge.
pub const DISPLAY_INSET: f64 = 1.0;

/// How far outside the picture a leave puts the system cursor, so the
/// next move doesn't enter again at once.
pub const EXIT_OUTSET: f64 = 1.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum State {
    Off,
    On { display: DisplayId, drawn: Point },
}

/// The display under the picture, as far as Passthrough cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holder {
    /// An Agent Session uses it and the user has not taken it over.
    /// Hover leaves the pointer on the user's screen; the first press or
    /// scroll enters and starts the Takeover.
    Live,
    /// The user has taken it over.
    Takeover,
    /// The user made it from Peek; no Agent Session has it.
    Manual,
    /// A Review Display.
    Review,
    /// The user may not operate it now: a sheet covers the picture, or
    /// the display is ending.
    Blocked,
}

impl Holder {
    fn accepts(self, input: Option<Input>) -> bool {
        self.operable() && (self != Self::Live || input.is_some())
    }

    pub fn operable(self) -> bool {
        !matches!(self, Self::Blocked)
    }

    /// The holder of a display as Core keeps it: a Review Display once
    /// `ended`, Manual with no Agent Session `owned` it, Takeover while
    /// the user has it, else Live. Blocked comes from the Viewer, which
    /// knows of the sheet.
    pub fn of(ended: bool, owned: bool, takeover: bool) -> Self {
        if ended {
            Self::Review
        } else if !owned {
            Self::Manual
        } else if takeover {
            Self::Takeover
        } else {
            Self::Live
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Conditions {
    pub display: DisplayId,
    pub holder: Holder,
    pub seen: Seen,
}

/// Independent facts sampled by either the tap or the watch.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts of the moment"
)]
pub struct Seen {
    pub held: bool,
    pub grant: bool,
    pub borrow: bool,
    pub locked: bool,
}

impl Seen {
    pub fn interruption(self) -> Option<Leave> {
        if self.grant {
            Some(Leave::InputGrant)
        } else if self.borrow {
            Some(Leave::KeyboardBorrow)
        } else if self.locked {
            Some(Leave::ScreenLocked)
        } else {
            None
        }
    }
}

/// The user's input that enters a live display: a press or a scroll on
/// its picture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Input {
    Press,
    Scroll,
}

/// Why the pointer stayed the user's on their own screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    AlreadyOn,
    NotOnPicture,
    NotOperable,
    /// Hover over a live agent display: only a press or a scroll enters.
    LiveAwaitsInput,
    InputGrant,
    KeyboardBorrow,
    ButtonHeld,
    ScreenLocked,
    /// The picture or the display has no area, so no point maps.
    EmptyGeometry,
}

/// Why Passthrough ends. Every reason takes the same exit path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    /// `drawn` left the picture with no button held.
    Exited,
    DisplayEnded,
    /// The display under the picture became Blocked.
    NotOperable,
    ViewerCollapsed,
    /// The Viewer switched to another display.
    ViewerSwitched,
    /// The Takeover ended (ADR 0027): the display is live again, and the
    /// user's pointer stays off a display an agent works on.
    TakeoverEnded,
    InputGrant,
    KeyboardBorrow,
    ScreenLocked,
    /// Button releases may have passed unseen while the HID tap was off.
    TapDisabled,
    /// macOS refused the entry's association or warp: the entry is undone
    /// and the event goes on as if Passthrough had never come on.
    EntryFailed,
}

/// One instruction for the macOS side, applied in the order given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    /// `CGAssociateMouseAndMouseCursorPosition(false)`: HID motion moves
    /// no cursor by itself; the event tap moves it.
    Disassociate,
    HideSystemCursor,
    /// The Takeover of a live display starts when a press or scroll
    /// enters, once the pointer is there and just before the input goes.
    StartTakeover(DisplayId),
    /// The location the tapped motion event carries on: to the app on the
    /// display, or, on the move that exits, to the user's screen.
    SetEventLocation(Point),
    /// Warp the hidden system cursor.
    WarpTo(Point),
    /// The Viewer draws the system cursor image at this point.
    DrawCursor(Point),
    /// The Viewer stops drawing its cursor.
    ClearDrawnCursor,
    /// Post the press or scroll that entered at this display point, at the
    /// HID level as the user's own input. The event tap swallows the
    /// original on the user's screen, so the input arrives once. Always
    /// after the warp, and after `StartTakeover` on a live display: the
    /// agent's input stops before the user's arrives.
    Deliver(Input, Point),
    Reassociate,
    ShowSystemCursor,
}

/// Whether `p` is on the picture. Its edges count, so a drag clamped to
/// them stays on. A picture with no area has no point on it.
pub fn on_picture(p: Point, picture: Rect) -> bool {
    has_area(picture)
        && p.x >= picture.x
        && p.x <= picture.max_x()
        && p.y >= picture.y
        && p.y <= picture.max_y()
}

fn has_area(r: Rect) -> bool {
    r.width > 0.0 && r.height > 0.0
}

/// The display point for `drawn`: the picture-to-display ratio on each
/// axis, clamped `DISPLAY_INSET` inside the display. Callers check
/// `on_picture` first, so the picture has area.
pub fn map(drawn: Point, g: &Geometry) -> Point {
    let rx = g.display.width / g.picture.width;
    let ry = g.display.height / g.picture.height;
    let x = g.display.x + (drawn.x - g.picture.x) * rx;
    let y = g.display.y + (drawn.y - g.picture.y) * ry;
    clamp_into(Point::new(x, y), g.display, DISPLAY_INSET)
}

/// Where an exit puts the system cursor: on each axis `drawn` crossed,
/// exactly `EXIT_OUTSET` outside the edge, however far or little a move
/// carried it past; on an axis it did not cross, where it is. So the
/// cursor lands at least `EXIT_OUTSET` off the picture. Forced ends don't
/// use it: they leave `drawn` where it is.
pub fn warp_back(drawn: Point, picture: Rect) -> Point {
    if !has_area(picture) {
        return drawn;
    }
    let out = |v: f64, lo: f64, hi: f64| {
        if v < lo {
            lo - EXIT_OUTSET
        } else if v > hi {
            hi + EXIT_OUTSET
        } else {
            v
        }
    };
    Point::new(
        out(drawn.x, picture.x, picture.max_x()),
        out(drawn.y, picture.y, picture.max_y()),
    )
}

/// `p` clamped into `r` shrunk by `inset` on every side (grown, for a
/// negative inset). A side too short for the inset clamps to its middle.
fn clamp_into(p: Point, r: Rect, inset: f64) -> Point {
    let clamp = |v: f64, lo: f64, hi: f64| {
        if hi < lo {
            f64::midpoint(lo, hi)
        } else {
            v.clamp(lo, hi)
        }
    };
    Point::new(
        clamp(p.x, r.x + inset, r.max_x() - inset),
        clamp(p.y, r.y + inset, r.max_y() - inset),
    )
}

impl State {
    pub fn is_on(&self) -> bool {
        matches!(self, Self::On { .. })
    }

    /// The display Passthrough is on, for the cursor guard to skip.
    pub fn display(&self) -> Option<DisplayId> {
        match self {
            Self::On { display, .. } => Some(*display),
            Self::Off => None,
        }
    }

    /// The pointer at `pointer` moved onto the picture. A live agent
    /// display refuses: hover is not input, and the user's pointer stays
    /// off a display an agent works on.
    pub fn enter(
        &mut self,
        pointer: Point,
        g: &Geometry,
        c: &Conditions,
    ) -> Result<Vec<Effect>, Refusal> {
        self.admit(pointer, g, c)?;
        if c.holder == Holder::Live {
            return Err(Refusal::LiveAwaitsInput);
        }
        let at = map(pointer, g);
        let mut effects = self.turn_on(pointer, c);
        effects.push(Effect::SetEventLocation(at));
        effects.push(Effect::WarpTo(at));
        Ok(effects)
    }

    /// The user pressed or scrolled at `pointer` on the picture while
    /// Passthrough was off: on a live display, after hover refused. It
    /// enters, starts the Takeover of a live display, and delivers the
    /// input at the display point. The tap swallows the original event,
    /// so `Deliver` is its only copy and no event location is set.
    /// `c.seen.held` is whether a button was down before this press.
    pub fn input(
        &mut self,
        input: Input,
        pointer: Point,
        g: &Geometry,
        c: &Conditions,
    ) -> Result<Vec<Effect>, Refusal> {
        self.admit(pointer, g, c)?;
        let at = map(pointer, g);
        let mut effects = self.turn_on(pointer, c);
        effects.push(Effect::WarpTo(at));
        if c.holder == Holder::Live {
            effects.push(Effect::StartTakeover(c.display));
        }
        effects.push(Effect::Deliver(input, at));
        Ok(effects)
    }

    fn admit(&self, pointer: Point, g: &Geometry, c: &Conditions) -> Result<(), Refusal> {
        if self.is_on() {
            return Err(Refusal::AlreadyOn);
        }
        if !has_area(g.picture) || !has_area(g.display) {
            return Err(Refusal::EmptyGeometry);
        }
        if !on_picture(pointer, g.picture) {
            return Err(Refusal::NotOnPicture);
        }
        if !c.holder.operable() {
            return Err(Refusal::NotOperable);
        }
        if c.seen.grant {
            return Err(Refusal::InputGrant);
        }
        if c.seen.borrow {
            return Err(Refusal::KeyboardBorrow);
        }
        if c.seen.held {
            return Err(Refusal::ButtonHeld);
        }
        if c.seen.locked {
            return Err(Refusal::ScreenLocked);
        }
        Ok(())
    }

    /// The start both entries share. The caller adds the warp to the
    /// display point: the system cursor hides before it warps away.
    fn turn_on(&mut self, pointer: Point, c: &Conditions) -> Vec<Effect> {
        *self = Self::On {
            display: c.display,
            drawn: pointer,
        };
        // The drawn cursor appears where the system cursor is before that
        // hides.
        vec![
            Effect::Disassociate,
            Effect::DrawCursor(pointer),
            Effect::HideSystemCursor,
        ]
    }

    /// A mouse event moved the pointer by `delta`, the event's own delta,
    /// which already carries the user's speed and acceleration.
    /// `button_held` is whether any button is down after the event. With
    /// a button held `drawn` stays on the picture; without one, leaving
    /// the picture ends Passthrough. Off, it does nothing.
    pub fn motion(&mut self, delta: Point, button_held: bool, g: &Geometry) -> Vec<Effect> {
        let Self::On { drawn, .. } = self else {
            return Vec::new();
        };
        let mut next = Point::new(drawn.x + delta.x, drawn.y + delta.y);
        // The picture or display lost its area under the pointer: a forced
        // end where the cursor is, never a jump to an empty rect's corner.
        if !has_area(g.picture) || !has_area(g.display) {
            *drawn = next;
            let why = if has_area(g.display) {
                Leave::ViewerCollapsed
            } else {
                Leave::DisplayEnded
            };
            let mut effects = vec![Effect::SetEventLocation(next)];
            effects.extend(self.end(why, g));
            return effects;
        }
        if button_held {
            next = clamp_into(next, g.picture, 0.0);
        }
        *drawn = next;
        if on_picture(next, g.picture) {
            follow(next, g).to_vec()
        } else {
            // The tapped move carries on to the user's screen where the
            // cursor comes back, not to the display at a stale point.
            let back = warp_back(next, g.picture);
            let mut effects = vec![Effect::SetEventLocation(back)];
            effects.extend(self.end(Leave::Exited, g));
            effects
        }
    }

    /// A button came up. A drag clamped to the picture's edge stays on
    /// until the next move carries `drawn` off it. The macOS side ends
    /// Passthrough (a forced end) when the Viewer moves or shrinks during
    /// a drag, before a release could land off the picture.
    pub fn release(&mut self, g: &Geometry) -> Vec<Effect> {
        self.motion(Point::default(), false, g)
    }

    /// The one exit path: an exit and every forced end. An exit lands just
    /// outside the edge it crossed; a forced end warps to `drawn` as it
    /// is, since the picture may have collapsed or moved under it. Off, it
    /// does nothing.
    pub fn end(&mut self, why: Leave, g: &Geometry) -> Vec<Effect> {
        let Self::On { drawn, .. } = *self else {
            return Vec::new();
        };
        *self = Self::Off;
        let back = match why {
            Leave::Exited => warp_back(drawn, g.picture),
            _ => drawn,
        };
        // The system cursor shows only once it is back, and the drawn one
        // goes only after it shows.
        vec![
            Effect::WarpTo(back),
            Effect::Reassociate,
            Effect::ShowSystemCursor,
            Effect::ClearDrawnCursor,
        ]
    }
}

fn follow(drawn: Point, g: &Geometry) -> [Effect; 3] {
    let at = map(drawn, g);
    [
        Effect::SetEventLocation(at),
        Effect::WarpTo(at),
        Effect::DrawCursor(drawn),
    ]
}

#[cfg(test)]
mod tests;
