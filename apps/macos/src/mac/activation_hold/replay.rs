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

fn verify(w: &Watch) -> bool {
    let Some(token) = real_input::observer_token() else {
        return false;
    };
    if !w.returned(context()) || !real_input::watching() || ime::secure_input() {
        return false;
    }
    let mut role = None;
    let (front, focused, window) = ime::handback::read_handback_focus_with(
        Some(w.user),
        crate::num::own_pid(),
        |pid| {
            let window = ax::focused_window_id(pid)?;
            role = ax::activation_focus(pid).ok()?;
            Some(window)
        },
        || Some(input::server_front()),
        ax::focused_app_pid,
    );
    let source = ime::source::current_source_id();
    !input::on_agent_display(w.window)
        && !menu_guard::menu_listed()
        && !ime::secure_input()
        && super::tap::healthy()
        && real_input::observer_token() == Some(token)
        && w.verify_keys(
            context(),
            front,
            focused,
            window,
            role.as_ref(),
            source.as_deref(),
        )
}

pub(super) fn drain() {
    loop {
        let mut state = STATE.lock();
        let Some((watch, deadline)) = state.model.verification() else {
            ACK_CV.wait(&mut state);
            continue;
        };
        let check = state.model.can_send(context());
        drop(state);
        let generation = watch.id.1;
        let until = *START + deadline;
        let ok = check
            && BoundedCheck::new(move || verify(&watch))
                .run_until(until.min(Instant::now() + AX_LIMIT));
        let mut state = STATE.lock();
        state.model.verified(generation, ok);
        while let Some((seq, Held(event, _))) = state.model.next_post(context(), |e| {
            CGEvent::new_copy(Some(&e.0)).map(|copy| Held(copy, None))
        }) {
            drop(state);
            if !super::tap::healthy() {
                state = STATE.lock();
                if state.model.pending(seq) {
                    state.enabled = false;
                    state.model.tap_died(START.elapsed());
                }
                break;
            }
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::EventSourceUserData,
                PREFIX | i64::from(seq),
            );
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
            CGEvent::set_integer_value_field(
                Some(&event),
                CGEventField::EventSourceUserData,
                PREFIX,
            );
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
