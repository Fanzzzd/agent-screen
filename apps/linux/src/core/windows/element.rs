use super::{
    Arc, LinuxDisplay, Map, Result, SwayWindow, Value, atspi, json,
    window_match::verify_click_target_unobstructed,
};
use crate::linux::atspi::{ElementOutcome, LiveElement};
use crate::linux::elements::Outgoing;
use crate::linux::input::{Aim, Aimed, InputCommand, MouseButton, TaskCancel};
use crate::linux::sway_query::read_windows_until;
use agent_screen_model::numbers::{Face, Live, Numbers, Sent, Stale, Stamp, edits};
use std::path::PathBuf;
use std::time::{Duration, Instant};
use tokio::runtime::Handle;

pub(crate) use atspi::StaleElement;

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

/// The last look at a numbered element, taken where its action goes out:
/// after every wait for the app or for other input.
#[derive(Clone)]
struct Gate {
    display: Arc<LinuxDisplay>,
    /// Kept here because others hold the compositor's lock while they wait
    /// for Sway.
    sway_socket: PathBuf,
    window: i64,
    element: usize,
    /// As the agent saw it when it asked.
    stamp: Stamp,
}

impl Gate {
    fn window(&self) -> Result<SwayWindow> {
        let mut windows = self.display.windows()?.into_iter();
        Ok(windows.find(|w| w.id == self.window).ok_or(StaleElement)?)
    }

    fn taken(&self) -> Result<()> {
        if self.display.is_in_takeover() {
            anyhow::bail!(
                "user took over display {} during action; call wait_for_control",
                self.display.id
            );
        }
        Ok(())
    }

    /// Let the action go out if the element still is what the agent saw. One
    /// that does `what` is on its way before any other action can pass.
    fn open(&self, now: &Live, what: Option<Sent>) -> Result<Option<Outgoing>> {
        self.taken()?;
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
        let windows = read_windows_until(&self.sway_socket, deadline, cancel)?;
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
    let (target, stamp) = {
        let guard = display.elements.lock();
        let nums = guard.get(&window_id).ok_or(StaleElement)?;
        (
            nums.get(element).cloned().ok_or(StaleElement)?,
            nums.stamp(element).cloned().ok_or(StaleElement)?,
        )
    };
    let env = display.display_env();
    let gate = Gate {
        display: display.clone(),
        sway_socket: env.sway_socket,
        window: window_id,
        element,
        stamp,
    };
    let asked = gate.clone();
    let window = tokio::task::spawn_blocking(move || asked.window()).await??;
    gate.taken()?;

    let live = LiveElement::find(&env.atspi_address, &window, target).await?;
    let now = |face: Face| {
        let title = Some(gate.window()?.title);
        Ok::<_, anyhow::Error>(Live { face, title })
    };
    let what = Sent::of_action(action, gate.stamp.face(), None);
    let outcome = live
        .perform(action, value, &|face| gate.open(&now(face)?, what))
        .await?;
    if edits(action)
        && let Ok(face) = live.face().await
        && let Ok(now) = now(face)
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
