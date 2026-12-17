use super::{
    ACK_CV, Duration, Held, Instant, PREFIX, START, STATE, Watch, context, ime, input, real_input,
};
use crate::mac::{ax, menu_guard};
use agent_screen_model::activation_hold::{ECHO_TIMEOUT, Release, Role};
use ime::bounded::{BoundedCheck, BoundedOp};
use objc2_core_foundation::CFRetained;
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

// Copies from the annotated tap retain hidden WindowServer routing state
// even after clearing fields 39 and 40. Rebuilding a fresh keyboard event
// lets WindowServer route the replayed key to the restored window.
fn fresh_replay_event(orig: &CGEvent, mark: i64) -> Option<CFRetained<CGEvent>> {
    let kind = CGEvent::r#type(Some(orig));
    if !matches!(
        kind,
        CGEventType::KeyDown | CGEventType::KeyUp | CGEventType::FlagsChanged
    ) {
        return None;
    }
    let code = u16::try_from(CGEvent::integer_value_field(
        Some(orig),
        CGEventField::KeyboardEventKeycode,
    ))
    .ok()?;
    let fresh = CGEvent::new_keyboard_event(None, code, kind == CGEventType::KeyDown)?;
    if kind == CGEventType::FlagsChanged {
        CGEvent::set_type(Some(&fresh), CGEventType::FlagsChanged);
    }
    CGEvent::set_flags(Some(&fresh), CGEvent::flags(Some(orig)));
    for field in [
        CGEventField::KeyboardEventAutorepeat,
        CGEventField::KeyboardEventKeyboardType,
    ] {
        let value = CGEvent::integer_value_field(Some(orig), field);
        if value != 0 {
            CGEvent::set_integer_value_field(Some(&fresh), field, value);
        }
    }
    if matches!(kind, CGEventType::KeyDown | CGEventType::KeyUp) {
        let mut buf = [0u16; 16];
        let mut actual = 0;
        // SAFETY: `buf` is a live writable buffer of `buf.len()` `UniChar` elements and `actual` is a valid out-pointer.
        unsafe {
            CGEvent::keyboard_get_unicode_string(
                Some(orig),
                buf.len() as _,
                &raw mut actual,
                buf.as_mut_ptr(),
            );
        }
        let len = usize::try_from(actual).unwrap_or(0).min(buf.len());
        if len > 0 {
            // SAFETY: `buf[..len]` is initialized for this call, which copies the UTF-16 units into `fresh`.
            unsafe {
                CGEvent::keyboard_set_unicode_string(Some(&fresh), len as _, buf.as_ptr());
            }
        }
    }
    CGEvent::set_integer_value_field(Some(&fresh), CGEventField::EventSourceUserData, mark);
    Some(fresh)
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
            let Some(fresh) = fresh_replay_event(&event, PREFIX | i64::from(seq)) else {
                state = STATE.lock();
                state.model.abort("replay build failed");
                state.model.complete(seq, START.elapsed());
                continue;
            };
            // WindowServer can bypass the filter if it kills the tap in flight
            // or delivers a press after the two-second quarantine and disable.
            CGEvent::post(CGEventTapLocation::SessionEventTap, Some(&fresh));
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
                Release::Route(dest, Held(event, _)) => {
                    let Some(fresh) = fresh_replay_event(&event, PREFIX) else {
                        continue;
                    };
                    (dest, fresh)
                }
                Release::Synthesize(dest, key) => {
                    let Some(event) = CGEvent::new_keyboard_event(None, key.code, false) else {
                        continue;
                    };
                    if key.modifier {
                        CGEvent::set_type(Some(&event), CGEventType::FlagsChanged);
                        CGEvent::set_flags(Some(&event), CGEventFlags::empty());
                    }
                    CGEvent::set_integer_value_field(
                        Some(&event),
                        CGEventField::EventSourceUserData,
                        PREFIX,
                    );
                    (Some(dest), event)
                }
            };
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
fn rebuilt_keys_clear_routing_fields_and_preserve_key_metadata() {
    let event = CGEvent::new_keyboard_event(None, 8, true).unwrap();
    CGEvent::set_flags(Some(&event), CGEventFlags::MaskShift);
    CGEvent::set_integer_value_field(Some(&event), CGEventField::KeyboardEventAutorepeat, 1);
    let chars = [u16::from(b'C')];
    // SAFETY: `chars` is a live 1-element UTF-16 slice copied into `event`.
    unsafe { CGEvent::keyboard_set_unicode_string(Some(&event), 1, chars.as_ptr()) };
    for field in [
        CGEventField::EventTargetProcessSerialNumber,
        CGEventField::EventTargetUnixProcessID,
    ] {
        CGEvent::set_integer_value_field(Some(&event), field, 987);
    }
    let fresh = fresh_replay_event(&event, PREFIX | 3).unwrap();
    let value = |field| CGEvent::integer_value_field(Some(&fresh), field);
    assert_eq!(CGEvent::r#type(Some(&fresh)), CGEventType::KeyDown);
    assert_eq!(value(CGEventField::KeyboardEventKeycode), 8);
    assert_eq!(CGEvent::flags(Some(&fresh)), CGEventFlags::MaskShift);
    assert_eq!(value(CGEventField::KeyboardEventAutorepeat), 1);
    assert_eq!(value(CGEventField::EventTargetProcessSerialNumber), 0);
    assert_eq!(value(CGEventField::EventTargetUnixProcessID), 0);
    assert_eq!(value(CGEventField::EventSourceUserData), PREFIX | 3);
    let mut out = [0u16; 4];
    let mut len = 0;
    // SAFETY: `out` and `len` are valid writable outputs.
    unsafe {
        CGEvent::keyboard_get_unicode_string(
            Some(&fresh),
            out.len() as _,
            &raw mut len,
            out.as_mut_ptr(),
        );
    }
    assert_eq!(len, 1);
    assert_eq!(out[0], u16::from(b'C'));

    let modifier = CGEvent::new_keyboard_event(None, 55, false).unwrap();
    CGEvent::set_type(Some(&modifier), CGEventType::FlagsChanged);
    CGEvent::set_flags(Some(&modifier), CGEventFlags::MaskCommand);
    let fresh_mod = fresh_replay_event(&modifier, PREFIX | 4).unwrap();
    assert_eq!(CGEvent::r#type(Some(&fresh_mod)), CGEventType::FlagsChanged);
    assert_eq!(CGEvent::flags(Some(&fresh_mod)), CGEventFlags::MaskCommand);
}
