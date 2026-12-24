//! Texts for a classic text box that changes while the app is asked.
use super::super::super::text_box::{
    EM_GETLIMITTEXT, EM_GETLINECOUNT, EM_GETSEL, EM_LINEINDEX, EM_LINELENGTH, EM_REPLACESEL,
    EM_SETSEL, ES_PASSWORD, TextBox, write_text,
};
use super::*;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetWindowLongW, WM_GETTEXTLENGTH};

/// What arrived, in all and while the field did not take it.
static ARRIVED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];

/// The field hides, has left the control around it, or holds a password.
fn takes_no_text(field: HWND) -> bool {
    // SAFETY: reads the state of a window handle.
    unsafe {
        IsWindowVisible(field) == 0
            || GetAncestor(field, GA_PARENT) == GetAncestor(field, GA_ROOT)
            || GetWindowLongW(field, GWL_STYLE) & ES_PASSWORD != 0
    }
}

unsafe extern "system" fn counts(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if matches!(msg, EM_SETSEL | EM_REPLACESEL | WM_SETFOCUS) {
        ARRIVED[0].fetch_add(1, Ordering::SeqCst);
        ARRIVED[1].fetch_add(usize::from(takes_no_text(hwnd)), Ordering::SeqCst);
    }
    // SAFETY: passes on what Windows sent.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Let `change` happen to the first field, inside the second, at each call of the gate in turn.
/// None of `input` may arrive after it.
fn none_arrives_after(name: &str, input: Input, change: Change) {
    let starts = |fields: Fields| {
        nests(fields);
        // SAFETY: the window belongs to this thread.
        unsafe { SetFocus(GetAncestor(fields[0], GA_ROOT)) };
        runs(fields, counts);
        for count in &ARRIVED {
            count.store(0, Ordering::SeqCst);
        }
    };
    let over = Cell::new(false);
    for changes_at in (1..20).take_while(|_| !over.get()) {
        in_some_try(|| {
            let asked = |[field, _]: Fields, nth| {
                if nth == changes_at {
                    change(field);
                }
            };
            let outcome = input_to_app(input, starts, asked, |_| read_next());
            let [all, late] = [0, 1].map(|nth| ARRIVED[nth].load(Ordering::SeqCst));
            right(&outcome, |o| {
                let done = o.sent.is_ok() && all > 0;
                late == 0 && (done || o.gates >= changes_at && o.sent.is_err())
            })
            .map_err(|o| format!("{name}, gate {changes_at}, {late} late: {o}"))?;
            over.set(outcome.gates < changes_at);
            Ok(())
        });
    }
    assert!(over.get(), "{name}");
}

#[test]
fn a_text_box_that_hides_while_the_gate_is_asked_gets_neither_text_nor_focus() {
    let inputs: [(&str, Input); 2] = [
        ("text", |to, gate| {
            write_text(to.raw, itself(to, true), "a", true, &|_| gate(0).is_ok())
        }),
        ("focus", |to, gate| {
            focus_control(to.raw, to.field, &|_| gate(0).is_ok())
        }),
    ];
    let outer_hides: Change = |field| {
        // SAFETY: the window belongs to this thread.
        unsafe { ShowWindow(GetAncestor(field, GA_PARENT), SW_HIDE) };
    };
    for (name, input) in inputs {
        none_arrives_after(&format!("{name} hides"), input, hides);
        none_arrives_after(&format!("{name} outer hides"), input, outer_hides);
    }
}

/// The first field as a box that an agent named itself.
fn itself(To { field, .. }: To, unrestricted: bool) -> TextBox {
    TextBox {
        named: field,
        field,
        unrestricted,
    }
}

fn write_in_outer(To { raw, field }: To, replace: bool, gate: Gate<'_>) -> Result<(), WindowError> {
    // SAFETY: reads the relation of window handles.
    let named = unsafe { GetAncestor(field as HWND, GA_PARENT) } as u64;
    let to = TextBox {
        named,
        field,
        unrestricted: false,
    };
    write_text(raw, to, "a", replace, &|_| gate(0).is_ok())
}

#[test]
fn a_text_for_a_control_does_not_reach_a_box_that_left_it_or_hides_its_text() {
    let inputs: [(&str, Input); 2] = [
        ("replace", |to, gate| write_in_outer(to, true, gate)),
        ("insert", |to, gate| write_in_outer(to, false, gate)),
    ];
    // The field stays at the point.
    let parts: Change = |field| {
        // SAFETY: the windows belong to this thread.
        unsafe { SetParent(field, GetAncestor(field, GA_ROOT)) };
    };
    let hides_text: Change = |field| {
        // SAFETY: as above.
        unsafe {
            let style = GetWindowLongW(field, GWL_STYLE);
            SetWindowLongW(field, GWL_STYLE, style | ES_PASSWORD);
        }
    };
    for (name, input) in inputs {
        none_arrives_after(&format!("{name} parts"), input, parts);
        none_arrives_after(&format!("{name} password"), input, hides_text);
    }
    let named: [(&str, Input); 2] = [
        ("replace itself", |to, gate| {
            write_text(to.raw, itself(to, false), "a", true, &|_| gate(0).is_ok())
        }),
        ("insert itself", |to, gate| {
            write_text(to.raw, itself(to, false), "a", false, &|_| gate(0).is_ok())
        }),
    ];
    for (name, input) in named {
        none_arrives_after(name, input, hides_text);
    }
}

/// What is selected in a box that holds `HELD` characters.
static SELECTED: [AtomicUsize; 2] = [AtomicUsize::new(0), AtomicUsize::new(0)];
static HELD: AtomicUsize = AtomicUsize::new(0);
static LIMIT: AtomicUsize = AtomicUsize::new(0);
/// Which question about the box the user takes over at, and how many it was asked.
static TAKEN_AT: AtomicUsize = AtomicUsize::new(0);
static ASKED: AtomicUsize = AtomicUsize::new(0);
/// The box keeps a selection of its own when it is told to select.
static SELECTS_OWN: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// A box with `held` characters, some of them selected, that cuts texts off at `limit`.
fn box_with(fields: Fields, held: usize, limit: usize) {
    runs(fields, selects);
    HELD.store(held, Ordering::SeqCst);
    LIMIT.store(limit, Ordering::SeqCst);
    TAKEN_AT.store(usize::MAX, Ordering::SeqCst);
    ASKED.store(0, Ordering::SeqCst);
    *SELECTS_OWN.lock() = None;
    select(2, 4);
    REPLACED.lock().clear();
}

/// Whether the user has not taken over.
fn goes_on() -> bool {
    ASKED.load(Ordering::SeqCst) < TAKEN_AT.load(Ordering::SeqCst)
}
/// The selections and lengths that texts replaced.
static REPLACED: Mutex<Vec<(usize, usize, usize)>> = Mutex::new(Vec::new());

fn select(from: usize, to: usize) {
    SELECTED[0].store(from, Ordering::SeqCst);
    SELECTED[1].store(to, Ordering::SeqCst);
}

unsafe extern "system" fn selects(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let held = HELD.load(Ordering::SeqCst);
    let [from, to] = [0, 1].map(|nth| SELECTED[nth].load(Ordering::SeqCst));
    let questions = [
        EM_GETSEL,
        EM_GETLIMITTEXT,
        EM_GETLINECOUNT,
        EM_LINEINDEX,
        EM_LINELENGTH,
        WM_GETTEXTLENGTH,
    ];
    if questions.contains(&msg) {
        ASKED.fetch_add(1, Ordering::SeqCst);
    }
    match msg {
        EM_GETLINECOUNT => return 1,
        EM_LINEINDEX => {}
        EM_LINELENGTH | WM_GETTEXTLENGTH => return held.cast_signed(),
        EM_GETLIMITTEXT => return LIMIT.load(Ordering::SeqCst).cast_signed(),
        EM_SETSEL => {
            let told = (wparam, usize::try_from(lparam).unwrap_or(held).min(held));
            let (from, to) = SELECTS_OWN.lock().unwrap_or(told);
            select(from, to);
        }
        EM_GETSEL => {
            if held <= 0xFFFF {
                return (to << 16 | from).cast_signed();
            }
            if wparam != 0 {
                // SAFETY: the sender passes two numbers of its own, in this process.
                unsafe {
                    *(wparam as *mut u32) = u32::try_from(from).unwrap();
                    *(lparam as *mut u32) = u32::try_from(to).unwrap();
                }
            }
            return -1;
        }
        EM_REPLACESEL => REPLACED.lock().push((from, to, held)),
        // SAFETY: passes on what Windows sent.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    0
}

/// Writes three characters. Whether they replace what the box holds.
const WRITES: [(bool, Input); 2] = [
    (true, |to, gate| write_abc(to, true, gate)),
    (false, |to, gate| write_abc(to, false, gate)),
];

fn write_abc(to: To, replace: bool, gate: Gate<'_>) -> Result<(), WindowError> {
    // What asks the app comes before the last step.
    let start = |step| (step == Step::Write || gate(0).is_ok()) && goes_on();
    write_text(to.raw, itself(to, false), "abc", replace, &start)
}

/// Whether nothing was written, or the text once and where it belongs.
fn right_place(replace: bool, o: &Outcome) -> bool {
    let replaced = REPLACED.lock();
    let whole = |&(from, to, held): &(usize, usize, usize)| {
        to == held && from == if replace { 0 } else { held }
    };
    replaced.len() == usize::from(o.sent.is_ok()) && replaced.iter().all(whole)
}

#[test]
fn a_text_replaces_nothing_else_when_the_box_changes_while_the_gate_is_asked() {
    let changes: [(&str, usize, fn()); 4] = [
        ("selects in a long text", 70_005, || select(70_001, 70_003)),
        ("selects", 5, || select(1, 3)),
        ("grows", 5, || HELD.store(9, Ordering::SeqCst)),
        ("limits", 5, || LIMIT.store(2, Ordering::SeqCst)),
    ];
    for (replace, input) in WRITES {
        for (how, held, change) in changes {
            let (over, refused) = (Cell::new(false), Cell::new(false));
            for changes_at in (1..20).take_while(|_| !over.get()) {
                in_some_try(|| {
                    let asked = |_: Fields, nth| {
                        if nth == changes_at {
                            change();
                        }
                    };
                    let starts = |fields| box_with(fields, held, 0);
                    let outcome = input_to_app(input, starts, asked, |_| read_next());
                    right(&outcome, |o| {
                        let cut = LIMIT.load(Ordering::SeqCst) == 2 && o.sent.is_ok();
                        // Only the change may stop the text, and only after the gate was asked.
                        let done = o.sent.is_ok() || o.gates >= changes_at;
                        o.gates > 0 && done && !cut && right_place(replace, o)
                    })
                    .map_err(|o| format!("{replace} {how}, gate {changes_at}: {o}"))?;
                    over.set(outcome.gates < changes_at);
                    refused.set(refused.get() || outcome.sent.is_err());
                    Ok(())
                });
            }
            assert!(over.get() && refused.get(), "{replace} {how}");
        }
    }
}

#[test]
fn a_text_does_not_go_to_a_box_that_selects_something_else() {
    for (replace, input) in WRITES {
        let own = if replace {
            [(0, 2), (2, 5)]
        } else {
            [(2, 2), (2, 5)]
        };
        for selected in own {
            let starts = |fields| {
                box_with(fields, 5, 0);
                *SELECTS_OWN.lock() = Some(selected);
            };
            in_some_try(|| {
                let outcome = input_to_app(input, starts, |_, _| {}, |_| read_next());
                right(&outcome, |o| {
                    let refused = matches!(o.sent, Err(WindowError::Refused(_)));
                    refused && REPLACED.lock().is_empty()
                })
            });
        }
    }
}

#[test]
fn a_text_is_not_written_once_the_user_takes_over_during_an_answer() {
    for (replace, input) in WRITES {
        let over = Cell::new(false);
        for taken_at in (1..40).take_while(|_| !over.get()) {
            in_some_try(|| {
                let starts = |fields| {
                    box_with(fields, 5, 0);
                    TAKEN_AT.store(taken_at, Ordering::SeqCst);
                };
                let outcome = input_to_app(input, starts, |_, _| {}, |_| read_next());
                let taken = !goes_on();
                right(&outcome, |o| {
                    right_place(replace, o) && o.sent.is_ok() != taken
                })
                .map_err(|o| format!("{replace}, answer {taken_at}: {o}"))?;
                over.set(!taken);
                Ok(())
            });
        }
        assert!(over.get());
    }
}

#[test]
fn a_text_that_the_box_would_cut_off_changes_nothing() {
    for (replace, input) in WRITES {
        // The box may hold more than its limit once the app fills it.
        let cases = if replace {
            [(9, 3, true), (9, 2, false)]
        } else {
            [(5, 8, true), (5, 7, false)]
        };
        for (held, limit, fits) in cases {
            let starts = |fields| box_with(fields, held, limit);
            in_some_try(|| {
                let outcome = input_to_app(input, starts, |_, _| {}, |_| read_next());
                let selected = [0, 1].map(|nth| SELECTED[nth].load(Ordering::SeqCst));
                right(&outcome, |o| {
                    let as_before = fits || selected == [2, 4];
                    right_place(replace, o) && o.sent.is_ok() == fits && as_before
                })
            });
        }
    }
}
