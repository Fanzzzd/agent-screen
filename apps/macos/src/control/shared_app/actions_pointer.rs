use super::focus_guard::{FocusGuard, check_around, check_focus};
use super::{Beside, ControlError, ax, beside, blocked, names, note_click, off, unverified};
use crate::core::Core;
use crate::mac::input::Admit;
use crate::mac::shared_app::Hit;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::shared_app::{ClickRoute, Effect, Front, Watch, click_route, effect};
use gpui::{AsyncApp, Entity};
use serde_json::{Value, json};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

/// A click in the agent's window beside the user's. Nothing is posted: a
/// field under the point is picked for `type`, a control pressed.
#[expect(
    clippy::too_many_arguments,
    reason = "shared-app click threads core, display, session, target, and click parameters"
)]
pub(crate) async fn click(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    point: (f64, f64),
    b: Beside,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    admit: Option<Admit>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let n = names(b);
    let why = format!(
        "{app} is the user's front app with their window {user} focused, and a posted click on your window {agent} would make it {app}'s key window and take the user's typing",
        app = n.app,
        user = n.user,
        agent = n.agent,
    );
    if click_route(Front::OtherFocused, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            b.host,
            format!(
                "{why}, so nothing was sent. Beside the user's window only a single left click without modifiers works, through accessibility: it presses the control under the point or picks the text field there for type"
            ),
        ));
    }
    press_at(
        core,
        id,
        initial,
        point,
        b.target,
        why,
        Some(b),
        forwarder,
        admit,
        cx,
    )
    .await
}

/// A click in the agent's window of the user's front app when
/// accessibility didn't say which window has focus. Nothing is posted,
/// as beside the user's window: a press or a picked field through
/// accessibility, or a refusal.
#[expect(
    clippy::too_many_arguments,
    reason = "unverified shared-app click threads core, display, session, and target parameters"
)]
pub(crate) async fn click_unverified(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    point: (f64, f64),
    target: WindowTarget,
    left: bool,
    count: i64,
    modifiers: bool,
    forwarder: &crate::mac::input::Forwarder,
    admit: Option<Admit>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let why = unverified(target, "click");
    if click_route(Front::FocusUnknown, true, left, count, modifiers) == ClickRoute::Refuse {
        return Err(blocked(
            target,
            format!(
                "{why}, so nothing was sent. Until it answers, only a single left click without modifiers works, through accessibility"
            ),
        ));
    }
    press_at(
        core, id, initial, point, target, why, None, forwarder, admit, cx,
    )
    .await
}

/// A click at `point` in `target`'s window through accessibility: a press,
/// or a field picked for type. `why` says why nothing is posted, `check`
/// is the user's window to keep focused. `admit` has the last word on the
/// press.
#[expect(
    clippy::too_many_arguments,
    reason = "press_at threads core, display, target, coordinates, and focus-guard state"
)]
async fn press_at(
    core: &Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    point: (f64, f64),
    target: WindowTarget,
    why: String,
    check: Option<Beside>,
    forwarder: &crate::mac::input::Forwarder,
    admit: Option<Admit>,
    cx: &mut AsyncApp,
) -> Result<Value, ControlError> {
    let live_flag = core.update(cx, |c, _| {
        let Some(lt) = initial.map(|(_, lt)| lt) else {
            return Err(crate::control::agent::ended_during_lifetime_in(
                c, id, initial,
            ));
        };
        c.live_flag(id, lt)
            .ok_or_else(|| crate::control::agent::ended_during_lifetime_in(c, id, initial))
    })?;
    let click = PointerClick {
        core,
        id,
        initial,
        target,
        why: &why,
        forwarder,
        live_flag,
    };
    click.ensure_live(cx)?;
    if forwarder.agent_stopped() {
        return Err(click.stopped_before());
    }
    let (picked, admit) = click.pick(point, check.is_some(), admit, cx).await?;
    let (label, element) = match picked {
        Picked1::Answer(answer) => return Ok(answer),
        Picked1::Press(label, element) => (label, element),
    };
    click.press(&label, element, check, admit, cx).await
}

fn takeover_after(id: DisplayId) -> ControlError {
    ControlError::takeover(format!(
        "the user took over display {id} during the click, and nothing more was sent; the press may already have landed. Call wait_for_control to wait until they hand it back."
    ))
}

enum Picked1 {
    /// A field picked for `type`, said in the reply.
    Answer(Value),
    /// A control to press: its label and element.
    Press(String, ax::Sendable),
}

struct PointerClick<'a> {
    core: &'a Entity<Core>,
    id: DisplayId,
    initial: Option<crate::model::Lifetime>,
    target: WindowTarget,
    why: &'a str,
    forwarder: &'a crate::mac::input::Forwarder,
    live_flag: Arc<std::sync::atomic::AtomicBool>,
}

impl PointerClick<'_> {
    fn stopped_before(&self) -> ControlError {
        ControlError::takeover(format!(
            "the user took over display {} during the click, and nothing was sent. Call wait_for_control to wait until they hand it back.",
            self.id
        ))
        .with_sent(false)
    }

    fn stopped_after(&self) -> ControlError {
        takeover_after(self.id)
    }

    fn ensure_live(&self, cx: &AsyncApp) -> Result<(), ControlError> {
        let (id, initial) = (self.id, self.initial);
        self.core.read_with(cx, |c, _| {
            crate::control::agent::still_live_in(c, id, initial)?;
            if c.displays.get(id).is_some_and(|d| d.takeover) {
                return Err(self.stopped_before());
            }
            Ok(())
        })
    }

    async fn pick(
        &self,
        point: (f64, f64),
        focus_known: bool,
        admit: Option<Admit>,
        cx: &mut AsyncApp,
    ) -> Result<(Picked1, Option<Admit>), ControlError> {
        let (id, target, why) = (self.id, self.target, self.why);
        let (hit, admitted, admit) = off(cx, move || {
            let hit = match beside::hit(target, point) {
                Hit::Text(e) => Ok((Use::Text, beside::label(&e), ax::Sendable(e))),
                Hit::Press(e) => Ok((Use::Press, beside::label(&e), ax::Sendable(e))),
                Hit::Menu(e) => Ok((
                    Use::Menu(beside::menu_refusal(&e)),
                    beside::label(&e),
                    ax::Sendable(e),
                )),
                Hit::Nothing(role, actions) => Err(Some((role, actions))),
                Hit::Unknown => Err(None),
            };
            // The lookup can wait on the app: what it found counts only if
            // the click may still go in.
            let admitted = admit.as_ref().is_none_or(|admit| admit());
            (hit, admitted, admit)
        })
        .await;
        self.ensure_live(cx)?;
        if !admitted {
            return Err(ControlError::failed(format!(
                "{why}, so no click was posted, and what is under the point changed as accessibility looked it up: nothing was sent. Take a screenshot and try again"
            )));
        }
        let (kind, label, element) = match hit {
            Ok(found) => found,
            Err(role) => {
                let there = role.map_or_else(
                    || "accessibility names nothing there".to_string(),
                    |(r, actions)| {
                        let actions = if actions.is_empty() {
                            "no actions".to_string()
                        } else {
                            actions.join(", ")
                        };
                        format!("the element there is {r} with {actions}, and nothing it sits in takes AXPress")
                    },
                );
                return Err(blocked(
                    target,
                    format!(
                        "{why}, so nothing was sent; and nothing under the point takes a press or text through accessibility ({there})"
                    ),
                ));
            }
        };
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        note_click(id, target, point, Some(element.get().clone()));
        match kind {
            Use::Text => {
                let next = if focus_known {
                    "type puts text into it through accessibility, with no key events, at the end of its text or over what cmd+a selected."
                } else {
                    "type and keys stay refused until Accessibility says which window has focus: retry after a moment, or use act_on_element set_value on the field."
                };
                let answer = Picked1::Answer(json!({
                    "windowId": target.window_id,
                    "route": "accessibility",
                    "note": format!("{why}, so no click was posted. The text field \"{label}\" under the point is picked: {next}"),
                }));
                Ok((answer, admit))
            }
            Use::Menu(refusal) => Err(blocked(
                target,
                format!("{why}, so no click was posted. {refusal}"),
            )),
            Use::Press => Ok((Picked1::Press(label, element), admit)),
        }
    }

    async fn watch_before(
        &self,
        element: &ax::Sendable,
        cx: &mut AsyncApp,
    ) -> Result<Option<(Watcher, Watch)>, ControlError> {
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        let watched = if press_check() {
            let w = Watcher::new(self.id, self.target, element, cx).await;
            if self.forwarder.agent_stopped() {
                return Err(self.stopped_before());
            }
            let before = w.read(true, true, cx).await;
            Some((w, before))
        } else {
            None
        };
        self.ensure_live(cx)?;
        if self.forwarder.agent_stopped() {
            return Err(self.stopped_before());
        }
        Ok(watched)
    }

    async fn press(
        &self,
        label: &str,
        element: ax::Sendable,
        check: Option<Beside>,
        admit: Option<Admit>,
        cx: &mut AsyncApp,
    ) -> Result<Value, ControlError> {
        let (core, id, initial, target, why, forwarder) = (
            self.core,
            self.id,
            self.initial,
            self.target,
            self.why,
            self.forwarder,
        );
        let live_flag = &self.live_flag;
        let listed = {
            let e = ax::Sendable(element.get().clone());
            off(cx, move || {
                ax::actions(e.get()).iter().any(|a| a == "AXPress")
            })
            .await
        };
        self.ensure_live(cx)?;
        // An element found only by its role (`press_anyway`) may ignore the
        // press: Dia lists no `AXPress` on a page's elements and ignores every
        // press (#219). The agent couldn't tell whether it acted, and a retry
        // could submit twice. Such a click waits in the Input Queue for the app
        // to leave the front, and then goes in as a posted click.
        if !listed {
            return Err(blocked(
                target,
                format!(
                    "{why}, so nothing was sent; and \"{label}\" under the point lists no accessibility press, as the elements of a page in Dia don't, so a press there would do nothing"
                ),
            ));
        }
        let started = Instant::now();
        let (watcher, before) = match self.watch_before(&element, cx).await? {
            Some((w, before)) => (Some(w), Some(before)),
            None => (None, None),
        };
        let read = started.elapsed();
        // Capture live user focus AFTER acquiring the App Turn right before
        // `AXPress` (and after Watcher::new + baseline read) so neither watch
        // setup nor an App Turn wait can separate capture from the press, while
        // aborting before mutating Accessibility if Takeover has started.
        let stop_check = forwarder.clone();
        let live_check = live_flag.clone();
        let (pressed, guard) = off(cx, move || {
            if !live_check.load(Ordering::Acquire) || stop_check.agent_stopped() {
                return (None, None);
            }
            let mut guard = None;
            let pressed = ax::action_result_if(element.get(), "AXPress", || {
                if !live_check.load(Ordering::Acquire) || stop_check.agent_stopped() {
                    return false;
                }
                if admit.is_some_and(|admit| !admit()) {
                    return false;
                }
                guard = check.map(FocusGuard::capture);
                live_check.load(Ordering::Acquire) && !stop_check.agent_stopped()
            });
            (pressed, guard)
        })
        .await;
        let pressed = if let Some(action) = pressed {
            action
        } else {
            self.ensure_live(cx)?;
            if forwarder.agent_stopped() {
                return Err(self.stopped_before());
            }
            if !live_flag.load(Ordering::Acquire) {
                return Err(core.read_with(cx, |c, _| {
                    crate::control::agent::ended_during_lifetime_in(c, id, initial)
                }));
            }
            ax::Action::NotTaken
        };
        if pressed == ax::Action::NotTaken {
            return Err(blocked(
                target,
                format!(
                    "{why}, so nothing was posted, and \"{label}\" under the point refused an accessibility press"
                ),
            ));
        }
        // The press went in: what follows it stops only for a Takeover.
        let forwarder = &forwarder.once_sent();
        let what_pressed = format!("The press on \"{label}\"");
        let watch = match (&watcher, before) {
            (Some(w), Some(before)) => Some(w.after(before, forwarder, cx)),
            _ => None,
        };
        let seen = match check_around(
            || async {
                if forwarder.agent_stopped() {
                    return Err(self.stopped_after());
                }
                match &guard {
                    Some(g) => {
                        check_focus(g, &what_pressed, forwarder, move || takeover_after(id), cx)
                            .await
                    }
                    None => Ok(()),
                }
            },
            watch,
        )
        .await?
        {
            Some(Ok(seen)) => seen,
            Some(Err(())) => return Err(self.stopped_after()),
            None => Effect::Unknown,
        };
        if forwarder.agent_stopped() {
            return Err(self.stopped_after());
        }
        tracing::info!(
            "shared app: press on {label:?}: {seen:?}, before {} ms, all {} ms",
            read.as_millis(),
            started.elapsed().as_millis()
        );
        let what = format!(
            "{why}, so the click went to \"{label}\" as an accessibility press, not a posted click"
        );
        let (note, changed) = outcome(&what, pressed, seen)?;
        Ok(json!({
            "windowId": target.window_id,
            "route": "accessibility",
            "note": note,
            "changed": changed,
        }))
    }
}

/// What a click beside the user's window found under the point.
enum Use {
    Text,
    Press,
    /// A control whose press opens a menu, and why it isn't pressed.
    Menu(String),
}

/// Whether a press beside the user's window is checked for its effect:
/// off only through `debugPressCheck`, to time the check.
static PRESS_CHECK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub(crate) fn set_press_check(on: bool) {
    PRESS_CHECK.store(on, Ordering::Relaxed);
}

pub(super) fn press_check() -> bool {
    PRESS_CHECK.load(Ordering::Relaxed)
}

/// How long a press gets to show an effect.
const EFFECT_WAIT: Duration = Duration::from_millis(600);

/// Where a press's effect is read: the display's change counter, when it
/// runs, the app's windows on Agent Displays, and the page.
pub(super) struct Watcher {
    _count_hold: crate::control::agent::ChangeCountHold,
    display: Option<Arc<crate::mac::capture::Latest>>,
    pid: i32,
    window: u32,
    page: Option<beside::Page>,
}

impl Watcher {
    pub(super) async fn new(
        id: DisplayId,
        target: WindowTarget,
        pressed: &ax::Sendable,
        cx: &AsyncApp,
    ) -> Self {
        let count_hold = crate::control::agent::hold_change_counting(id);
        let display = crate::control::ui_bridge::stream_latest(id, cx);
        let pressed = ax::Sendable(pressed.get().clone());
        let page = off(cx, move || beside::page(target, pressed.get())).await;
        Self {
            _count_hold: count_hold,
            display,
            pid: target.pid,
            window: target.window_id,
            page,
        }
    }

    /// What the display, the app's windows and, with `page`, the page
    /// show now. `wait` gives the display's counter a moment to compare
    /// its first frame, as when its stream just started for this action.
    pub(super) async fn read(&self, wait: bool, page: bool, cx: &AsyncApp) -> Watch {
        let started = Instant::now();
        let counted = || self.display.as_ref().and_then(|d| d.counted());
        let mut changes = counted();
        // Only a counter that runs gets its first frame soon.
        let counting = self.display.as_ref().is_some_and(|d| d.counting());
        while wait
            && changes.is_none()
            && counting
            && started.elapsed() < Duration::from_millis(300)
        {
            cx.background_executor()
                .timer(Duration::from_millis(30))
                .await;
            changes = counted();
        }
        let pid = self.pid;
        let read = self.page.clone();
        let window = self.window;
        let (windows, quick, focus, page) = off(cx, move || {
            let quick = read.as_ref().map(beside::quick_digest);
            let focus = read
                .as_ref()
                .and_then(|p| beside::focus_digest(p, pid, window));
            let started = Instant::now();
            let page = read.filter(|_| page).map(|p| beside::page_digest(&p));
            if page.is_some() {
                tracing::info!(
                    "shared app: page read in {} ms",
                    started.elapsed().as_millis()
                );
            }
            (Some(beside::agent_windows(pid)), quick, focus, page)
        })
        .await;
        Watch {
            display_changes: changes,
            windows,
            quick,
            focus,
            page,
        }
    }

    /// Watch for the press's effect, up to `EFFECT_WAIT`: the cheap
    /// signals every 50 ms, the whole page once at the end. Returns `Err(())`
    /// if Takeover starts while polling.
    pub(super) async fn after(
        &self,
        before: Watch,
        forwarder: &crate::mac::input::Forwarder,
        cx: &AsyncApp,
    ) -> Result<Effect, ()> {
        let started = Instant::now();
        loop {
            if forwarder.agent_stopped() {
                return Err(());
            }
            let last = started.elapsed() >= EFFECT_WAIT;
            let now = self.read(false, last, cx).await;
            if forwarder.agent_stopped() {
                return Err(());
            }
            let seen = effect(before, now);
            if seen == Effect::Seen {
                tracing::info!("shared app: a press changed {before:?} to {now:?}");
            }
            if seen == Effect::Seen || last {
                return Ok(seen);
            }
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
        }
    }
}

/// The answer to a press beside the user's window, by what the app
/// answered and what changed after: a note, and whether anything changed,
/// None when that couldn't be read. `what` says where the press went. A
/// press that ran succeeds whether or not anything changed, since a
/// button can act without showing it, as a request or a download does;
/// one the app answered with an error fails unless something changed.
pub(super) fn outcome(
    what: &str,
    pressed: ax::Action,
    seen: Effect,
) -> Result<(String, Option<bool>), ControlError> {
    let wait = EFFECT_WAIT.as_millis();
    let error = match pressed {
        ax::Action::Unsure(error) => Some(error),
        _ => None,
    };
    match (seen, error) {
        (Effect::Seen, None) => Ok((
            format!(
                "{what}. The window changed after it. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::Seen, Some(error)) => Ok((
            format!(
                "{what}. The app answered with an error ({error:?}), but the window changed after it, so the press ran. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            Some(true),
        )),
        (Effect::NoneSeen, None) => Ok((
            format!(
                "{what}. The press ran, but nothing on the page, your display or the app's windows changed within {wait} ms. The page may have ignored it, as a link whose page cancels its click does, or acted without showing it, as a request or a download. Take a screenshot before pressing again."
            ),
            Some(false),
        )),
        (Effect::Unknown, None) => Ok((
            format!(
                "{what}. Accessibility didn't show the window's contents before and after, so Agent Screen can't say whether the press did anything: take a screenshot to check. A press in Chrome gives the page trusted pointer, mouse and click events, as a click does; another app may send its page only a click."
            ),
            None,
        )),
        (Effect::NoneSeen | Effect::Unknown, Some(error)) => Err(ControlError::failed(format!(
            "{what}, but the app answered with an error ({error:?}) and nothing in the window was seen to change within {wait} ms, so the press may not have run. Take a screenshot to check before you press again."
        ))),
    }
}
