//! A private tap can get several events ahead of `AppKit`. Capture the
//! picture once, carry it through dispatch, and issue one terminal post.
//! Worker admission is separate from dispatch: a quick up can already be
//! queued when the worker starts its down.
use crate::model::Rect;
use crate::viewer_press::{MenuPress, MenuTake, Phase, map_viewer_point, normalize_viewer_point};
use alloc::collections::VecDeque;
use alloc::vec::Vec;

mod placement;
mod release_motion;
use placement::within_click_slop;
pub use placement::{STALE, Stamp};
pub(crate) use release_motion::FOLLOW;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SampleId(u64);

type Point = (f64, f64);

#[derive(Clone, Copy)]
pub enum TapPoint {
    Raw(Point),
    Remapped(Point),
}

impl TapPoint {
    pub fn location(self) -> Point {
        match self {
            Self::Raw(at) | Self::Remapped(at) => at,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Picture {
    pub window: u32,
    pub display: u32,
    pub content: [f64; 4],
    pub height: f64,
    pub bounds: Rect,
}

impl Picture {
    pub fn map_local(self, local: Point, clamp: bool) -> Option<Point> {
        map_viewer_point(
            normalize_viewer_point(local, self.height, self.content, clamp)?,
            Rect::new(0., 0., self.bounds.width, self.bounds.height),
        )
    }
}

/// Freeze the picture's scale, but follow its display when it moves (ADR 0018).
pub fn global(local: Point, bounds: Rect) -> Option<Point> {
    (bounds.width >= 1. && bounds.height >= 1.).then_some((bounds.x + local.0, bounds.y + local.1))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Token {
    epoch: u64,
    serial: u64,
}

#[derive(Clone, Copy, Debug)]
pub struct Admission {
    pub picture: Picture,
    pub token: Token,
    pub button: i64,
    // Origin for the tap's global top-left coordinates.
    origin: Point,
    sample: SampleId,
}

impl Admission {
    pub fn local(self, global: Point) -> Point {
        (
            global.0 - self.origin.0,
            self.picture.height - (global.1 - self.origin.1),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Post {
    pub token: Token,
    pub button: i64,
    pub display: u32,
    /// Display-local points.
    pub from: Point,
    pub at: Point,
    pub phase: Phase,
    pub moved: bool,
    sample: SampleId,
}

impl Post {
    pub fn forwards_motion(self) -> bool {
        self.button != 0 || self.moved
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cancel {
    Reset,
    Missed(i64),
    Replaced { button: i64, next: Token },
    TapDisabled,
    Modal,
}

/// Only the worker knows which drag steps actually reached the window.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum GrabProgress {
    #[default]
    Stationary,
    Moved,
    Escaped(Point),
}

impl GrabProgress {
    pub fn moved_to(&mut self, at: Point) {
        *self = match self {
            Self::Escaped(_) => Self::Escaped(at),
            _ => Self::Moved,
        };
    }

    /// A title-bar move stays on its display. Watching it after cancellation
    /// could undo a subsequent Take Back.
    pub fn recovery_point(self) -> Option<Point> {
        match self {
            Self::Stationary | Self::Moved => None,
            Self::Escaped(at) => Some(at),
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub enum PointerInput {
    Hover(Point),
    Motion(Point),
    LeftDrag(Point),
    LeftUp,
    Down,
    Scroll,
    Up,
}

impl PointerInput {
    pub fn return_delta(self) -> Option<Point> {
        match self {
            Self::Hover(delta) | Self::Motion(delta) | Self::LeftDrag(delta)
                if delta != (0., 0.) =>
            {
                Some(delta)
            }
            Self::Down | Self::Scroll => Some((0., 0.)),
            Self::Hover(_) | Self::Motion(_) | Self::LeftDrag(_) | Self::LeftUp | Self::Up => None,
        }
    }
}

struct Press {
    start: Point,
    admission: Admission,
    last: Post,
    release_captured: bool,
}

impl Press {
    /// A replacement down may already have overwritten the tap receipt
    /// while the main thread still holds the preceding press.
    fn interrupted_by(&self, batch: &[Option<Token>; 3]) -> bool {
        if self.release_captured {
            return false;
        }
        let token = self.last.token;
        usize::try_from(self.last.button)
            .ok()
            .and_then(|slot| batch.get(slot).copied().flatten())
            .is_some_and(|lost| lost.epoch == token.epoch && token.serial <= lost.serial)
    }
}

struct Delivery {
    token: Token,
    started: bool,
    cancelled: bool,
}

#[derive(Clone, Copy)]
enum PassedLeft {
    Down(Point),
    Up(Stamp, Point),
}

#[derive(Default)]
pub struct ViewerGesture {
    epoch: u64,
    serial: u64,
    last_down: u64,
    // The last physical sample can overtake both dispatch queues.
    tracking: Option<Admission>,
    sample_id: SampleId,
    sampled_at: Option<Stamp>,
    passed_left: Option<PassedLeft>,
    release_motion: Option<release_motion::Trail>,
    picture: Option<Picture>,
    // Routing receipts for swallowed hardware events, including a menu
    // dismissal. Only an admitted, forwarded down creates a Press.
    captured: [Option<Admission>; 3],
    // Last global Viewer position for the private left press, before main dispatch.
    last_left: Option<(Token, Point)>,
    // The tap can see the up before main even admits its down.
    early_ups: Vec<Token>,
    // Receipts whose up was lost, until the main queue reaches recovery.
    interrupted: VecDeque<[Option<Token>; 3]>,
    press: Option<Press>,
    menu: MenuPress,
    jobs: Vec<Delivery>,
}

impl ViewerGesture {
    pub fn epoch(&self) -> u64 {
        self.epoch
    }
    pub fn snapshot(&self) -> Option<(Picture, u64)> {
        Some((self.picture?, self.epoch))
    }
    pub fn held(&self) -> Option<i64> {
        self.press.as_ref().map(|p| p.last.button)
    }

    pub fn layout(&mut self, picture: Option<Picture>, invalidate: bool) -> bool {
        let changed = self.picture != picture;
        if changed {
            self.interrupt_release();
        }
        if invalidate {
            self.invalidate();
        }
        self.picture = picture;
        changed || invalidate
    }

    pub fn interrupt_release(&mut self) {
        self.release_motion = None;
        self.tracking = None;
        self.passed_left = None;
    }

    pub fn invalidate(&mut self) {
        self.interrupt_release();
        self.epoch = self.epoch.wrapping_add(1);
        self.captured.fill(None);
        self.early_ups.clear();
        self.interrupted.clear();
        self.menu.lost_release(None);
        for job in &mut self.jobs {
            job.cancelled = true;
        }
    }

    pub fn disable(&mut self) -> Option<u64> {
        self.interrupt_release();
        if self.captured.iter().all(Option::is_none) {
            return None;
        }
        // Unlike handback, losing the tap says nothing about completed
        // clicks still waiting on the main queue or the display worker.
        let lost = core::mem::take(&mut self.captured);
        let batch = lost.map(|a| a.map(|r| r.token));
        if let Some(press) = &self.press
            && press.interrupted_by(&batch)
            && let Some(job) = self.jobs.iter_mut().find(|j| j.token == press.last.token)
        {
            job.cancelled = true;
        }
        for receipt in lost.iter().flatten() {
            self.menu.lost_release(Some(receipt.button));
        }
        self.interrupted.push_back(batch);
        Some(self.epoch)
    }

    pub fn set_menu(&mut self, open: bool) {
        self.menu.set_open(open);
    }
    pub fn menu(&mut self, phase: Phase, button: i64, inside: bool) -> MenuTake {
        self.menu.take(phase, button, || inside)
    }

    pub fn admit(
        &mut self,
        snapshot: (Picture, u64),
        button: i64,
        origin: Point,
    ) -> Option<Admission> {
        let (picture, epoch) = snapshot;
        if epoch != self.epoch || self.picture.is_none() {
            return None;
        }
        self.serial = self.serial.wrapping_add(1);
        Some(Admission {
            picture,
            token: Token {
                epoch,
                serial: self.serial,
            },
            button,
            sample: SampleId::default(),
            origin,
        })
    }

    pub fn capture(
        &mut self,
        button: i64,
        at: Point,
        hit: Option<((Picture, u64), Point)>,
    ) -> Option<Admission> {
        let index = usize::try_from(button).ok()?;
        let receipt = hit.and_then(|(snapshot, origin)| self.admit(snapshot, button, origin));
        *self.captured.get_mut(index)? = receipt;
        if index == 0 {
            self.release_motion = None;
            self.tracking = receipt;
            self.passed_left =
                (receipt.is_none() && self.picture.is_some()).then_some(PassedLeft::Down(at));
            self.sampled_at = None;
        }
        receipt
    }

    pub fn follow(&mut self, button: i64, up: bool) -> Option<Admission> {
        let slot = self.captured.get_mut(usize::try_from(button).ok()?)?;
        if !up {
            return *slot;
        }
        let receipt = slot.take()?;
        if let Some(press) = &mut self.press
            && press.last.token == receipt.token
        {
            press.release_captured = true;
        } else if receipt.token.serial > self.last_down {
            self.early_ups.push(receipt.token);
        }
        Some(receipt)
    }

    /// Main consumed the receipt, including downs swallowed by a menu.
    pub fn take_early_up(&mut self, token: Token) -> bool {
        let Some(i) = self.early_ups.iter().position(|&t| t == token) else {
            return false;
        };
        self.early_ups.swap_remove(i);
        true
    }

    pub fn current(&self, token: Token) -> bool {
        self.epoch == token.epoch
            && !self
                .interrupted
                .iter()
                .any(|batch| batch.contains(&Some(token)))
    }

    pub fn down(&mut self, receipt: Admission, local: Point) -> Option<Post> {
        if !self.current(receipt.token)
            || receipt.token.serial <= self.last_down
            || self.press.is_some()
        {
            return None;
        }
        let at = receipt.picture.map_local(local, false)?;
        self.last_down = receipt.token.serial;
        let post = Post {
            token: receipt.token,
            button: receipt.button,
            display: receipt.picture.display,
            from: at,
            at,
            phase: Phase::Down,
            moved: false,
            sample: SampleId::default(),
        };
        let press = Press {
            start: local,
            admission: receipt,
            last: post,
            release_captured: self.take_early_up(receipt.token),
        };
        // Recovery may already be queued behind this down on main.
        let cancelled = self
            .interrupted
            .iter()
            .any(|batch| press.interrupted_by(batch));
        self.press = Some(press);
        self.jobs.push(Delivery {
            token: post.token,
            started: false,
            cancelled,
        });
        Some(post)
    }

    pub fn active(&self, button: i64) -> Option<Admission> {
        let a = self.press.as_ref()?.admission;
        (a.button == button && self.current(a.token)).then_some(a)
    }

    pub fn motion(&mut self, receipt: Admission, local: Point, up: bool) -> Option<Post> {
        let token = receipt.token;
        if !self.current(token) {
            return None;
        }
        let press = self.press.as_mut()?;
        if token != press.last.token {
            return None;
        }
        let at = press
            .admission
            .picture
            .map_local(local, true)
            .unwrap_or(press.last.at);
        let outside = !within_click_slop(local, press.start);
        press.last.moved |= !up && outside;
        if up && outside && !press.last.moved && self.tracking.is_some_and(|a| a.token == token) {
            self.tracking = None;
        }
        press.last.sample = receipt.sample;
        press.last.at = at;
        press.last.phase = if up { Phase::Up } else { Phase::Drag };
        let post = press.last;
        if up {
            self.press = None;
        }
        Some(post)
    }

    /// The main queue processes one batch per disable. A later loss must
    /// not discard a complete click queued between the two callbacks.
    pub fn cancel(&mut self, cause: Cancel) -> Option<Post> {
        match cause {
            Cancel::Replaced { button, next } => {
                // An earlier up may already be queued behind its down.
                // A duplicate or a deferred cleanup cannot end its successor.
                if !self.current(next)
                    || next.serial <= self.last_down
                    || self.held() != Some(button)
                {
                    return None;
                }
            }
            Cancel::Missed(button) => {
                self.menu.lost_release(Some(button));
                if self.held() != Some(button) {
                    return None;
                }
            }
            Cancel::TapDisabled => {
                let batch = self.interrupted.pop_front()?;
                let lost = self
                    .press
                    .as_ref()
                    .is_some_and(|p| p.interrupted_by(&batch));
                for token in batch.into_iter().flatten() {
                    self.last_down = self.last_down.max(token.serial);
                }
                if !lost {
                    return None;
                }
            }
            Cancel::Modal | Cancel::Reset => self.menu.lost_release(None),
        }
        let press = self.press.take()?;
        let mut up = press.last;
        self.stop_tracking(up.token);
        if !press.release_captured
            && let Some(job) = self.jobs.iter_mut().find(|j| j.token == up.token)
        {
            job.cancelled = true;
        }
        up.phase = Phase::Up;
        Some(up)
    }

    pub fn live(&self, token: Token) -> bool {
        self.jobs.iter().any(|j| j.token == token && !j.cancelled)
    }

    /// Called in FIFO order on the display worker. A cancelled down that
    /// never started owes no up. A started down still gets exactly one.
    pub fn dispatch(&mut self, post: Post) -> bool {
        let Some(index) = self.jobs.iter().position(|j| j.token == post.token) else {
            return false;
        };
        let job = &mut self.jobs[index];
        match post.phase {
            Phase::Down if !job.cancelled && !job.started => {
                job.started = true;
                true
            }
            Phase::Down => false,
            Phase::Drag => post.forwards_motion() && job.started && !job.cancelled,
            Phase::Up => self.jobs.swap_remove(index).started,
        }
    }
}
#[cfg(test)]
mod first_motion;
#[cfg(test)]
mod tap_loss;

#[cfg(test)]
mod tests {
    use super::*;

    const PICTURE: Picture = Picture {
        window: 7,
        display: 42,
        content: [0., 0., 100., 100.],
        height: 100.,
        bounds: Rect::new(500., 100., 101., 101.),
    };

    pub(super) fn captured() -> (ViewerGesture, Admission) {
        let mut g = ViewerGesture::default();
        g.layout(Some(PICTURE), false);
        let a = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (20., 30.))))
            .unwrap();
        (g, a)
    }

    #[test]
    fn menu_and_unrelated_button_releases_leave_a_drag_alone() {
        let (mut g, a) = captured();
        g.down(a, (10., 10.)).unwrap();
        g.set_menu(true);
        assert_eq!(g.menu(Phase::Down, 2, true), MenuTake::Close);
        assert!(g.cancel(Cancel::Missed(3)).is_none());
        assert_eq!(g.menu(Phase::Drag, 2, false), MenuTake::Swallow);
        assert!(g.cancel(Cancel::Missed(2)).is_none());
        assert_eq!(g.menu(Phase::Drag, 2, false), MenuTake::Pass);
        assert_eq!(g.held(), Some(0));
    }

    #[test]
    fn frozen_before_main_dispatch_and_clamped_through_release() {
        let (mut g, a) = captured();
        g.layout(
            Some(Picture {
                bounds: Rect::default(),
                height: 300.,
                ..PICTURE
            }),
            false,
        );
        let down = g.down(a, a.local((30., 50.))).unwrap();
        assert_eq!(down.at, (10., 20.));
        let drag = g.motion(a, (130., 170.), false).unwrap();
        assert_eq!(drag.at, (100., 0.));
        assert!(g.motion(a, (10., 80.), false).unwrap().moved);
        let up = g.motion(a, (10., 80.), true).unwrap();
        assert!(g.cancel(Cancel::Reset).is_none());
        assert!(g.dispatch(down));
        assert!(g.dispatch(drag));
        assert!(g.dispatch(up));
        assert!(!g.dispatch(up));
        assert!(!g.dispatch(drag));
    }

    #[test]
    fn moving_the_display_rebases_queued_steps_without_changing_slop_or_scale() {
        let (mut g, a) = captured();
        let down = g.down(a, (10., 80.)).unwrap();
        assert_eq!(global(down.at, PICTURE.bounds), Some((510., 120.)));
        let drag = g.motion(a, (11., 80.), false).unwrap();
        let shifted = Rect::new(-800., 300., 201., 201.);
        g.layout(
            Some(Picture {
                bounds: shifted,
                ..PICTURE
            }),
            false,
        );
        assert_eq!(global(drag.from, shifted), Some((-790., 320.)));
        assert_eq!(global(drag.at, shifted), Some((-789., 320.)));
        let up = g.motion(a, (12., 80.), true).unwrap();
        assert!(!up.moved);
        assert_eq!(global(up.at, shifted), Some((-788., 320.)));
        assert_eq!(global(up.at, Rect::default()), None);
    }

    #[test]
    fn lost_replacement_before_main_dispatch_releases_its_predecessor_once() {
        let (mut g, first) = captured();
        let down = g.down(first, (1., 1.)).unwrap();
        assert!(g.dispatch(down));
        let replacement = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (20., 30.))))
            .unwrap();
        g.disable().unwrap();
        assert!(!g.current(replacement.token));
        assert!(!g.live(first.token));
        let up = g.cancel(Cancel::TapDisabled).unwrap();
        assert_eq!((up.phase, up.token), (Phase::Up, first.token));
        assert!(g.dispatch(up));
        assert!(!g.dispatch(up));
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        assert!(g.held().is_none());
    }

    #[test]
    fn tap_loss_spares_other_buttons_and_newer_presses() {
        let (mut g, _) = captured();
        let right = g.admit(g.snapshot().unwrap(), 1, (0., 0.)).unwrap();
        g.down(right, (1., 1.)).unwrap();
        g.capture(0, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        g.disable().unwrap();
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        assert!(g.live(right.token));
        g.motion(right, (1., 1.), true).unwrap();
        g.capture(0, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        g.disable().unwrap();
        let newer = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
        g.down(newer, (1., 1.)).unwrap();
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        assert!(g.live(newer.token));
    }

    #[test]
    fn tap_loss_during_second_click_preserves_the_first_queued_click() {
        let (mut g, a) = captured();
        let first = g.down(a, (1., 1.)).unwrap();
        g.follow(0, true).unwrap();
        let up = g.motion(a, (1., 1.), true).unwrap();
        let b = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (20., 30.))))
            .unwrap();
        let second = g.down(b, (1., 1.)).unwrap();
        g.disable().unwrap();
        let cancel = g.cancel(Cancel::TapDisabled).unwrap();
        assert!(g.live(first.token));
        assert!(g.dispatch(first));
        assert!(g.dispatch(up));
        assert!(g.current(first.token));
        assert!(!g.dispatch(second));
        assert!(!g.dispatch(cancel));
    }

    #[test]
    fn queued_main_thread_click_between_two_tap_losses_survives_both() {
        let (mut g, _) = captured();
        g.disable().unwrap();
        let middle = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        g.follow(0, true).unwrap();
        let last = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (0., 0.))))
            .unwrap();
        g.disable().unwrap();
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        let down = g.down(middle, (1., 1.)).unwrap();
        let up = g.motion(middle, (1., 1.), true).unwrap();
        assert!(g.down(last, (1., 1.)).is_none());
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        assert!(g.dispatch(down));
        assert!(g.dispatch(up));
    }

    #[test]
    fn disabled_during_drag_drops_stale_work_but_pairs_the_posted_down() {
        let (mut g, a) = captured();
        let down = g.down(a, (1., 1.)).unwrap();
        assert!(g.dispatch(down));
        let drag = g.motion(a, (4., 7.), false).unwrap();
        assert!(g.disable().is_some());
        assert!(g.disable().is_none());
        assert!(!g.live(a.token));
        assert!(!g.dispatch(drag));
        assert!(g.follow(0, true).is_none());
        let end = g.cancel(Cancel::TapDisabled).unwrap();
        assert_eq!(end.at, drag.at);
        assert!(g.dispatch(end));
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        let b = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
        assert!(g.down(b, (10., 10.)).is_some());
        assert!(g.cancel(Cancel::TapDisabled).is_none());
        assert!(g.motion(a, (10., 10.), true).is_none());
        assert_eq!(g.held(), Some(0));
    }

    #[test]
    fn delayed_disable_leaves_the_new_menu_dismissal_alone() {
        let (mut g, a) = captured();
        g.down(a, (10., 10.)).unwrap();
        g.disable().unwrap();
        g.set_menu(true);
        assert_eq!(g.menu(Phase::Down, 2, true), MenuTake::Close);
        assert!(g.cancel(Cancel::TapDisabled).is_some());
        assert_eq!(g.menu(Phase::Up, 2, false), MenuTake::Swallow);
    }

    #[test]
    fn a_second_down_releases_only_its_missing_predecessor() {
        let (mut g, first) = captured();
        let down = g.down(first, (1., 1.)).unwrap();
        assert!(g.dispatch(down));
        let second = g
            .capture(0, (20., 20.), Some((g.snapshot().unwrap(), (20., 30.))))
            .unwrap();
        let replacement = Cancel::Replaced {
            button: second.button,
            next: second.token,
        };
        let release = g.cancel(replacement).unwrap();
        assert_eq!(release.phase, Phase::Up);
        assert_eq!(release.token, first.token);
        let next = g.down(second, (2., 2.)).unwrap();
        assert!(g.cancel(replacement).is_none());
        assert!(g.motion(first, (1., 1.), true).is_none());
        let receipt = g.follow(0, true).unwrap();
        let up = g.motion(receipt, (3., 3.), true).unwrap();
        assert!(g.dispatch(release));
        assert!(!g.dispatch(release));
        assert!(g.dispatch(next));
        assert!(g.dispatch(up));
        assert!(g.held().is_none());
    }

    #[test]
    fn cancellation_watches_only_escaped_grabs_at_the_last_applied_step() {
        let (mut g, a) = captured();
        let down = g.down(a, (1., 1.)).unwrap();
        assert!(g.dispatch(down));
        let drag = g.motion(a, (40., 50.), false).unwrap();
        let up = g.cancel(Cancel::Reset).unwrap();
        assert!(up.moved);
        assert!(!g.dispatch(drag));
        assert!(g.dispatch(up));
        let mut grab = GrabProgress::default();
        assert_eq!(grab.recovery_point(), None);
        grab.moved_to((7., 8.));
        assert_eq!(grab.recovery_point(), None);
        let mut escaped = GrabProgress::Escaped((9., 10.));
        escaped.moved_to((11., 12.));
        assert_eq!(escaped.recovery_point(), Some((11., 12.)));
    }

    #[test]
    fn a_quick_second_click_cannot_replay_the_first_or_steal_its_up() {
        let (mut g, a) = captured();
        let first = g.down(a, (10., 10.)).unwrap();
        let up = g.motion(a, (10., 10.), true).unwrap();
        assert!(g.down(a, (10., 10.)).is_none());
        let b = g.admit(g.snapshot().unwrap(), 0, (0., 0.)).unwrap();
        let second = g.down(b, (10., 10.)).unwrap();
        assert!(g.dispatch(first));
        assert!(g.dispatch(up));
        assert!(g.dispatch(second));
        assert!(!g.dispatch(up));
        assert!(g.live(second.token));
    }

    #[test]
    fn stale_hit_test_cannot_start_a_press_after_handback() {
        let (mut g, a) = captured();
        let stale = g.snapshot().unwrap();
        g.invalidate();
        assert!(g.capture(0, (20., 20.), Some((stale, (0., 0.)))).is_none());
        assert!(g.down(a, (1., 1.)).is_none());
        assert!(g.follow(0, false).is_none());
    }

    #[test]
    fn modal_cancellation_before_dispatch_never_posts_a_click() {
        let (mut g, a) = captured();
        let down = g.down(a, (1., 1.)).unwrap();
        assert!(g.cancel(Cancel::Missed(3)).is_none());
        g.layout(None, true);
        let end = g.cancel(Cancel::Modal).unwrap();
        assert!(!g.dispatch(down));
        assert!(!g.dispatch(end));
        assert!(g.cancel(Cancel::Reset).is_none());
    }
}
