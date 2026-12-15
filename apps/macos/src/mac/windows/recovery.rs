use super::lanes::NOW_ON_SCREEN;
use super::presence::physically_on_display;
use super::restore::{put_back, run_undo};
use crate::mac::{ax, cg};
use crate::model::{DisplayId, Rect, WindowTarget};
use agent_screen_model::bring_out;
use agent_screen_model::bring_out::{AppState, OtherWindow, Plan, Refusal, Step, Undo};
use objc2_application_services::AXUIElement;

/// The app of `target` as the rules for bringing a window out read it
/// (`agent_screen_model::bring_out`): whether it is hidden or in front,
/// and every other window of it, at any level and size. `leaving`, the
/// bounds of the Agent Display the window is on, when it goes back: a
/// window on screen there is beside it, not on the user's screens.
/// Blocking.
pub(crate) fn app_state(target: WindowTarget, leaving: Option<Rect>) -> AppState {
    let pid = target.pid;
    let on = cg::on_screen_ids();
    let listed = ax::windows_minimized(pid);
    let displays: Vec<Rect> = cg::active_displays()
        .into_iter()
        .filter(|d| !cg::is_closet(*d))
        .map(cg::display_bounds)
        .collect();
    let others = cg::windows_of(pid)
        .into_iter()
        .filter(|w| w.target.window_id != target.window_id)
        .map(|w| {
            let id = w.target.window_id;
            let on_screen = on.contains(&id);
            let beside = on_screen && leaving.is_some_and(|d| d.contains(w.bounds.mid()));
            let menu_extra = bring_out::is_menu_extra(w.layer, w.bounds, &displays);
            let minimized = listed.iter().find(|(l, _)| *l == id).map(|(_, m)| *m);
            OtherWindow {
                on_screen,
                listed: minimized.is_some(),
                minimized: minimized.unwrap_or(false),
                // Asked only when nothing else tells.
                spaces: if on_screen || minimized.is_some() {
                    1
                } else {
                    cg::space_count(id)
                },
                beside,
                menu_extra,
            }
        })
        .collect();
    AppState {
        hidden: crate::mac::app::is_hidden(pid),
        active: crate::mac::app::is_active(pid),
        others,
    }
}

/// Bring a window that isn't on the user's screen onto `display` without
/// drawing it there (`bring_out::plan`, #221, #413). Minimized, of an app in
/// the background with nothing else to see: the app hides, the window leaves
/// the Dock and moves onto the display while hidden, and the app shows
/// again. Minimized beside other windows of a background app: its frame
/// moves onto the display while it is in the Dock, and it comes out there.
/// Of an app the user hid with no other window to show: it leaves the Dock
/// if it is there and moves while the app is hidden, then the app shows,
/// and only that window appears, on the display. Refused, with nothing
/// changed, when the plan refuses; a failure undoes every step, so the
/// window is left as the user left it. The frame it had in the Dock, to put
/// it back there, when it came from the Dock. Stops before any step once
/// `still_valid()` turns false (the display ended or a Takeover started).
/// With `require_off_screen`, a window that came onto the user's screen
/// while it was looked at stays there (`NOW_ON_SCREEN`). Blocking.
pub(crate) fn bring_out_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<Option<Rect>, String> {
    if !still_valid() {
        return Err("the display ended".into());
    }
    let bounds = cg::display_bounds(display);
    let pid = target.pid;
    let window = ax::window_element(target).ok_or(
        "its window is on another macOS Space, or closed, where Accessibility can't reach it",
    )?;
    if !still_valid() {
        return Err("the display ended".into());
    }
    let minimized = ax::is_minimized(&window);
    let state = app_state(target, None);
    tracing::info!(
        "bringing out window {} of pid {pid}: minimized {minimized}, app hidden {}, in front {}, other windows {:?}",
        target.window_id,
        state.hidden,
        state.active,
        state.others
    );
    let plan = bring_out::plan(minimized, &state).map_err(|r| r.reason().to_string())?;
    let home = ax::frame(&window).ok_or("Accessibility doesn't give its frame")?;
    // The last read before the first step: the user may have switched to
    // it, or the display may have ended / entered Takeover.
    if !still_valid() {
        return Err("the display ended".into());
    }
    if minimized && !state.hidden && crate::mac::app::is_active(pid) {
        return Err(Refusal::AppInFront.reason().into());
    }
    if require_off_screen
        && cg::on_screen_ids().contains(&target.window_id)
        && !physically_on_display(display, target)
    {
        return Err(NOW_ON_SCREEN.into());
    }
    tracing::info!("bring_out: window {} by {plan:?}", target.window_id);
    match plan {
        Plan::HideFirst => {
            let mut reached = None;
            let out = bring_out_steps_if(target, &window, bounds, &mut reached, still_valid);
            if let Err(error) = &out {
                tracing::info!(
                    "bring_out: window {} failed after {reached:?}: {error}; undoing",
                    target.window_id
                );
                // Once shown, it is on the display.
                let leaving = (reached == Some(Step::Shown)).then_some(bounds);
                let undo = bring_out::undo(reached, &app_state(target, leaving));
                run_undo(target, &window, home, &undo, Some(bounds));
            }
            out.map(|()| Some(home))
        }
        Plan::WhileHidden { minimized } => {
            let mut shown = false;
            let out =
                while_hidden_steps_if(target, &window, bounds, minimized, &mut shown, still_valid);
            if let Err(error) = &out {
                tracing::info!(
                    "bring_out: hidden app's window {} failed (shown {shown}): {error}; undoing",
                    target.window_id
                );
                let undo = bring_out::undo_while_hidden(minimized, shown);
                run_undo(target, &window, home, &undo, Some(bounds));
            }
            out.map(|()| minimized.then_some(home))
        }
        Plan::InPlace => {
            let out = in_place_steps_if(target, &window, bounds, still_valid);
            if let Err(error) = &out {
                tracing::info!(
                    "bring_out: window {} failed in place: {error}; undoing",
                    target.window_id
                );
                run_undo(
                    target,
                    &window,
                    home,
                    &[Undo::Minimize, Undo::RestoreFrame],
                    Some(bounds),
                );
            }
            out.map(|()| Some(home))
        }
    }
}

/// `Plan::WhileHidden`: the window leaves the Dock if it is there and moves
/// onto the display while its app stays hidden, then the app shows. `shown`
/// turns true once the app was asked to show. Blocking.
fn while_hidden_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    minimized: bool,
    shown: &mut bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    let pid = target.pid;
    if minimized {
        match ax::set_minimized_if(window, false, still_valid) {
            None => return Err("the display ended".into()),
            Some(false) => return Err("the app didn't take it out of the Dock".into()),
            Some(true) => {}
        }
        if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
            if !still_valid() {
                return Err("the display ended".into());
            }
            return Err("the app didn't take it out of the Dock".into());
        }
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    let frame = ax::frame(window);
    if !frame.is_some_and(|f| bounds.contains(f.mid())) {
        return Err(format!(
            "it didn't move onto the display while its app was hidden; Accessibility says its frame is {frame:?}"
        ));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *shown = true;
    if !crate::mac::app::unhide_if(pid, still_valid) {
        return Err("the display ended".into());
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    if !wait_for_ms_if(300, on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        let _ = ax::perform_if(window, "AXRaise", still_valid);
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come back on screen".into());
    }
    // An app may put a shown window back where it was: once more onto the
    // display.
    if !ax::frame(window).is_some_and(|f| bounds.contains(f.mid())) {
        ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// `Plan::InPlace`: the window's frame moves onto the display while it is in
/// the Dock, then it comes out there, so the Dock's restore plays toward the
/// Agent Display and the app's other windows stay as they are. Blocking.
fn in_place_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    // Most apps take a frame for a minimized window, which it gets once
    // out of the Dock; one that doesn't is moved right after.
    if let Err(error) = ax::move_element_into_if(window, bounds, still_valid) {
        tracing::debug!("recover minimized: frame before restore: {error:?}");
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    match ax::set_minimized_if(window, false, still_valid) {
        None => return Err("the display ended".into()),
        Some(false) => return Err("the app didn't take it out of the Dock".into()),
        Some(true) => {}
    }
    if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("the app didn't take it out of the Dock".into());
    }
    if !ax::frame(window).is_some_and(|f| bounds.contains(f.mid())) {
        ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    // A background app takes the window out of the Dock without ordering
    // it in: a raise orders it in, on the display, and activates nothing.
    if !wait_for_ms_if(400, on_screen, still_valid) && still_valid() {
        let raised = ax::perform(window, "AXRaise");
        tracing::info!(
            "bring_out: window {} not on screen after leaving the Dock; raised: {raised}",
            target.window_id
        );
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come out on screen".into());
    }
    Ok(())
}

/// Bring a window on another macOS Space onto `display`'s Space, as the
/// window server's bridged move does, without switching the user's Space
/// (#413), then onto the display. The Space is the one the display shows
/// (`spaces::target_space`): matched by UUID, or the one "Main" entry while
/// the displays share one Space, and never a fullscreen Space or one an app
/// made. A window that doesn't come on screen there is one its app keeps
/// closed, as WeChat's dead login window; it goes back to the Space and
/// frame it had, as does one that can't be moved onto the display or whose
/// display ended meanwhile; its claim goes then too, as the move onto the
/// display claims it before it can fail. With `require_off_screen`, a
/// window that came onto the user's screen while it was looked at stays
/// there (`NOW_ON_SCREEN`). The Space it came from, when it left one, and
/// the frame it had there. Blocking.
pub(crate) fn from_other_space_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<(Option<u64>, Option<Rect>), String> {
    let window = target.window_id;
    let uuid = cg::display_uuid(display).ok_or("the display has no Spaces list entry")?;
    let all = cg::display_spaces().ok_or("macOS didn't say which Space the display shows")?;
    let space = agent_screen_model::spaces::target_space(&all, &uuid).ok_or(
        "the display shows a fullscreen Space now, or macOS doesn't list it: the window stays where it is",
    )?;
    let before = cg::window_spaces(window).unwrap_or_default();
    let back = before.first().copied().filter(|&s| s != space);
    let frame_before = cg::window_bounds(window);
    if !still_valid() {
        return Err("the display ended".into());
    }
    if require_off_screen
        && cg::on_screen_ids().contains(&window)
        && !physically_on_display(display, target)
    {
        return Err(NOW_ON_SCREEN.into());
    }
    let display_id = display;
    tracing::info!(
        "recover: window {window} from Spaces {before:?} to Space {space} of display {display_id}"
    );
    if !cg::move_window_to_space(window, space) {
        return Err("this macOS can't move another app's window between Spaces".into());
    }
    // Back to the Space and frame it had, after a failed step.
    let roll_back = |moved: bool| {
        if moved
            && let Some(frame) = frame_before
            && let Err(e) = ax::set_frame(target, frame)
        {
            tracing::info!("recover: window {window}'s frame not restored: {e:?}");
        }
        if let Some(back) = back {
            let ok = cg::move_window_to_space(window, back);
            tracing::info!("recover: window {window} back to Space {back}: {ok}");
        }
        // The move onto the display claimed it before it could fail: off
        // the Agent Displays again, it is no longer theirs.
        if moved {
            crate::mac::claims::release_once_off(window, false);
        }
    };
    let on_screen = || cg::on_screen_ids().contains(&window);
    if !wait_for_ms_if(800, on_screen, still_valid) {
        roll_back(false);
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err(
            "it didn't come on screen on the display's Space: its app keeps it closed".into(),
        );
    }
    // On the display's Space it stands at its old frame: onto the display
    // at once.
    let bounds = cg::display_bounds(display);
    if let Err(e) = ax::move_into_if(target, bounds, still_valid) {
        roll_back(true);
        return Err(e.to_string());
    }
    if !still_valid() {
        roll_back(true);
        return Err("the display ended".into());
    }
    Ok((back, back.and(frame_before)))
}

/// What `recover_if` changed to bring a window onto a display, so it can
/// be undone, or remembered for the window's way home.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Recovered {
    /// The frame it had in the Dock, when it came from there.
    pub docked: Option<Rect>,
    /// The macOS Space it came from, when it moved from another one.
    pub space: Option<u64>,
    /// The frame it had on that Space.
    pub space_frame: Option<Rect>,
}

impl Recovered {
    /// Put the window back where the recovery found it: into the Dock, or
    /// onto the Space it came from. Blocking.
    pub(crate) fn undo(self, target: WindowTarget) {
        if let Some(home) = self.docked
            && let Err(e) = put_back(target, home)
        {
            tracing::warn!("window {}: {e}", target.window_id);
        }
        if let Some(space) = self.space {
            if let Some(frame) = self.space_frame
                && let Err(e) = ax::set_frame(target, frame)
            {
                tracing::info!("window {}'s frame not restored: {e:?}", target.window_id);
            }
            let ok = cg::move_window_to_space(target.window_id, space);
            tracing::info!("window {} back to Space {space}: {ok}", target.window_id);
            // Off the Agent Displays again, it is no longer theirs; one still
            // on one keeps its claim.
            crate::mac::claims::release_once_off(target.window_id, false);
        }
    }
}

/// Bring a window that isn't on the user's screen onto `display` for an
/// agent's recovery (ADR 0007): minimized or hidden with its app, it comes
/// out unseen (`bring_out_if`); on another Space, it moves to the display's
/// Space (`from_other_space_if`). With `require_off_screen`, a window that
/// came onto the user's screen meanwhile stays there (`NOW_ON_SCREEN`).
/// What changed, to undo it. Blocking.
pub(crate) fn recover_if(
    target: WindowTarget,
    display: DisplayId,
    require_off_screen: bool,
    still_valid: &dyn Fn() -> bool,
) -> Result<Recovered, String> {
    let hidden = crate::mac::app::is_hidden(target.pid);
    let minimized = ax::window_element(target).map(|w| ax::is_minimized(&w));
    match minimized {
        Some(minimized) if hidden || minimized => {
            bring_out_if(target, display, require_off_screen, still_valid).map(|docked| Recovered {
                docked,
                ..Recovered::default()
            })
        }
        None if hidden => Err(Refusal::AppHidden.reason().into()),
        _ => from_other_space_if(target, display, require_off_screen, still_valid).map(
            |(space, space_frame)| Recovered {
                docked: None,
                space,
                space_frame,
            },
        ),
    }
}

/// The steps of `bring_out`, each recorded in `reached` before it is
/// tried: an app may apply one after its call failed or timed out. Re-checks
/// `still_valid()` before every OS/AX mutation and during every wait so an
/// ended display or Takeover never moves or raises the window.
fn bring_out_steps_if(
    target: WindowTarget,
    window: &AXUIElement,
    bounds: Rect,
    reached: &mut Option<Step>,
    still_valid: &dyn Fn() -> bool,
) -> Result<(), String> {
    let pid = target.pid;
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::HidApp);
    crate::mac::app::hide(pid);
    if !wait_for_if(|| crate::mac::app::is_hidden(pid), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("its app didn't hide, so taking it out of the Dock would show".into());
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::LeftDock);
    match ax::set_minimized_if(window, false, still_valid) {
        None => return Err("the display ended".into()),
        Some(false) => return Err("the app didn't take it out of the Dock".into()),
        Some(true) => {}
    }
    if !wait_for_if(|| !ax::is_minimized(window), still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("the app didn't take it out of the Dock".into());
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::Moved);
    ax::move_element_into_if(window, bounds, still_valid).map_err(|e| e.to_string())?;
    if !still_valid() {
        return Err("the display ended".into());
    }
    // The app shows it wherever it is: read it back while hidden.
    let frame = ax::frame(window);
    if !frame.is_some_and(|f| bounds.contains(f.mid())) {
        return Err(format!(
            "it didn't move onto the display; Accessibility says its frame is {frame:?}"
        ));
    }
    if !still_valid() {
        return Err("the display ended".into());
    }
    *reached = Some(Step::Shown);
    if !crate::mac::app::unhide_if(pid, still_valid) {
        return Err("the display ended".into());
    }
    let on_screen = || cg::on_screen_ids().contains(&target.window_id);
    if !wait_for_ms_if(300, on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        let _ = ax::perform_if(window, "AXRaise", still_valid);
    }
    if !wait_for_if(on_screen, still_valid) {
        if !still_valid() {
            return Err("the display ended".into());
        }
        return Err("it didn't come back on screen".into());
    }
    Ok(())
}

/// Whether `done` came true within 2 s, checked every 20 ms. Blocking.
pub(super) fn wait_for(done: impl FnMut() -> bool) -> bool {
    wait_for_ms(2000, done)
}

/// Whether `done` came true within 2 s while `still_valid()` stays true.
fn wait_for_if(done: impl FnMut() -> bool, still_valid: &dyn Fn() -> bool) -> bool {
    wait_for_ms_if(2000, done, still_valid)
}

/// Whether `done` came true within `ms`, checked every 20 ms. Blocking.
fn wait_for_ms(ms: u64, done: impl FnMut() -> bool) -> bool {
    wait_for_ms_if(ms, done, &|| true)
}

/// Whether `done` came true within `ms` while `still_valid()` stays true.
fn wait_for_ms_if(ms: u64, mut done: impl FnMut() -> bool, still_valid: &dyn Fn() -> bool) -> bool {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_millis(ms) {
        if !still_valid() {
            return false;
        }
        if done() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    still_valid() && done()
}
