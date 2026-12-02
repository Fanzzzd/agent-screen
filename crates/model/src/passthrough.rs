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
    pub fn operable(self) -> bool {
        !matches!(self, Holder::Blocked)
    }
}

/// What the macOS side knows when the pointer moves onto the picture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Conditions {
    pub display: DisplayId,
    pub holder: Holder,
    pub input_grant: bool,
    pub keyboard_borrow: bool,
    pub button_held: bool,
    pub screen_locked: bool,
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
}

/// One instruction for the macOS side, applied in the order given.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Effect {
    /// `CGAssociateMouseAndMouseCursorPosition(false)`: HID motion moves
    /// no cursor by itself; the event tap moves it.
    Disassociate,
    HideSystemCursor,
    /// The Takeover of a live display starts when a press or scroll enters.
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
    /// original on the user's screen, so the input arrives once.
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
            (lo + hi) / 2.0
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
        matches!(self, State::On { .. })
    }

    /// The display Passthrough is on, for the cursor guard to skip.
    pub fn display(&self) -> Option<DisplayId> {
        match self {
            State::On { display, .. } => Some(*display),
            State::Off => None,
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
    /// `c.button_held` is whether a button was down before this press.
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
        if c.input_grant {
            return Err(Refusal::InputGrant);
        }
        if c.keyboard_borrow {
            return Err(Refusal::KeyboardBorrow);
        }
        if c.button_held {
            return Err(Refusal::ButtonHeld);
        }
        if c.screen_locked {
            return Err(Refusal::ScreenLocked);
        }
        Ok(())
    }

    /// The start both entries share. The caller adds the warp to the
    /// display point: the system cursor hides before it warps away.
    fn turn_on(&mut self, pointer: Point, c: &Conditions) -> Vec<Effect> {
        *self = State::On {
            display: c.display,
            drawn: pointer,
        };
        // The drawn cursor appears where the system cursor is before that
        // hides.
        let mut effects = vec![Effect::Disassociate];
        if c.holder == Holder::Live {
            effects.push(Effect::StartTakeover(c.display));
        }
        effects.extend([Effect::DrawCursor(pointer), Effect::HideSystemCursor]);
        effects
    }

    /// A mouse event moved the pointer by `delta`, the event's own delta,
    /// which already carries the user's speed and acceleration.
    /// `button_held` is whether any button is down after the event. With
    /// a button held `drawn` stays on the picture; without one, leaving
    /// the picture ends Passthrough. Off, it does nothing.
    pub fn motion(&mut self, delta: Point, button_held: bool, g: &Geometry) -> Vec<Effect> {
        let State::On { drawn, .. } = self else {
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
        let State::On { drawn, .. } = *self else {
            return Vec::new();
        };
        *self = State::Off;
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
mod tests {
    use super::*;

    const DISPLAY: Rect = Rect::new(3000.0, 0.0, 1600.0, 1000.0);

    /// The picture at `scale` of the display, at (100, 200) on the user's
    /// screen.
    fn geometry(scale: f64) -> Geometry {
        Geometry {
            picture: Rect::new(100.0, 200.0, 1600.0 * scale, 1000.0 * scale),
            display: DISPLAY,
        }
    }

    fn ok(holder: Holder) -> Conditions {
        Conditions {
            display: 7,
            holder,
            input_grant: false,
            keyboard_borrow: false,
            button_held: false,
            screen_locked: false,
        }
    }

    fn on_at(p: Point, g: &Geometry) -> State {
        let mut s = State::Off;
        s.enter(p, g, &ok(Holder::Takeover)).unwrap();
        s
    }

    fn drawn(s: &State) -> Point {
        match s {
            State::On { drawn, .. } => *drawn,
            State::Off => panic!("off"),
        }
    }

    fn warp(effects: &[Effect]) -> Point {
        effects
            .iter()
            .rev()
            .find_map(|e| match e {
                Effect::WarpTo(p) => Some(*p),
                _ => None,
            })
            .expect("a warp")
    }

    fn close(a: Point, b: Point) -> bool {
        (a.x - b.x).abs() < 1e-9 && (a.y - b.y).abs() < 1e-9
    }

    #[test]
    fn drawn_is_the_only_source_of_position() {
        let g = geometry(0.5);
        let mut s = on_at(Point::new(300.0, 400.0), &g);
        for d in [(3.0, -2.0), (-7.5, 4.25), (12.0, 0.0)] {
            let effects = s.motion(Point::new(d.0, d.1), false, &g);
            let at = map(drawn(&s), &g);
            assert_eq!(
                effects,
                vec![
                    Effect::SetEventLocation(at),
                    Effect::WarpTo(at),
                    Effect::DrawCursor(drawn(&s)),
                ]
            );
        }
        let last = drawn(&s);
        assert_eq!(warp(&s.end(Leave::ScreenLocked, &g)), last);
    }

    #[test]
    fn enters_only_when_every_condition_holds() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let refused = |c: Conditions, at: Point| {
            let mut s = State::Off;
            let r = s.enter(at, &g, &c).unwrap_err();
            assert_eq!(s, State::Off);
            r
        };
        assert_eq!(
            refused(ok(Holder::Live), Point::new(99.0, 400.0)),
            Refusal::NotOnPicture
        );
        assert_eq!(refused(ok(Holder::Blocked), p), Refusal::NotOperable);
        let with = |f: fn(&mut Conditions)| {
            let mut c = ok(Holder::Live);
            f(&mut c);
            c
        };
        assert_eq!(
            refused(with(|c| c.input_grant = true), p),
            Refusal::InputGrant
        );
        assert_eq!(
            refused(with(|c| c.keyboard_borrow = true), p),
            Refusal::KeyboardBorrow
        );
        assert_eq!(
            refused(with(|c| c.button_held = true), p),
            Refusal::ButtonHeld
        );
        assert_eq!(
            refused(with(|c| c.screen_locked = true), p),
            Refusal::ScreenLocked
        );
        for holder in [Holder::Takeover, Holder::Manual, Holder::Review] {
            let mut s = State::Off;
            s.enter(p, &g, &ok(holder)).unwrap();
            assert_eq!(
                s,
                State::On {
                    display: 7,
                    drawn: p
                }
            );
            assert_eq!(s.enter(p, &g, &ok(holder)), Err(Refusal::AlreadyOn));
        }
    }

    #[test]
    fn hover_over_a_live_display_enters_nothing() {
        let g = geometry(0.5);
        let mut s = State::Off;
        assert_eq!(
            s.enter(Point::new(300.0, 400.0), &g, &ok(Holder::Live)),
            Err(Refusal::LiveAwaitsInput)
        );
        assert_eq!(s, State::Off);
        assert!(s.motion(Point::new(4.0, 4.0), false, &g).is_empty());
    }

    #[test]
    fn hover_over_a_display_the_user_operates_enters() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let at = map(p, &g);
        for holder in [Holder::Takeover, Holder::Manual, Holder::Review] {
            let mut s = State::Off;
            assert_eq!(
                s.enter(p, &g, &ok(holder)).unwrap(),
                vec![
                    Effect::Disassociate,
                    Effect::DrawCursor(p),
                    Effect::HideSystemCursor,
                    Effect::SetEventLocation(at),
                    Effect::WarpTo(at),
                ],
                "{holder:?}"
            );
            assert!(s.is_on(), "{holder:?}");
        }
    }

    #[test]
    fn a_press_or_scroll_on_a_live_display_starts_the_takeover_and_arrives() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let at = map(p, &g);
        for input in [Input::Press, Input::Scroll] {
            let mut s = State::Off;
            assert_eq!(
                s.input(input, p, &g, &ok(Holder::Live)).unwrap(),
                vec![
                    Effect::Disassociate,
                    Effect::StartTakeover(7),
                    Effect::DrawCursor(p),
                    Effect::HideSystemCursor,
                    Effect::WarpTo(at),
                    Effect::Deliver(input, at),
                ],
                "{input:?}"
            );
            assert_eq!(
                s,
                State::On {
                    display: 7,
                    drawn: p
                }
            );
        }
    }

    #[test]
    fn a_press_on_a_display_the_user_operates_starts_no_takeover() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let at = map(p, &g);
        for holder in [Holder::Manual, Holder::Review, Holder::Takeover] {
            let mut s = State::Off;
            assert_eq!(
                s.input(Input::Press, p, &g, &ok(holder)).unwrap(),
                vec![
                    Effect::Disassociate,
                    Effect::DrawCursor(p),
                    Effect::HideSystemCursor,
                    Effect::WarpTo(at),
                    Effect::Deliver(Input::Press, at),
                ],
                "{holder:?}"
            );
        }
    }

    #[test]
    fn an_empty_picture_or_display_refuses() {
        let p = Point::new(100.0, 200.0);
        let empty_picture = Geometry {
            picture: Rect::new(100.0, 200.0, 0.0, 0.0),
            display: DISPLAY,
        };
        let empty_display = Geometry {
            picture: Rect::new(100.0, 200.0, 800.0, 500.0),
            display: Rect::new(3000.0, 0.0, 0.0, 1000.0),
        };
        assert!(!on_picture(p, empty_picture.picture));
        for g in [empty_picture, empty_display] {
            let mut s = State::Off;
            assert_eq!(
                s.enter(p, &g, &ok(Holder::Takeover)),
                Err(Refusal::EmptyGeometry)
            );
            assert_eq!(
                s.input(Input::Press, p, &g, &ok(Holder::Live)),
                Err(Refusal::EmptyGeometry)
            );
            assert_eq!(s, State::Off);
        }
    }

    #[test]
    fn a_picture_that_loses_its_area_ends_on_the_next_move() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let mut s = on_at(p, &g);
        let collapsed = Geometry {
            picture: Rect::new(100.0, 200.0, 0.0, 0.0),
            display: DISPLAY,
        };
        let effects = s.motion(Point::new(1.0, 0.0), false, &collapsed);
        assert_eq!(s, State::Off);
        assert_eq!(warp(&effects), Point::new(301.0, 400.0), "no jump");
        // The same with a button held, and with the display gone.
        let mut s = on_at(p, &g);
        let effects = s.motion(Point::new(1.0, 0.0), true, &collapsed);
        assert_eq!(s, State::Off);
        assert_eq!(warp(&effects), Point::new(301.0, 400.0));
        let gone = Geometry {
            picture: g.picture,
            display: Rect::new(0.0, 0.0, 0.0, 0.0),
        };
        let mut s = on_at(p, &g);
        let effects = s.motion(Point::new(1.0, 0.0), false, &gone);
        assert_eq!(s, State::Off);
        assert_eq!(warp(&effects), Point::new(301.0, 400.0));
        assert_eq!(warp_back(p, Rect::new(0.0, 0.0, 0.0, 0.0)), p);
    }

    #[test]
    fn a_press_enters_only_when_every_condition_holds() {
        let g = geometry(0.5);
        let p = Point::new(300.0, 400.0);
        let mut c = ok(Holder::Live);
        c.input_grant = true;
        let mut s = State::Off;
        assert_eq!(s.input(Input::Press, p, &g, &c), Err(Refusal::InputGrant));
        assert_eq!(
            s.input(Input::Press, p, &g, &ok(Holder::Blocked)),
            Err(Refusal::NotOperable)
        );
        assert_eq!(s, State::Off);
        let mut s = on_at(p, &g);
        assert_eq!(
            s.input(Input::Press, p, &g, &ok(Holder::Takeover)),
            Err(Refusal::AlreadyOn)
        );
    }

    #[test]
    fn speed_is_the_same_at_every_picture_scale() {
        for scale in [0.25, 0.5, 1.0] {
            let g = geometry(scale);
            let ratio = 1.0 / scale;
            let start = Point::new(100.0 + 400.0 * scale, 200.0 + 300.0 * scale);
            let mut s = on_at(start, &g);
            let before = map(start, &g);
            let delta = Point::new(9.0, -4.0);
            s.motion(delta, false, &g);
            let after = drawn(&s);
            assert!(close(after, Point::new(start.x + 9.0, start.y - 4.0)));
            let moved = map(after, &g);
            assert!(close(
                Point::new(moved.x - before.x, moved.y - before.y),
                Point::new(delta.x * ratio, delta.y * ratio)
            ));
        }
    }

    #[test]
    fn display_point_stays_one_point_inside_the_display() {
        let g = geometry(0.5);
        let p = &g.picture;
        assert_eq!(map(Point::new(p.x, p.y), &g), Point::new(3001.0, 1.0));
        assert_eq!(
            map(Point::new(p.max_x(), p.max_y()), &g),
            Point::new(4599.0, 999.0)
        );
        assert_eq!(
            map(Point::new(p.x + 400.0, p.y + 250.0), &g),
            Point::new(3800.0, 500.0)
        );
    }

    #[test]
    fn leaving_the_picture_warps_back_to_the_edge_it_crossed() {
        let g = geometry(0.5);
        // Picture is x 100..900, y 200..700.
        let mut s = on_at(Point::new(890.0, 400.0), &g);
        let effects = s.motion(Point::new(60.0, 5.0), false, &g);
        assert_eq!(s, State::Off);
        let back = Point::new(901.0, 405.0);
        // The tapped move goes to the user's screen where the cursor lands.
        assert_eq!(
            effects,
            vec![
                Effect::SetEventLocation(back),
                Effect::WarpTo(back),
                Effect::Reassociate,
                Effect::ShowSystemCursor,
                Effect::ClearDrawnCursor,
            ]
        );

        let mut s = on_at(Point::new(105.0, 210.0), &g);
        let effects = s.motion(Point::new(-0.5, -40.0), false, &g);
        assert_eq!(warp(&effects), Point::new(104.5, 199.0));

        // Just past the edge: still a full point clear of it.
        let mut s = on_at(Point::new(899.0, 400.0), &g);
        let effects = s.motion(Point::new(1.25, 0.0), false, &g);
        assert_eq!(warp(&effects), Point::new(901.0, 400.0));
        assert!(!on_picture(warp(&effects), g.picture));

        // Out past a corner: a point clear on both axes.
        let mut s = on_at(Point::new(102.0, 202.0), &g);
        let effects = s.motion(Point::new(-2.25, -30.0), false, &g);
        assert_eq!(warp(&effects), Point::new(99.0, 199.0));
    }

    #[test]
    fn a_held_button_keeps_the_pointer_on_the_picture_until_release() {
        let g = geometry(0.5);
        let mut s = on_at(Point::new(890.0, 400.0), &g);
        let effects = s.motion(Point::new(60.0, 0.0), true, &g);
        assert!(s.is_on());
        assert_eq!(drawn(&s), Point::new(900.0, 400.0));
        assert_eq!(warp(&effects), map(Point::new(900.0, 400.0), &g));
        assert!(s.release(&g).iter().all(|e| *e != Effect::Reassociate));
        assert!(s.is_on(), "release on the edge stays on");
        let effects = s.motion(Point::new(3.0, 0.0), false, &g);
        assert_eq!(s, State::Off);
        assert_eq!(warp(&effects), Point::new(901.0, 400.0));
    }

    #[test]
    fn every_forced_end_takes_the_one_exit_path() {
        let g = geometry(0.5);
        let p = Point::new(321.5, 456.25);
        for why in [
            Leave::DisplayEnded,
            Leave::NotOperable,
            Leave::ViewerCollapsed,
            Leave::ViewerSwitched,
            Leave::TakeoverEnded,
            Leave::InputGrant,
            Leave::KeyboardBorrow,
            Leave::ScreenLocked,
        ] {
            let mut s = on_at(p, &g);
            assert_eq!(
                s.end(why, &g),
                vec![
                    Effect::WarpTo(p),
                    Effect::Reassociate,
                    Effect::ShowSystemCursor,
                    Effect::ClearDrawnCursor,
                ],
                "{why:?}"
            );
            assert_eq!(s, State::Off);
        }
    }

    #[test]
    fn a_forced_end_warps_to_drawn_whatever_the_picture_became() {
        let g = geometry(0.5);
        let p = Point::new(321.5, 456.25);
        let empty = Geometry {
            picture: Rect::new(100.0, 200.0, 0.0, 0.0),
            display: DISPLAY,
        };
        let moved = Geometry {
            picture: Rect::new(1500.0, 900.0, 400.0, 250.0),
            display: DISPLAY,
        };
        for (why, after) in [
            (Leave::ViewerCollapsed, empty),
            (Leave::ViewerSwitched, moved),
            (Leave::TakeoverEnded, moved),
        ] {
            let mut s = on_at(p, &g);
            assert_eq!(warp(&s.end(why, &after)), p, "{why:?}");
        }
    }

    #[test]
    fn off_does_nothing() {
        let g = geometry(0.5);
        let mut s = State::Off;
        assert!(s.motion(Point::new(5.0, 5.0), false, &g).is_empty());
        assert!(s.release(&g).is_empty());
        assert!(s.end(Leave::ScreenLocked, &g).is_empty());
        assert_eq!(s.display(), None);
        assert_eq!(on_at(Point::new(300.0, 400.0), &g).display(), Some(7));
    }
}
