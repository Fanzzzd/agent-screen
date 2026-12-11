use super::forwarder::Forwarder;
use super::stamping::WHEEL_GAP;
use super::{Button, Clicked, PRESS_DELAY_MS, PopupClosed, Sent, flags};
use crate::keychord::Modifiers;
use crate::model::WindowTarget;
use agent_screen_model::scroll::wheel_chunks;
use objc2_core_graphics::CGEventFlags;
use std::thread;
use std::time::Duration;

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
    /// showed at `at`, each press goes out only if it hits that window
    /// (`open_menu::press_reaches`): one that closed since gets nothing,
    /// and neither does the window under it (#348).
    #[expect(
        clippy::too_many_arguments,
        reason = "click_in forwards target, coordinates, button, click count, and modifier flags"
    )]
    pub async fn click_in(
        &self,
        at: (f64, f64),
        button: Button,
        count: i64,
        m: Modifiers,
        own: Option<Vec<u32>>,
        check_front: bool,
        aim: Option<u32>,
    ) -> Clicked {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            w.expect = own;
            w.check_front = check_front;
            w.aim = aim;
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
                if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    stopped_now = true;
                    break;
                }
                // A double click on Close takes the window away after the
                // first click; the first hit is the answer.
                let Some(down) = w.mouse_down(at, button, index, flags(m)) else {
                    break;
                };
                hit.get_or_insert(down);
                thread::sleep(Duration::from_millis(30));
                w.mouse_up(at, button, index, flags(m));
                if index < count {
                    thread::sleep(Duration::from_millis(80));
                }
            }
            w.expect = None;
            w.check_front = false;
            w.aim = None;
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
    /// sent.
    pub async fn drag(
        &self,
        from: (f64, f64),
        to: (f64, f64),
        m: Modifiers,
        aim: Option<u32>,
    ) -> Result<Sent, PopupClosed> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // A takeover since the agent asked: nothing is pressed. The
            // caller reads `agent_stopped`.
            if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(Sent::Nowhere);
            }
            w.aim = aim;
            w.closed = false;
            let pressed = w.mouse_down(from, Button::Left, 1, flags(m));
            w.aim = None;
            if std::mem::take(&mut w.closed) {
                return Err(PopupClosed);
            }
            if pressed.is_none() {
                return Ok(Sent::Nowhere);
            }
            thread::sleep(Duration::from_millis(100));
            const STEPS: i32 = 20;
            for step in 1..=STEPS {
                let t = step as f64 / STEPS as f64;
                let at = (from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
                w.mouse_dragged(at, Button::Left, flags(m));
                // The user took over: let go where the pointer is, short of
                // the drop the agent was heading for. Checked after a move,
                // so the release is at least a step away from the source,
                // though still inside a large one.
                if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    w.mouse_up(at, Button::Left, 1, flags(m));
                    return Ok(Sent::Stopped(at));
                }
                thread::sleep(Duration::from_millis(16));
            }
            thread::sleep(Duration::from_millis(100));
            w.mouse_up(to, Button::Left, 1, flags(m));
            Ok(Sent::All)
        })
        .await
        .unwrap_or(Ok(Sent::Nowhere))
    }

    /// Half a click, for drags an agent drives step by step. The window hit
    /// by the press, or None when there is nothing under the point.
    ///
    /// A press aimed at a pop-up (`aim`, as for `click_in`) goes out only
    /// onto that pop-up: `Err` when it was no longer at the point, and
    /// nothing was sent.
    pub async fn button(
        &self,
        at: (f64, f64),
        down: bool,
        m: Modifiers,
        aim: Option<u32>,
    ) -> Result<Option<WindowTarget>, PopupClosed> {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            // A takeover since the agent asked: its press must not land
            // after the release the takeover sent.
            if down && stopped.load(std::sync::atomic::Ordering::Relaxed) {
                return Ok(None);
            }
            if down {
                w.aim = aim;
                w.closed = false;
                let hit = w.mouse_down(at, Button::Left, 1, flags(m));
                w.aim = None;
                if std::mem::take(&mut w.closed) {
                    return Err(PopupClosed);
                }
                if let Some(g) = &mut w.gesture {
                    g.agent = true;
                }
                Ok(hit)
            } else {
                let target = w.gesture.as_ref().map(|g| g.target);
                w.mouse_up(at, Button::Left, 1, flags(m));
                Ok(target)
            }
        })
        .await
        .unwrap_or(Ok(None))
    }

    /// The agent moves the pointer: a drag while it holds the button down.
    pub async fn move_to(&self, to: (f64, f64)) {
        self.run(move |w| {
            if w.gesture.as_ref().is_some_and(|g| g.agent) {
                w.mouse_dragged(to, Button::Left, CGEventFlags::empty());
            } else {
                w.mouse_moved(to, CGEventFlags::empty());
            }
        })
        .await;
    }

    /// Wheel clicks as a wheel sends them: a few lines per event, a frame
    /// apart. Chrome scrolls at most a page for one event, so 800 clicks in
    /// one event moved a long list no further than 3 (#104).
    pub async fn wheel(&self, at: (f64, f64), delta: (f64, f64), m: Modifiers) {
        let stopped = self.stopped.clone();
        self.run(move |w| {
            for (i, step) in wheel_chunks(delta).into_iter().enumerate() {
                if stopped.load(std::sync::atomic::Ordering::Relaxed) {
                    return;
                }
                if i > 0 {
                    thread::sleep(WHEEL_GAP);
                }
                w.scroll(at, step, false, 0, 0, flags(m));
            }
        })
        .await;
    }
}
