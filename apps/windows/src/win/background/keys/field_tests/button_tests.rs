//! The close button of a window that changes while the app is asked.
use super::*;

/// The field draws a close button.
unsafe extern "system" fn close_button(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_NCHITTEST {
        return isize::try_from(HTCLOSE).unwrap_or(0);
    }
    // SAFETY: passes on what Windows sent.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

fn draws_close_button(fields: Fields) {
    runs(fields, close_button);
}

#[test]
fn a_window_button_does_nothing_once_the_pointer_is_not_on_it() {
    let changes: [(&str, Change); 4] = [
        ("covered", is_covered),
        ("leaves", leaves),
        ("hides", hides),
        ("moves", moves_aside),
    ];
    for (how, change) in changes {
        nothing_arrives_after(how, click_first, draws_close_button, change);
    }
}

#[test]
fn a_window_button_that_became_something_else_does_nothing() {
    // The first call comes before the press knows what it is on. The fifth is the last before
    // the command, and takes too long for the answer before it to hold.
    for changes_at in 2..=5 {
        in_some_try(|| {
            let asked = |[field, _]: Fields, nth| {
                if nth == changes_at {
                    if nth == 5 {
                        std::thread::sleep(FRESH);
                    }
                    // SAFETY: the window belongs to this thread, and the procedure fits it.
                    unsafe {
                        let plain = DefWindowProcW as *const () as isize;
                        SetWindowLongPtrW(field, GWLP_WNDPROC, plain)
                    };
                }
            };
            let outcome = input_to_app(click_first, draws_close_button, asked, |_| read_next());
            right(&outcome, |o| {
                o.gates >= changes_at && o.sent.is_err() && o.arrived == 0
            })
            .map_err(|o| format!("gate {changes_at}: {o}"))
        });
    }
}

#[test]
fn a_window_button_does_nothing_once_the_user_took_over_during_an_answer() {
    /// How often another thread asked what is under the pointer, and when the user takes over.
    static ASKED: AtomicUsize = AtomicUsize::new(0);
    static TAKEN_AT: AtomicUsize = AtomicUsize::new(0);
    unsafe extern "system" fn counts(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: argument-free query.
        if msg == WM_NCHITTEST && unsafe { InSendMessage() } != 0 {
            ASKED.fetch_add(1, Ordering::SeqCst);
        }
        // SAFETY: passes on what Windows sent.
        unsafe { close_button(hwnd, msg, wparam, lparam) }
    }
    let click = |to: To, gate: Gate<'_>| {
        click_first(to, &|app| {
            gate(app)?;
            if ASKED.load(Ordering::SeqCst) >= TAKEN_AT.load(Ordering::SeqCst) {
                return Err(WindowError::Unresponsive(to.raw));
            }
            Ok(())
        })
    };
    let run = |taken_at| {
        ASKED.store(0, Ordering::SeqCst);
        TAKEN_AT.store(taken_at, Ordering::SeqCst);
        input_to_app(
            click,
            |fields| runs(fields, counts),
            |_, _| (),
            |_| read_next(),
        )
    };
    in_some_try(|| {
        let outcome = run(usize::MAX);
        right(&outcome, |o| o.sent.is_ok() && o.arrived == 1)
    });
    let answers = ASKED.load(Ordering::SeqCst);
    assert!(answers > 1);
    for taken_at in 1..=answers {
        in_some_try(|| {
            right(&run(taken_at), |o| o.sent.is_err() && o.arrived == 0)
                .map_err(|o| format!("answer {taken_at} of {answers}: {o}"))
        });
    }
}

#[test]
fn a_window_button_that_moves_during_its_answer_is_not_pressed() {
    unsafe extern "system" fn moves(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: argument-free query.
        if msg == WM_NCHITTEST && unsafe { InSendMessage() } != 0 {
            // SAFETY: the window belongs to this thread. It still covers the point.
            unsafe { MoveWindow(hwnd, 2, 0, 25, 50, 0) };
        }
        // SAFETY: passes on what Windows sent.
        unsafe { close_button(hwnd, msg, wparam, lparam) }
    }
    in_some_try(|| {
        let outcome = input_to_app(
            click_first,
            |fields| runs(fields, moves),
            |_, _| (),
            |_| read_next(),
        );
        right(&outcome, |o| {
            matches!(o.sent, Err(WindowError::MovedAway(_))) && o.arrived == 0
        })
    });
}
