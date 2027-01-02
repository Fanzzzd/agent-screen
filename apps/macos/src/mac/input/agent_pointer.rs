use super::drag_session::Carried;
use super::forwarder::Forwarder;
use super::mouse::PointerSource;
use super::stamping::WHEEL_GAP;
use super::worker::{Press, Worker};
use super::{Admit, Button, Clicked, Dragged, Only, PRESS_DELAY_MS, PopupClosed, flags};
use crate::keychord::Modifiers;
use crate::mac::app_turn::Busy;
use crate::model::WindowTarget;
use agent_screen_model::open_menu::Framed;
use agent_screen_model::scroll::wheel_chunks;
use objc2_core_graphics::CGEventFlags;
use std::thread;
use std::time::Duration;

/// A Takeover interrupted a movement or scroll. A wheel gesture may
/// already have sent some of its ticks.
pub(crate) struct Interrupted {
    pub(crate) sent: bool,
}

/// What an agent's pointer move did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Moved {
    /// No window is at the point.
    Nowhere,
    Sent,
    /// The app also heard that the pointer entered its window, so its
    /// tracking areas follow the move.
    Hovering,
}

/// The background route can finish with a shared app's accessibility press.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AgentClickRoute {
    RealInput,
    Background,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum PrepareError<E> {
    Guard(E),
    Busy(Busy),
    Takeover,
    ReleaseFailed,
}

impl Forwarder {
    // MARK: Whole gestures for Agent Sessions. Each returns once every event
    // is posted, so a tool call can take a screenshot straight after.

    /// The window clicked, or None when no window is at `at`, and whether
    /// a takeover stopped clicks still to go. When `own` names an element's
    /// own windows, each press goes out only if the window at `at`, by the
    /// window that hosts it, is one of them (`bound_click_reaches`). With
    /// `check_front`, each goes out only if posted input reaches no window
    /// of the user's then (`posts_to`), checked after the wait for another
    /// display's input, just before it goes out. Else nothing is sent and
    /// the hit is None. When `aim` names the pop-up the agent's screenshot
    /// showed at `at`, each press goes out only if it hits that window where
    /// it was (`open_menu::press_reaches`): one that closed or moved since
    /// gets nothing, and neither does the window under it (#348). `admit` has the last
    /// word on the first press. `only` binds each press of a click that names
    /// its window.
    #[expect(
        clippy::too_many_arguments,
        reason = "click_in forwards target, coordinates, button, click count, and modifier flags"
    )]
    pub(crate) async fn click_in(
        &self,
        at: (f64, f64),
        button: Button,
        count: i64,
        m: Modifiers,
        own: Option<Vec<u32>>,
        check_front: bool,
        aim: Option<Framed>,
        admit: Option<Admit>,
        only: Option<Only>,
    ) -> Clicked {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            w.expect = own;
            w.only = only;
            w.check_front = check_front;
            w.aim = aim;
            w.admit = admit;
            w.front_took = None;
            w.moved = false;
            w.closed = false;
            let count = count.max(1);
            let mut hit = None;
            let mut stopped_now = false;
            let delay = PRESS_DELAY_MS.load(std::sync::atomic::Ordering::Relaxed);
            if aim.is_some() && delay > 0 {
                thread::sleep(Duration::from_millis(delay));
            }
            for index in 1..=count {
                // A takeover since the agent asked: no press of its lands on
                // the display the user now operates (#287).
                if stopped.is_set() {
                    stopped_now = true;
                    break;
                }
                // A double click on Close takes the window away after the
                // first click; the first hit is the answer.
                let Some(down) = w.mouse_down(at, button, index, flags(m), PointerSource(&stopped))
                else {
                    stopped_now = stopped.is_set();
                    break;
                };
                hit.get_or_insert(down);
                // The first press may change the view itself.
                w.admit = None;
                thread::sleep(Duration::from_millis(30));
                w.mouse_up(at, button, index, flags(m));
                if index < count {
                    thread::sleep(Duration::from_millis(80));
                }
            }
            w.expect = None;
            w.only = None;
            w.check_front = false;
            w.aim = None;
            w.admit = None;
            Clicked {
                hit,
                stopped: stopped_now,
                front_took: std::mem::take(&mut w.front_took),
                moved: std::mem::take(&mut w.moved),
                closed: std::mem::take(&mut w.closed),
            }
        })
        .await
        .unwrap_or_default()
    }

    /// A press-move-release that apps take as a drag: a hold before moving,
    /// so the press doesn't read as a click, small steps, and a pause at the
    /// end so drop targets see the pointer arrive before the release.
    ///
    /// A drag aimed at a pop-up (`aim`, as for `click_in`) presses only
    /// that pop-up: `Err` when it was no longer at `from`, and nothing was
    /// sent. `only` binds the press of a drag that names its window.
    pub(crate) async fn drag(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        m: Modifiers,
        aim: Option<Framed>,
        only: Option<Only>,
    ) -> Result<Dragged, PopupClosed> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // A takeover since the agent asked: nothing is pressed. The
            // caller reads `agent_stopped`.
            if stopped.is_set() {
                return Ok(Dragged::Nowhere);
            }
            w.aim = aim;
            w.only = only;
            w.closed = false;
            let pressed = w.mouse_down(from, Button::Left, 1, flags(m), PointerSource(&stopped));
            w.aim = None;
            w.only = None;
            w.moved = false;
            if std::mem::take(&mut w.closed) {
                return Err(PopupClosed);
            }
            if pressed.is_none() {
                return Ok(Dragged::Nowhere);
            }
            if let Some(g) = &mut w.posted {
                g.drop = Some(to);
            }
            thread::sleep(Duration::from_millis(100));
            let allowed = || !stopped.is_set();
            if let Some(at) = w.drag_along(from, to, flags(m), &allowed) {
                w.mouse_up(at, Button::Left, 1, flags(m));
                return Ok(Dragged::Stopped(at));
            }
            let carried = w.posted.as_ref().and_then(|g| g.carried);
            match carried {
                // A drag that never moved lets go where it pressed.
                Some(Carried::Unkept) => {
                    w.mouse_up(from, Button::Left, 1, flags(m));
                }
                // The drop is over: this release drops nothing.
                Some(Carried::Taken) => {
                    w.mouse_up(to, Button::Left, 1, flags(m));
                }
                _ => {
                    if let Some(at) = w.drop_at(from, to, flags(m), &allowed) {
                        return Ok(Dragged::Stopped(at));
                    }
                }
            }
            Ok(carried.map_or(Dragged::All, Dragged::Carried))
        })
        .await
        .unwrap_or(Ok(Dragged::Nowhere))
    }

    /// A queued click and an accessibility press both bypass `mouse_down`.
    /// Neither can start while the worker still owes a release.
    pub(crate) async fn prepare_click<E>(
        &self,
        real_input: bool,
    ) -> Result<AgentClickRoute, PrepareError<E>> {
        self.prepare_pointer(self.takeover_epoch(), Worker::ready_for_press)
            .await?;
        Ok(if real_input {
            AgentClickRoute::RealInput
        } else {
            AgentClickRoute::Background
        })
    }

    /// Finish the old release even if Takeover intervenes. Handback
    /// cannot authorize input requested before the user took over.
    async fn prepare_pointer<E>(
        &self,
        epoch: u64,
        prepare: fn(&mut Worker) -> bool,
    ) -> Result<Option<Press>, PrepareError<E>> {
        let result = self
            .run_with_busy(move |w| (prepare(w), w.posted.as_ref().map(|g| g.press)))
            .await;
        self.check_epoch(epoch)?;
        match result {
            Some((_, Some(busy))) => Err(PrepareError::Busy(busy)),
            Some(((true, press), None)) => Ok(press),
            _ => Err(PrepareError::ReleaseFailed),
        }
    }

    fn check_epoch<E>(&self, epoch: u64) -> Result<(), PrepareError<E>> {
        if self.agent_stopped() || self.takeover_epoch() != epoch {
            return Err(PrepareError::Takeover);
        }
        Ok(())
    }

    /// A prompt or another display's window can cover either endpoint
    /// during the wait for the previous release.
    pub(crate) async fn prepare_agent_points<E>(
        &self,
        points: &[(f64, f64)],
        mut guard: impl AsyncFnMut((f64, f64)) -> Result<(), E>,
    ) -> Result<(), PrepareError<E>> {
        let epoch = self.takeover_epoch();
        for &at in points {
            guard(at).await.map_err(PrepareError::Guard)?;
        }
        self.prepare_pointer(epoch, Worker::ready_for_press).await?;
        for &at in points {
            guard(at).await.map_err(PrepareError::Guard)?;
        }
        self.check_epoch(epoch)
    }

    /// Half a click, for drags an agent drives step by step. The window hit
    /// by the press, or None when there is nothing under the point.
    ///
    /// A press aimed at a pop-up (`aim`, as for `click_in`) goes out only
    /// onto that pop-up: `Err` when it was no longer at the point, and
    /// nothing was sent.
    pub(crate) async fn button(
        &self,
        at: (f64, f64),
        down: bool,
        m: Modifiers,
        aim: Option<Framed>,
    ) -> Result<(Option<WindowTarget>, Option<Busy>), PopupClosed> {
        let stopped = self.stopped.clone();
        let (hit, busy) = self
            .run_with_busy(move |w| {
                // A takeover since the agent asked: its press must not land
                // after the release the takeover sent.
                if down && stopped.is_set() {
                    return Ok(None);
                }
                if down {
                    w.aim = aim;
                    w.closed = false;
                    let hit = w.mouse_down(at, Button::Left, 1, flags(m), PointerSource(&stopped));
                    w.aim = None;
                    if std::mem::take(&mut w.closed) {
                        return Err(PopupClosed);
                    }
                    if hit.is_some()
                        && let Some(g) = &mut w.posted
                    {
                        g.press = Press::AgentHeld;
                    }
                    Ok(hit)
                } else {
                    let target = w
                        .posted
                        .as_ref()
                        .filter(|g| g.press.split())
                        .map(|g| g.target);
                    Ok(target.filter(|_| w.mouse_up(at, Button::Left, 1, flags(m))))
                }
            })
            .await
            .unwrap_or((Ok(None), None));
        Ok((hit?, busy))
    }

    /// A pending release can wait an entire App Turn. Runs `guard` with whether
    /// an agent-held posted press is active and returns its value, only after
    /// that wait and before showing or sending the move.
    pub(crate) async fn prepare_agent_move<T, E>(
        &self,
        guard: impl AsyncFnOnce(bool) -> Result<T, E>,
    ) -> Result<T, PrepareError<E>> {
        let epoch = self.takeover_epoch();
        let press = self.prepare_pointer(epoch, Worker::ready_for_move).await?;
        let route = guard(press == Some(Press::AgentHeld))
            .await
            .map_err(PrepareError::Guard)?;
        self.check_epoch(epoch)?;
        Ok(route)
    }

    /// The agent moves the pointer: a drag while it holds the button down.
    pub(crate) async fn move_to(&self, to: (f64, f64), m: Modifiers) -> Result<Moved, Interrupted> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let source = PointerSource(&stopped);
            if !source.allowed() {
                return Err(Interrupted { sent: false });
            }
            let mut hovered = None;
            let sent = if w
                .posted
                .as_ref()
                .is_some_and(|g| g.press == Press::AgentHeld)
            {
                w.mouse_dragged_while(to, Button::Left, CGEventFlags::empty(), || source.allowed())
            } else {
                let hit = w.hit(to, false);
                w.leave_for(hit.map(|h| h.target));
                let entered = hit.filter(|h| w.enter_window(*h, source));
                let moved = w.mouse_moved(to, flags(m), source);
                // Another window can have come under the pointer meanwhile.
                w.leave_for(moved);
                hovered = entered.map(|h| h.target).filter(|w| moved == Some(*w));
                moved.is_some()
            };
            if !source.allowed() {
                return Err(Interrupted { sent });
            }
            Ok(match (sent, hovered) {
                (false, _) => Moved::Nowhere,
                (true, None) => Moved::Sent,
                (true, Some(window)) => {
                    w.no_tooltip(window, || source.allowed());
                    w.rest_at(window, to, flags(m), source);
                    Moved::Hovering
                }
            })
        })
        .await
        .unwrap_or(Ok(Moved::Nowhere))
    }

    /// The agent acted on the element at `to` in `window` through
    /// accessibility. `allowed` is asked as the pointer's move goes out.
    pub(crate) async fn take_hover_to(
        &self,
        to: (f64, f64),
        window: WindowTarget,
        allowed: impl Fn() -> bool + Send + 'static,
    ) {
        self.run(move |w| w.take_rest_to(to, window, allowed)).await;
    }

    /// The agent's pointer went to a page that takes it another way.
    pub(crate) async fn end_hover(&self) {
        self.run(|w| w.leave_for(None)).await;
    }

    /// Wheel clicks as a wheel sends them: a few lines per event, a frame
    /// apart. Chrome scrolls at most a page for one event, so 800 clicks in
    /// one event moved a long list no further than 3 (#104). Whether any
    /// went out: none does where no window is.
    pub(crate) async fn wheel(
        &self,
        at: (f64, f64),
        delta: (f64, f64),
        m: Modifiers,
    ) -> Result<bool, Interrupted> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            let source = PointerSource(&stopped);
            let mut sent = false;
            for (i, step) in wheel_chunks(delta).into_iter().enumerate() {
                if i > 0 {
                    thread::sleep(WHEEL_GAP);
                }
                if !source.allowed() {
                    return Err(Interrupted { sent });
                }
                let posted = w.scroll(at, step, false, (0, 0), flags(m), source);
                if !posted && !source.allowed() {
                    return Err(Interrupted { sent });
                }
                sent |= posted;
            }
            Ok(sent)
        })
        .await
        .unwrap_or(Ok(false))
    }
}

#[test]
fn a_scroll_where_no_window_is_sends_nothing() {
    futures::executor::block_on(async {
        let nowhere = (-1.0e6, -1.0e6);
        let forwarder = Forwarder::for_display(88);
        let scrolled = forwarder.wheel(nowhere, (0.0, 3.0), Modifiers::default());
        assert_eq!(scrolled.await.ok(), Some(false));
    });
}
