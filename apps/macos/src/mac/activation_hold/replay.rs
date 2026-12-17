use super::{
    ACK_CV, Duration, Held, Instant, PREFIX, START, STATE, Watch, context, ime, input, real_input,
};
use crate::mac::{ax, menu_guard};
use agent_screen_model::activation_hold::{ECHO_TIMEOUT, Release, Role};
use ime::bounded::{BoundedCheck, BoundedOp};
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType};

const AX_LIMIT: Duration = Duration::from_millis(150);

pub(super) fn snapshot(user: i32) -> Option<(u32, String, Option<Role>)> {
    BoundedOp::new(move || {
        let token = real_input::observer_token()?;
        if ime::secure_input() || input::server_front() != user {
            return None;
        }
        if ax::focused_app_pid() != Some(user) {
            return None;
        }
        let window = ax::focused_window_id(user)?;
        if input::on_agent_display(window) {
            return None;
        }
        let role = ax::activation_focus(user).ok()?;
        let source = ime::source::current_source_id()?;
        (ax::focused_app_pid() == Some(user)
            && !ime::secure_input()
            && real_input::observer_token() == Some(token))
        .then_some((window, source, role))
    })
    .run_until(Instant::now() + AX_LIMIT)?
}

fn verify(w: &Watch) -> Result<(), &'static str> {
    let token = real_input::observer_token().ok_or("observer unavailable")?;
    if !w.returned(context()) {
        return Err("activation changed");
    }
    if ime::secure_input() {
        return Err("secure input before AX");
    }
    let mut role = None;
    let mut element_failed = false;
    let (front, focused, window) = ime::handback::read_handback_focus_with(
        Some(w.user),
        crate::num::own_pid(),
        |pid| {
            let window = ax::focused_window_id(pid)?;
            match ax::activation_focus(pid) {
                Ok(value) => role = value,
                Err(_) => element_failed = true,
            }
            Some(window)
        },
        || Some(input::server_front()),
        ax::focused_app_pid,
    );
    if element_failed {
        return Err("marked text or AX element read failed");
    }
    if input::on_agent_display(w.window) {
        return Err("window on Agent Display");
    }
    if menu_guard::menu_listed() {
        return Err("menu open");
    }
    let source = ime::source::current_source_id();
    if ime::secure_input() {
        return Err("secure input after AX");
    }
    if !super::tap::healthy() {
        return Err("tap disabled");
    }
    if real_input::observer_token() != Some(token) {
        return Err("observer changed");
    }
    w.verify_keys(
        context(),
        front,
        focused,
        window,
        role.as_ref(),
        source.as_deref(),
    )
}

// Copies from the annotated tap retain both destinations. WindowServer
// routes the key afresh only when neither field names the previous app.
fn prepare_replay(event: &CGEvent, mark: i64) {
    CGEvent::set_integer_value_field(Some(event), CGEventField::EventTargetProcessSerialNumber, 0);
    CGEvent::set_integer_value_field(Some(event), CGEventField::EventTargetUnixProcessID, 0);
    CGEvent::set_integer_value_field(Some(event), CGEventField::EventSourceUserData, mark);
}

pub(super) fn drain() {
    'worker: loop {
        let mut state = STATE.lock();
        let Some((watch, deadline)) = state.model.verification() else {
            ACK_CV.wait(&mut state);
            continue;
        };
        let generation = watch.id.1;
        let until = *START + deadline;
        let verify_deadline = until.min(Instant::now() + AX_LIMIT);
        while state.model.verifying(generation) {
            let ctx = context();
            if watch.returned(ctx)
                || !state.model.can_wait_for_return(ctx)
                || ACK_CV.wait_until(&mut state, verify_deadline).timed_out()
            {
                break;
            }
        }
        if !state.model.verifying(generation) {
            continue;
        }
        let returned = state.model.can_send(context());
        drop(state);
        let ok = if returned {
            BoundedCheck::new(move || match verify(&watch) {
                Ok(()) => true,
                Err(reason) => {
                    tracing::debug!(reason, "activation hold verification failed");
                    false
                }
            })
            .run_until(verify_deadline)
        } else {
            tracing::debug!("activation hold verification failed: missing or interrupted return");
            false
        };
        if !ok && Instant::now() >= verify_deadline {
            tracing::debug!("activation hold verification deadline reached");
        }
        let mut state = STATE.lock();
        state.model.verified(generation, ok);
        while let Some((seq, Held(event, _))) = state.model.next_post(context(), |e| {
            CGEvent::new_copy(Some(&e.0)).map(|copy| Held(copy, None))
        }) {
            drop(state);
            if !super::tap::healthy() {
                state = STATE.lock();
                if state.model.pending(seq) {
                    super::tap::tap_died(state, "drain");
                    continue 'worker;
                }
                break;
            }
            prepare_replay(&event, PREFIX | i64::from(seq));
            // WindowServer can bypass the filter if it kills the tap in flight
            // or delivers a press after the two-second quarantine and disable.
            CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
            state = STATE.lock();
            let mut ack = until.min(Instant::now() + ECHO_TIMEOUT);
            while state.model.pending(seq) {
                if !state.model.can_send(context()) {
                    ack = ack.min(Instant::now() + Duration::from_millis(10));
                }
                if ACK_CV.wait_until(&mut state, ack).timed_out() {
                    break;
                }
            }
            state.model.complete(seq, START.elapsed());
        }
        ACK_CV.notify_all();
    }
}

pub(super) fn release() {
    loop {
        let mut state = STATE.lock();
        ACK_CV.wait_while(&mut state, |s| s.model.releases.is_empty());
        let releases = std::mem::take(&mut state.model.releases);
        drop(state);
        for release in releases {
            let (pid, event) = match release {
                Release::Route(dest, Held(event, _)) => (dest, event),
                Release::Synthesize(dest, key) => {
                    let Some(event) = CGEvent::new_keyboard_event(None, key.code, false) else {
                        continue;
                    };
                    if key.modifier {
                        CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
                        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                    }
                    (Some(dest), event)
                }
            };
            prepare_replay(&event, PREFIX);
            if let Some(dest) = pid {
                CGEvent::post_to_pid(dest, Some(&event));
            } else if matches!(
                CGEvent::r#type(Some(&event)),
                CGEventType::KeyUp | CGEventType::FlagsChanged
            ) {
                CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&event));
            }
        }
    }
}

#[test]
fn copied_keys_lose_both_routing_fields_before_posting() {
    let event = CGEvent::new_keyboard_event(None, 1, true).unwrap();
    for field in [
        CGEventField::EventTargetProcessSerialNumber,
        CGEventField::EventTargetUnixProcessID,
    ] {
        CGEvent::set_integer_value_field(Some(&event), field, 987);
    }
    let copy = CGEvent::new_copy(Some(&event)).unwrap();
    prepare_replay(&copy, PREFIX | 3);
    let value = |field| CGEvent::integer_value_field(Some(&copy), field);
    assert_eq!(value(CGEventField::EventTargetProcessSerialNumber), 0);
    assert_eq!(value(CGEventField::EventTargetUnixProcessID), 0);
    assert_eq!(value(CGEventField::EventSourceUserData), PREFIX | 3);
}
