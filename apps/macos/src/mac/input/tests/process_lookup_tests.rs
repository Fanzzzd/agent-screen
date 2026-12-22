//! `SSResolveProcess` with fake system lookups: window 77 belongs to host
//! process 500, window 88 to its remote service 900. A process's serial
//! number here is its pid.

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Psn {
    high: u32,
    low: u32,
}

const UNTOUCHED: Psn = Psn { high: 9, low: 9 };

#[repr(C)]
#[derive(Clone, Copy)]
struct Lookups {
    window_owner: Option<unsafe extern "C" fn(u32, u32, *mut u32) -> i32>,
    connection_psn: Option<unsafe extern "C" fn(u32, *mut Psn) -> i32>,
    process_pid: Option<unsafe extern "C" fn(*const Psn, *mut i32) -> i32>,
    process_for_pid: Option<unsafe extern "C" fn(i32, *mut Psn) -> i32>,
}

unsafe extern "C" {
    fn SSResolveProcess(
        lookups: *const Lookups,
        connection: u32,
        window: u32,
        pid: i32,
        psn: *mut Psn,
    ) -> bool;
}

unsafe extern "C" fn window_owner(_: u32, window: u32, owner: *mut u32) -> i32 {
    let process = match window {
        77 => 500,
        88 => 900,
        _ => return 1000,
    };
    // SAFETY: `SSResolveProcess` passes a live local.
    unsafe { owner.write(process) };
    0
}

unsafe extern "C" fn connection_psn(owner: u32, psn: *mut Psn) -> i32 {
    // The high word tells a number found through a window.
    // SAFETY: `SSResolveProcess` passes a live local.
    unsafe {
        psn.write(Psn {
            high: 1,
            low: owner,
        });
    };
    0
}

unsafe extern "C" fn process_pid(psn: *const Psn, pid: *mut i32) -> i32 {
    // SAFETY: `SSResolveProcess` passes two live locals.
    unsafe { pid.write((*psn).low.cast_signed()) };
    0
}

unsafe extern "C" fn process_for_pid(pid: i32, psn: *mut Psn) -> i32 {
    // SAFETY: `SSResolveProcess` passes a live local.
    unsafe {
        psn.write(Psn {
            high: 0,
            low: pid.cast_unsigned(),
        });
    };
    0
}

unsafe extern "C" fn no_process(_: i32, _: *mut Psn) -> i32 {
    -600
}

const ALL: Lookups = Lookups {
    window_owner: Some(window_owner),
    connection_psn: Some(connection_psn),
    process_pid: Some(process_pid),
    process_for_pid: Some(process_for_pid),
};

fn resolve(lookups: Lookups, window: u32, pid: i32) -> Option<Psn> {
    let mut psn = UNTOUCHED;
    // SAFETY: both pointers are to live locals, and the fakes keep to the signatures the header declares.
    let found = unsafe { SSResolveProcess(&raw const lookups, 1, window, pid, &raw mut psn) };
    assert!(found || psn == UNTOUCHED);
    found.then_some(psn)
}

#[test]
fn a_window_names_its_process_only_when_it_is_that_processs_own() {
    assert_eq!(resolve(ALL, 77, 500), Some(Psn { high: 1, low: 500 }));
    assert_eq!(resolve(ALL, 88, 900), Some(Psn { high: 1, low: 900 }));
    // The host's window named with its remote service: the service, or the
    // front check would look at the host twice.
    assert_eq!(resolve(ALL, 77, 900), Some(Psn { high: 0, low: 900 }));
    // No window known, and a window that is gone.
    assert_eq!(resolve(ALL, 0, 900), Some(Psn { high: 0, low: 900 }));
    assert_eq!(resolve(ALL, 99, 900), Some(Psn { high: 0, low: 900 }));
}

#[test]
fn a_process_no_lookup_confirms_is_not_resolved() {
    let gone = Lookups {
        process_for_pid: Some(no_process),
        ..ALL
    };
    assert_eq!(resolve(gone, 77, 500), Some(Psn { high: 1, low: 500 }));
    assert_eq!(resolve(gone, 77, 900), None);
    assert_eq!(resolve(gone, 0, 500), None);
    // A window whose owner's pid can't be read back proves nothing.
    let unread = Lookups {
        process_pid: None,
        ..gone
    };
    assert_eq!(resolve(unread, 77, 500), None);
    let missing = Lookups {
        process_for_pid: None,
        ..ALL
    };
    assert_eq!(resolve(missing, 0, 500), None);
    assert_eq!(resolve(ALL, 77, 0), None);
}
