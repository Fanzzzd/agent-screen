//! Whether "Displays have separate Spaces" is off, read from the window
//! server and the setting without changing either
//! (`agent_screen_model::spaces`). Under a millisecond.

use agent_screen_model::spaces::Facts;

unsafe extern "C" {
    safe fn SSSpaceManagementMode() -> i32;
    fn SSManagedDisplayIdentifiers(out: *mut std::ffi::c_char, size: i32) -> i32;
    safe fn SSSpansDisplaysSetting() -> i32;
}

/// What macOS says of its Spaces now. Blocking, briefly.
pub(crate) fn facts() -> Facts {
    let mode = SSSpaceManagementMode();
    let mut buffer = vec![0 as std::ffi::c_char; 4096];
    // SAFETY: `buffer` is writable for the `size` bytes passed, and the shim
    // writes at most that many.
    let count = unsafe {
        SSManagedDisplayIdentifiers(
            buffer.as_mut_ptr(),
            crate::num::buffer_len_i32(buffer.len()),
        )
    };
    let entries = (count >= 0).then(|| {
        // SAFETY: `buffer` was zero-filled and the shim writes a
        // NUL-terminated string within it (a count of 0 or more means it
        // wrote), so the pointer starts a valid C string inside `buffer`,
        // which outlives `text`.
        let text = unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }.to_string_lossy();
        if count == 0 {
            Vec::new()
        } else {
            text.split('\n').map(String::from).collect()
        }
    });
    let spans = SSSpansDisplaysSetting();
    Facts {
        mode: (mode >= 0).then_some(mode),
        entries,
        spans_displays: (spans >= 0).then_some(spans == 1),
    }
}

/// Whether every display shares one Space now. Blocking, briefly.
pub(crate) fn shared() -> bool {
    let facts = facts();
    let shared = facts.shared();
    if shared {
        log::info!("spaces: the displays share one Space: {facts:?}");
    }
    shared
}
