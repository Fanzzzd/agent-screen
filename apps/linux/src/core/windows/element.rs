use super::{
    Arc, LinuxDisplay, Map, Result, SwayWindow, Value, atspi, json,
    window_match::verify_click_target_unobstructed,
};
use crate::linux::AtspiRef;
use crate::linux::atspi::{ElementOutcome, LiveElement};
use crate::linux::elements::Outgoing;
use crate::linux::input::{Aim, Aimed, ControlWatch, InputCommand, MouseButton, TaskCancel};
use crate::linux::sway_query::{read_windows_until, read_windows_within};
use agent_screen_model::model::{Placed, Rect};
use agent_screen_model::numbers::{Face, Live, Numbers, Sent, Stale, Stamp, edits};
use anyhow::Context as _;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

pub(crate) use atspi::{NoAnswer, StaleElement};

fn check_target<E: Clone + Eq + std::hash::Hash>(
    nums: &mut Numbers<E>,
    n: usize,
    stamp: &Stamp,
    now: &Live,
) -> Result<(), Stale> {
    nums.check(n, &now.face, now.title.as_deref())?;
    stamp.check(now)
}

/// How long the app and the compositor have to say where an element is. All
/// other input to the display waits meanwhile.
const AIM_PATIENCE: Duration = Duration::from_secs(2);

/// How long the compositor has to show an element's window to an action that
/// the app itself carries out. Other input goes on meanwhile.
const WINDOW_PATIENCE: Duration = Duration::from_secs(2);

/// The last look at a numbered element, taken where its action goes out:
/// after every wait for the app or for other input.
pub(crate) struct Gate {
    display: Arc<LinuxDisplay>,
    control: ControlWatch,
    window: i64,
    element: usize,
    /// As the agent saw it when it asked.
    pub(crate) stamp: Stamp,
}

impl Gate {
    /// For the element numbered `element` in `window`, and where the app
    /// keeps it.
    pub(crate) fn on(
        display: Arc<LinuxDisplay>,
        window: i64,
        element: usize,
    ) -> Result<(Self, AtspiRef)> {
        // Before the numbers: a Takeover from here on ends the action.
        let control = display.input.watch();
        let (target, stamp) = {
            let guard = display.elements.lock();
            let nums = guard.get(&window).ok_or(StaleElement)?;
            (
                nums.get(element).cloned().ok_or(StaleElement)?,
                nums.stamp(element).cloned().ok_or(StaleElement)?,
            )
        };
        let gate = Self {
            display,
            control,
            window,
            element,
            stamp,
        };
        Ok((gate, target))
    }

    async fn window(&self) -> Result<SwayWindow> {
        let sway_socket = self.display.display_env().sway_socket.clone();
        let seen = read_windows_within(sway_socket, WINDOW_PATIENCE, self.control.clone()).await;
        // The Takeover is the reason to give.
        self.in_control()?;
        let windows = seen?;
        self.display.saw_windows(&windows);
        let window = windows.into_iter().find(|w| w.id == self.window);
        Ok(window.ok_or(StaleElement)?)
    }

    /// The element as it is now, with the `face` the app just gave it.
    async fn live(&self, face: Face) -> Result<Live> {
        let title = Some(self.window().await?.title);
        Ok(Live { face, title })
    }

    /// Refuse once the user has taken over since the action began, even if
    /// they have handed back by now. Some numbers outlive that, such as a
    /// named button's.
    fn in_control(&self) -> Result<()> {
        if !self.control.ended() {
            return Ok(());
        }
        if self.display.is_in_takeover() {
            anyhow::bail!(
                "user took over display {} during action; call wait_for_control",
                self.display.id
            );
        }
        Err(StaleElement.into())
    }

    /// Let the action go out if the element still is what the agent saw. One
    /// that does `what` is on its way before any other action can pass, and
    /// before a Takeover can begin. Takeover changes also lock `takeover`
    /// before `elements`.
    pub(crate) fn open(&self, now: &Live, what: Option<Sent>) -> Result<Option<Outgoing>> {
        let _control = self.display.takeover.lock();
        self.in_control()?;
        let mut tables = self.display.elements.lock();
        let nums = tables.get_mut(&self.window).ok_or(StaleElement)?;
        check_target(nums, self.element, &self.stamp, now).map_err(|_| StaleElement)?;
        Ok(what.map(|what| self.display.elements.outgoing(what, Some(self.window))))
    }

    /// Where the app puts the element by now, and its face.
    async fn look(live: &LiveElement, was: &SwayWindow) -> Result<((f64, f64), Face)> {
        let before = live.center(was.content_origin).await;
        let face = live.face().await?;
        let at = live.center(was.content_origin).await?;
        if before? != at {
            anyhow::bail!("the element is moving; read the window again once it stops");
        }
        Ok((at, face))
    }

    /// Where the element is by now, if a click there reaches it. `was` is its
    /// window as the action began. Runs on the input thread, so it waits for
    /// the app and Sway no longer than `AIM_PATIENCE`, nor once `cancel` is set.
    fn aim(
        &self,
        live: &LiveElement,
        was: &SwayWindow,
        app: &Handle,
        cancel: &TaskCancel<'_>,
    ) -> Result<Aimed> {
        let deadline = Instant::now() + AIM_PATIENCE;
        let (at, face) = app.block_on(async {
            tokio::select! {
                biased;
                () = cancel.cancelled() => anyhow::bail!("input command cancelled"),
                seen = tokio::time::timeout_at(deadline.into(), Self::look(live, was)) => {
                    seen.unwrap_or_else(|_| {
                        Err(anyhow::anyhow!(
                            "the app did not say in time where the element is; nothing was clicked"
                        ))
                    })
                }
            }
        })?;
        let windows =
            read_windows_until(&self.display.display_env().sway_socket, deadline, cancel)?;
        self.display.saw_windows(&windows);
        let (width, height) = (self.display.width, self.display.height);
        if !(0.0..f64::from(width)).contains(&at.0) || !(0.0..f64::from(height)).contains(&at.1) {
            anyhow::bail!("the element is off the display");
        }
        verify_click_target_unobstructed(
            &windows,
            self.window,
            was.rect,
            was.content_origin,
            at.0,
            at.1,
        )?;
        let window = windows.into_iter().find(|w| w.id == self.window);
        let now = Live {
            face,
            title: Some(window.ok_or(StaleElement)?.title),
        };
        let out = self.open(&now, Some(Sent::Click(at)))?;
        Ok(Aimed {
            at,
            out: out.ok_or(StaleElement)?,
        })
    }
}

/// Perform an `act_on_element` action on a previously numbered element.
pub(crate) async fn element_action(
    display: Arc<LinuxDisplay>,
    window_id: i64,
    element: usize,
    action: &str,
    value: Option<&str>,
) -> Result<Map<String, Value>> {
    let (gate, target) = Gate::on(display.clone(), window_id, element)?;
    let window = gate.window().await?;

    let live = LiveElement::find(&display.display_env().atspi_address, &window, target).await?;
    let what = Sent::of_action(action, gate.stamp.face(), None);
    let outcome = live
        .perform(action, value, window.content_origin, &|face| {
            Box::pin(async { gate.open(&gate.live(face).await?, what) })
        })
        .await?;
    if edits(action)
        && let Ok(face) = live.face().await
        && let Ok(now) = gate.live(face).await
        && let Some(nums) = display.elements.lock().get_mut(&window_id)
    {
        nums.edited(&gate.stamp.clone().edited(&now));
    }

    let mut out = Map::new();
    match outcome {
        ElementOutcome::Done { note } => {
            out.insert("ok".into(), json!(true));
            if let Some(n) = note {
                out.insert("note".into(), json!(n));
            }
        }
        ElementOutcome::ReadText { text, selected } => {
            out.insert("text".into(), json!(text));
            if let Some(sel) = selected {
                out.insert("selected".into(), json!(sel));
            }
        }
        ElementOutcome::Located(placed) => {
            let (width, height) = (f64::from(display.width), f64::from(display.height));
            let (x, y, wide, high) = window.rect;
            let [x, y, wide, high] = [x, y, wide, high].map(f64::from);
            let shot = placed
                .inside(Rect::new(x, y, wide, high))
                .in_shot(Rect::new(0.0, 0.0, width, height), display.shot_scale())
                .context(Placed::HIDDEN)?;
            out.insert("at".into(), json!(shot.at));
            out.insert("shown".into(), json!(shot.shown));
        }
        ElementOutcome::Click { right } => {
            let button = if right {
                MouseButton::Right
            } else {
                MouseButton::Left
            };
            let app = Handle::current();
            let aim = Aim::new(move |cancel| gate.aim(&live, &window, &app, cancel));
            display
                .input
                .send(InputCommand::GuardedClick { button, aim })
                .await?;
            out.insert("ok".into(), json!(true));
        }
    }
    Ok(out)
}
