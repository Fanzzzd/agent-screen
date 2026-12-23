use super::{
    Arc, ElementOutcome, InputCommand, LinuxDisplay, Map, MouseButton, PreClickCheck, Result,
    Value, atspi, json, verify_click_target_unobstructed,
};
use agent_screen_model::numbers::{Face, Live, Stamp, edits};

pub(crate) use atspi::StaleElement;

fn live(display: &LinuxDisplay, id: i64, face: Face) -> Result<Live> {
    let win = display
        .windows()?
        .into_iter()
        .find(|w| w.id == id)
        .ok_or(StaleElement)?;
    Ok(Live {
        face,
        title: Some(win.title),
    })
}

fn check(display: &LinuxDisplay, id: i64, n: usize, stamp: &Stamp, face: Face) -> Result<()> {
    let now = live(display, id, face)?;
    if display.is_in_takeover() {
        anyhow::bail!("user took over display during action; call wait_for_control");
    }
    let mut tables = display.numbers.lock();
    let nums = tables.get_mut(&id).ok_or(StaleElement)?;
    crate::linux::atspi_format::check_target(nums, n, stamp, &now).map_err(|_| StaleElement)?;
    Ok(())
}

/// Perform an `act_on_element` action on a previously numbered element.
pub(crate) async fn element_action(
    display: Arc<LinuxDisplay>,
    window_id: i64,
    element: usize,
    action: &str,
    value: Option<&str>,
) -> Result<Map<String, Value>> {
    let (target_ref, stamp) = {
        let guard = display.numbers.lock();
        let nums = guard.get(&window_id).ok_or(StaleElement)?;
        (
            nums.get(element).cloned().ok_or(StaleElement)?,
            nums.stamp(element).cloned().ok_or(StaleElement)?,
        )
    };
    let disp = display.clone();
    let window = tokio::task::spawn_blocking(move || disp.windows())
        .await??
        .into_iter()
        .find(|w| w.id == window_id)
        .ok_or(StaleElement)?;

    if display.is_in_takeover() {
        anyhow::bail!(
            "user took over display {} during action; call wait_for_control",
            display.id
        );
    }
    let atspi_address = display.compositor.lock().env.atspi_address.clone();
    let outcome = atspi::perform_action(
        &atspi_address,
        &target_ref,
        window.content_origin,
        action,
        value,
        &|face| check(&display, window_id, element, &stamp, face),
    )
    .await;
    if edits(action)
        && !outcome
            .as_ref()
            .is_err_and(anyhow::Error::is::<StaleElement>)
        && let Ok(face) = atspi::live_face(&atspi_address, &target_ref).await
        && let Ok(now) = live(&display, window_id, face)
        && let Some(nums) = display.numbers.lock().get_mut(&window_id)
    {
        nums.edited(&stamp.clone().edited(&now));
    }
    let outcome = outcome?;

    let mut out = Map::new();
    match outcome {
        ElementOutcome::Done { note } => {
            if action == "press"
                && let Some(sent) = stamp.face().press()
            {
                super::super::display::sent(&display.numbers, sent);
            }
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
        ElementOutcome::ClickAt { x, y, right } => {
            let button = if right {
                MouseButton::Right
            } else {
                MouseButton::Left
            };
            let disp_check = display.clone();
            let target_id = window.id;
            let expected_rect = window.rect;
            let expected_origin = window.content_origin;
            let runtime = tokio::runtime::Handle::current();
            let pre_check = PreClickCheck::new(move || {
                if disp_check.is_in_takeover() {
                    anyhow::bail!(
                        "user took over display {} during action; call wait_for_control",
                        disp_check.id
                    );
                }
                let face = runtime.block_on(atspi::live_face(&atspi_address, &target_ref))?;
                check(&disp_check, target_id, element, &stamp, face)?;
                let live_windows = disp_check.windows()?;
                verify_click_target_unobstructed(
                    &live_windows,
                    target_id,
                    expected_rect,
                    expected_origin,
                    x,
                    y,
                )
            });
            display
                .input
                .send(InputCommand::GuardedClick {
                    x,
                    y,
                    button,
                    pre_check,
                })
                .await?;
            out.insert("ok".into(), json!(true));
        }
    }
    Ok(out)
}
