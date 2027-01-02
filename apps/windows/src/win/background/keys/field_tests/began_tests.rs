//! A refusal part way tells whether the app got any of the input, since numbers an agent read
//! before stay good only when it got none.
use super::*;
use crate::win::delivery::deliver;
use std::sync::Arc;

/// Send `input`, whose gate refuses the `refused_at`th time it is asked and from then on.
fn refused_at(
    refused_at: usize,
    input: impl Fn(&Began, u64, Gate<'_>) -> Result<(), WindowError> + Send + Copy + 'static,
) -> Outcome {
    let sends = move |to: To, gate: Gate<'_>| {
        let asked = Cell::new(0);
        let gate = |app| {
            gate(app)?;
            asked.set(asked.get() + 1);
            if asked.get() < refused_at {
                Ok(())
            } else {
                Err(WindowError::Refused("taken over".into()))
            }
        };
        deliver(|began| input(began, to.raw, &gate))
    };
    input_to_fields(sends, |_, _| {}, |_| read_next())
}

fn refused_part_way(
    name: &str,
    input: impl Fn(&Began, u64, Gate<'_>) -> Result<(), WindowError> + Send + Copy + 'static,
) {
    let (over, partial) = (Cell::new(false), Cell::new(false));
    for at in 1..=20 {
        in_some_try(|| {
            let outcome = refused_at(at, input);
            right(&outcome, |o| match &o.sent {
                Ok(()) => at > 1 && o.arrived > 0,
                Err(why) => why.is_not_sent() == (o.arrived == 0),
            })
            .map_err(|o| format!("{name}, gate {at}: {o}"))?;
            over.set(outcome.sent.is_ok());
            partial.set(partial.get() || outcome.sent.is_err() && outcome.arrived > 0);
            Ok(())
        });
        if over.get() {
            break;
        }
    }
    assert!(over.get(), "{name}");
    let several = ["text", "wheel on both axes"].contains(&name);
    assert_eq!(partial.get(), several, "{name}");
}

#[test]
fn a_refusal_counts_as_not_sent_only_until_the_app_got_something() {
    refused_part_way("text", |began, raw, gate| {
        post_text(began, raw, "abc", gate)
    });
    refused_part_way("wheel", |began, raw, gate| {
        scroll(began, raw, IN_FIRST, (0.0, 1.0), None, gate)
    });
    refused_part_way("wheel on both axes", |began, raw, gate| {
        scroll(began, raw, IN_FIRST, (1.0, 1.0), None, gate)
    });
    refused_part_way("hover", |began, raw, gate| {
        move_to(began, raw, None, IN_FIRST, gate)
    });
}

#[test]
fn a_press_that_was_allowed_but_never_posted_is_not_out() {
    in_some_try(|| {
        let allowed = Arc::new(AtomicUsize::new(0));
        let presses = Arc::clone(&allowed);
        let click = move |to: To, gate: Gate<'_>| {
            let start = |step| {
                if matches!(step, Step::Press(_)) {
                    is_disabled(to.field as HWND);
                    presses.fetch_add(1, Ordering::SeqCst);
                }
                gate(0).is_ok()
            };
            deliver(|began| click_control(to.raw, (to.field, false), IN_FIRST, &start, began))
        };
        let outcome = input_to_fields(click, |_, _| {}, |_| read_next());
        right(&outcome, |o| {
            // It got as far as the press, and stopped there because of the field.
            let stopped = match &o.sent {
                Err(WindowError::NotSent(why)) => matches!(**why, WindowError::Disabled(_)),
                _ => false,
            };
            o.gates > 0 && allowed.load(Ordering::SeqCst) == 1 && stopped && o.arrived == 0
        })
    });
}

#[test]
fn a_key_the_app_did_not_confirm_is_out() {
    let shortcut = |to: To, gate: Gate<'_>| {
        let chord = KeyChord {
            modifiers: vec![VK_CONTROL],
            key: 0x5A,
        };
        deliver(|began| post_key_chord(began, to.raw, &chord, gate))
    };
    in_some_try(|| {
        let asked = |fields, nth| {
            if nth == 2 {
                drop_marks(fields);
            }
        };
        let outcome = input_to_fields(shortcut, asked, |_| read_next());
        right(&outcome, |o| {
            o.arrived == 1 && o.sent.as_ref().is_err_and(|why| !why.is_not_sent())
        })
    });
}
