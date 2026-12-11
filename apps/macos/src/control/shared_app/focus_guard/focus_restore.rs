use super::{
    FocusOutcome, FocusStatus, FocusedSample, UserActivity, WindowPlacement, classify_focus,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ResolvedFocus {
    status: FocusStatus,
    /// Latest user window if the user switched from the previous window before
    /// a subsequent theft happened during placement lookup.
    switched_user_window: Option<u32>,
    /// True when a read-time user input overlapped reading a user window and
    /// no subsequent calm read confirmed which user window settled before a
    /// theft, so neither the old nor the overlapping window may be raised.
    ambiguous_switch: bool,
}

/// Inspect focus, re-check inside `make_main_if` (AFTER host window resolution
/// and App Turn wait), re-read focus after EVERY slow placement lookup or
/// read-time user input (including on the known-agent branch so a user switch
/// during the AX parent walk never raises a stale window), persist all
/// discovered thefts across passes, and retarget restoration if the user
/// switched windows before a second theft so an abandoned window is never
/// raised.
///
/// Returns `Ok(Some(new_user_window))` when the user switched to another of
/// their own windows so the caller updates its restoration target for any
/// subsequent post-watch check.
#[cfg(test)]
#[expect(
    clippy::too_many_arguments,
    reason = "test hook injects focus probes and restore callbacks explicitly"
)]
pub(super) fn check_and_restore_with(
    user_focused: u32,
    agent_target: u32,
    agent_host: Option<u32>,
    user_windows_before: &[u32],
    capture_ambiguous: bool,
    sample_focus: impl FnMut() -> FocusedSample,
    window_placement: impl FnMut(u32) -> WindowPlacement,
    make_main_if: impl FnMut(u32, &mut dyn FnMut() -> bool),
    confirm_restored: impl FnMut(u32) -> bool,
) -> Result<Option<u32>, FocusOutcome> {
    let mut known_stolen_new = Vec::new();
    let mut known_ambiguous_new = Vec::new();
    check_and_restore_with_history(
        user_focused,
        agent_target,
        agent_host,
        user_windows_before,
        capture_ambiguous,
        &mut known_stolen_new,
        &mut known_ambiguous_new,
        sample_focus,
        window_placement,
        make_main_if,
        confirm_restored,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "focus-restore helper injects probes, history, and restore callbacks for tests"
)]
pub(super) fn check_and_restore_with_history(
    user_focused: u32,
    agent_target: u32,
    agent_host: Option<u32>,
    user_windows_before: &[u32],
    capture_ambiguous: bool,
    known_stolen_new: &mut Vec<u32>,
    known_ambiguous_new: &mut Vec<u32>,
    mut sample_focus: impl FnMut() -> FocusedSample,
    mut window_placement: impl FnMut(u32) -> WindowPlacement,
    mut make_main_if: impl FnMut(u32, &mut dyn FnMut() -> bool),
    mut confirm_restored: impl FnMut(u32) -> bool,
) -> Result<Option<u32>, FocusOutcome> {
    let resolve_focus = |active_user_init: u32,
                         known_stolen: &mut Vec<u32>,
                         known_ambiguous_new: &mut Vec<u32>,
                         sample_focus: &mut dyn FnMut() -> FocusedSample,
                         placement_fn: &mut dyn FnMut(u32) -> WindowPlacement|
     -> ResolvedFocus {
        let mut active_user = active_user_init;
        let mut switched: Option<u32> = None;
        let mut ambiguous_switch = false;
        let mut sample = sample_focus();
        for _ in 0..2 {
            match sample.window {
                None => {
                    return ResolvedFocus {
                        status: FocusStatus::Unknown,
                        switched_user_window: switched,
                        ambiguous_switch,
                    };
                }
                Some(w) if w == active_user => {
                    if sample.acted_during_read {
                        // A read starting on `active_user` can overlap a user
                        // switch to B and an async theft before the next read:
                        // mark ambiguous and re-sample so a subsequent agent
                        // sample never raises stale `active_user` over B.
                        ambiguous_switch = true;
                        sample = sample_focus();
                        continue;
                    }
                    return ResolvedFocus {
                        status: FocusStatus::Kept,
                        switched_user_window: switched,
                        ambiguous_switch: false,
                    };
                }
                Some(w)
                    if w == agent_target || agent_host == Some(w) || known_stolen.contains(&w) =>
                {
                    if sample.acted_during_read {
                        // A user key/click landed while `read_focused()` was
                        // walking AX parents: focus may have switched to a user
                        // window before the read returned, so mark ambiguous
                        // and re-sample before authorizing a restoration write.
                        ambiguous_switch = true;
                        sample = sample_focus();
                        continue;
                    }
                    return ResolvedFocus {
                        status: FocusStatus::Stolen(w),
                        switched_user_window: switched,
                        ambiguous_switch: ambiguous_switch
                            || sample.acted_before
                            || sample.acted_since_prev,
                    };
                }
                Some(w) if known_ambiguous_new.contains(&w) => {
                    // A new window previously observed overlapping user input
                    // never loses its ambiguity history across later checks:
                    // we cannot tell whether the agent or the user opened it.
                    return ResolvedFocus {
                        status: FocusStatus::Unknown,
                        switched_user_window: switched,
                        ambiguous_switch: true,
                    };
                }
                Some(w) => {
                    let in_before = user_windows_before.contains(&w);
                    let placement = placement_fn(w);
                    let activity = if sample.acted_during_read {
                        UserActivity::ActedDuringRead
                    } else if sample.acted_before {
                        UserActivity::ActedBefore
                    } else {
                        UserActivity::IdleThroughout
                    };
                    let looked_up = classify_focus(
                        active_user,
                        agent_target,
                        agent_host,
                        Some(w),
                        in_before,
                        placement,
                        activity,
                    );
                    if !in_before
                        && matches!(looked_up, FocusStatus::Stolen(_))
                        && !known_stolen.contains(&w)
                    {
                        // Persist every newly discovered agent-opened theft so
                        // a second theft or bounce (X -> Y -> X) cannot erase X.
                        known_stolen.push(w);
                    }
                    if !in_before
                        && matches!(looked_up, FocusStatus::Unknown)
                        && !known_ambiguous_new.contains(&w)
                    {
                        known_ambiguous_new.push(w);
                    }
                    if matches!(looked_up, FocusStatus::Unknown)
                        || ((sample.acted_before || sample.acted_since_prev)
                            && !matches!(looked_up, FocusStatus::UserSwitched(_)))
                    {
                        ambiguous_switch = true;
                    }
                    let after = sample_focus();
                    if after.acted_during_read {
                        // User input overlapped the confirmation read (whether
                        // it reported `w` or a different window): never commit
                        // `UserSwitched(w)` or clear ambiguity on an
                        // overlapping confirmation read; re-sample instead.
                        ambiguous_switch = true;
                        sample = after;
                        continue;
                    }
                    let settled_on_w = after.window == Some(w)
                        && !(in_before
                            && matches!(looked_up, FocusStatus::Unknown)
                            && sample.acted_during_read);
                    if settled_on_w {
                        let ambiguous = ambiguous_switch
                            || ((after.acted_before || after.acted_since_prev)
                                && !matches!(looked_up, FocusStatus::UserSwitched(_)));
                        return ResolvedFocus {
                            status: looked_up,
                            switched_user_window: switched,
                            ambiguous_switch: ambiguous
                                && !matches!(looked_up, FocusStatus::UserSwitched(_)),
                        };
                    }
                    if after.acted_since_prev {
                        // User input landed while checking `w`'s placement (or
                        // since the prior read started) and focus has already
                        // left `w`: never commit `w` as `active_user` or clear
                        // ambiguity, or a subsequent theft could raise an
                        // abandoned window.
                        ambiguous_switch = true;
                    } else if let FocusStatus::UserSwitched(new_user) = looked_up {
                        // Focus changed while checking `w`'s placement with no
                        // user input between reads: remember the confirmed
                        // user switch so any subsequent theft restores `w`.
                        active_user = new_user;
                        switched = Some(new_user);
                        ambiguous_switch = false;
                    }
                    sample = after;
                }
            }
        }
        let final_status = match sample.window {
            None => FocusStatus::Unknown,
            Some(w) if w == active_user && !sample.acted_during_read => FocusStatus::Kept,
            Some(w)
                if (w == agent_target || agent_host == Some(w) || known_stolen.contains(&w))
                    && !sample.acted_during_read =>
            {
                FocusStatus::Stolen(w)
            }
            Some(_) => FocusStatus::Unknown,
        };
        ResolvedFocus {
            status: final_status,
            switched_user_window: switched,
            ambiguous_switch: ambiguous_switch
                || ((sample.acted_before || sample.acted_since_prev)
                    && matches!(final_status, FocusStatus::Stolen(_))),
        }
    };

    let mut restore_target = user_focused;
    let initial = resolve_focus(
        restore_target,
        known_stolen_new,
        known_ambiguous_new,
        &mut sample_focus,
        &mut window_placement,
    );
    if let Some(new_user) = initial.switched_user_window {
        restore_target = new_user;
    }
    let mut pending_took = match initial.status {
        FocusStatus::Kept => {
            return Ok((restore_target != user_focused).then_some(restore_target));
        }
        FocusStatus::UserSwitched(new_win) => return Ok(Some(new_win)),
        FocusStatus::Unknown => {
            return Err(FocusOutcome::Unknown {
                user_window: restore_target,
            });
        }
        FocusStatus::Stolen(now) => {
            // If user input raced capture (with no later confirmed user switch)
            // or overlapped a post-write read of a user window, we cannot be
            // sure which user window was active: refuse to raise it (`Unknown`).
            if (capture_ambiguous && initial.switched_user_window.is_none())
                || initial.ambiguous_switch
            {
                return Err(FocusOutcome::Unknown {
                    user_window: restore_target,
                });
            }
            now
        }
    };
    if !user_windows_before.contains(&pending_took) && !known_stolen_new.contains(&pending_took) {
        known_stolen_new.push(pending_took);
    }

    // Up to 2 attempts: if the user switched from A -> B before a second theft
    // occurred inside `make_main_if(A)`, abort A's write and immediately
    // retarget `make_main_if(B)` so A is never raised.
    for attempt in 0..2 {
        let mut resolved: Option<ResolvedFocus> = None;
        let mut retargeted = false;
        let mut allowed = || {
            let res = resolve_focus(
                restore_target,
                known_stolen_new,
                known_ambiguous_new,
                &mut sample_focus,
                &mut window_placement,
            );
            resolved = Some(res);
            if res.ambiguous_switch {
                return false;
            }
            if let Some(new_user) = res.switched_user_window
                && new_user != restore_target
            {
                // User switched windows before the theft: abort raising the old
                // window and retarget to `new_user`.
                retargeted = true;
                return false;
            }
            matches!(res.status, FocusStatus::Stolen(_))
        };
        make_main_if(restore_target, &mut allowed);
        let Some(res) = resolved else {
            let restored = confirm_restored(restore_target);
            return Err(FocusOutcome::Stolen {
                took: pending_took,
                restored,
                user_window: restore_target,
            });
        };
        if let Some(new_user) = res.switched_user_window {
            restore_target = new_user;
        }
        if res.ambiguous_switch && matches!(res.status, FocusStatus::Stolen(_)) {
            return Err(FocusOutcome::Unknown {
                user_window: restore_target,
            });
        }
        match res.status {
            FocusStatus::Kept => {
                return Ok((restore_target != user_focused).then_some(restore_target));
            }
            FocusStatus::UserSwitched(new_win) => return Ok(Some(new_win)),
            FocusStatus::Unknown => {
                return Err(FocusOutcome::Unknown {
                    user_window: restore_target,
                });
            }
            FocusStatus::Stolen(now) => {
                pending_took = now;
                if !user_windows_before.contains(&now) && !known_stolen_new.contains(&now) {
                    known_stolen_new.push(now);
                }
                if retargeted && attempt == 0 {
                    continue;
                }
                let restored = confirm_restored(restore_target);
                return Err(FocusOutcome::Stolen {
                    took: now,
                    restored,
                    user_window: restore_target,
                });
            }
        }
    }
    let restored = confirm_restored(restore_target);
    Err(FocusOutcome::Stolen {
        took: pending_took,
        restored,
        user_window: restore_target,
    })
}
