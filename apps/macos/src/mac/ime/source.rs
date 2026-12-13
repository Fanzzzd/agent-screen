use super::{
    CFArrayGetCount, CFArrayGetValueAtIndex, CFRelease, CFRetain, IsSecureEventInputEnabled,
    TISCopyCurrentKeyboardInputSource, TISCreateInputSourceList, TISGetInputSourceProperty,
    TISSelectInputSource, kTISPropertyBundleID, kTISPropertyInputSourceID,
    kTISPropertyInputSourceType, kTISTypeKeyboardLayout,
};
use objc2_core_foundation::CFString;

/// An input source, retained.
pub(super) struct Source(pub(super) *mut std::ffi::c_void);

// SAFETY: a `Source` is a retained TIS input source reference. The reference is
// an immutable, thread-safe CoreFoundation object, and every TIS call that
// uses it runs on the main thread through `on_main`.
unsafe impl Send for Source {}

// SAFETY: shared access never calls TIS off the main thread; see `Send` above.
unsafe impl Sync for Source {}

/// Run `work` on the main thread and wait for it. `HIToolbox` aborts when an
/// input source call races the main thread's own, as GPUI's on a source
/// change. Never from a task the main thread waits on.
pub(super) fn on_main<T: Send>(work: impl FnOnce() -> T + Send) -> T {
    // SAFETY: `pthread_main_np` takes no arguments and only reads the calling
    // thread's identity.
    if unsafe { libc::pthread_main_np() } == 1 {
        return work();
    }
    let mut out = None;
    let slot = &mut out;
    dispatch2::DispatchQueue::main().exec_sync(move || *slot = Some(work()));
    out.expect("the main queue ran it")
}

/// Whether secure input is on, as a focused password field turns it on.
pub(crate) fn secure_input() -> bool {
    // SAFETY: takes no arguments and only reads the session's secure-input state.
    unsafe { IsSecureEventInputEnabled() }
}

/// Whether the user's current input source is a keyboard layout or an
/// input method, for keys typed in the Viewer. Main thread only, as the
/// Viewer's event monitor runs there.
pub(crate) fn current_kind() -> agent_screen_model::viewer_keys::Source {
    use agent_screen_model::viewer_keys::Source as Kind;
    // SAFETY: returns a retained input source reference or null; `Source` below
    // releases it. Main thread only, as the doc says.
    let source = unsafe { TISCopyCurrentKeyboardInputSource() };
    if source.is_null() {
        return Kind::Layout;
    }
    let source = Source(source);
    // SAFETY: `source.0` is the non-null, retained source copied above, and the
    // property key is a TIS constant. The result is unretained and null-checked.
    let kind = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyInputSourceType) };
    if kind.is_null() {
        return Kind::Layout;
    }
    // SAFETY: `kind` is non-null, and a source's type property is a CFString that
    // `source` keeps alive until the end of this function.
    let kind = unsafe { &*kind.cast::<CFString>() };
    // SAFETY: `kTISTypeKeyboardLayout` is a process-lifetime CFString constant.
    let layout = unsafe { &*kTISTypeKeyboardLayout.cast::<CFString>() };
    if kind == layout {
        Kind::Layout
    } else {
        Kind::InputMethod
    }
}

/// The bundle id of the current input source when it is an input method,
/// whose process draws its candidate window. Any thread.
pub(crate) fn input_method_bundle() -> Option<String> {
    on_main(|| {
        if current_kind() != agent_screen_model::viewer_keys::Source::InputMethod {
            return None;
        }
        // SAFETY: returns a retained source or null; `Source` releases it. This
        // runs on the main thread through `on_main`.
        let source = unsafe { TISCopyCurrentKeyboardInputSource() };
        if source.is_null() {
            return None;
        }
        let source = Source(source);
        // SAFETY: `source.0` is the non-null, retained source copied above.
        let id = unsafe { TISGetInputSourceProperty(source.0, kTISPropertyBundleID) };
        // SAFETY: `id` is non-null, and a source's bundle id property is a
        // CFString that `source` keeps alive until the closure returns.
        (!id.is_null()).then(|| unsafe { &*id.cast::<CFString>() }.to_string())
    })
}

pub(super) fn current_source_id() -> Option<String> {
    on_main(|| {
        // SAFETY: returns a retained source or null; `Source` releases it. This
        // runs on the main thread through `on_main`.
        let now = unsafe { TISCopyCurrentKeyboardInputSource() };
        if now.is_null() {
            return None;
        }
        let now = Source(now);
        try_source_id(now.0)
    })
}

pub(super) enum SourceSwitch {
    Cancelled,
    Unchanged,
    Switched { before: Source, wanted_id: String },
    Failed(String),
}

pub(super) fn switch_source_with<S>(
    wanted_id: Option<String>,
    read_current: impl FnOnce() -> Option<(S, String)>,
    allowed: impl FnOnce() -> bool,
    select_wanted: impl FnOnce() -> i32,
) -> Result<Option<(S, String)>, Result<(), String>> {
    // Snapshot current source FIRST, then check `allowed()` immediately before
    // mutating TIS state, and propagate missing/empty TIS source IDs or
    // non-zero TIS selection status as explicit failures (never `Unchanged`).
    let Some(wanted_id) = wanted_id.filter(|id| !id.is_empty()) else {
        return Err(Err("couldn't read the target macOS input source id".into()));
    };
    let Some((before, current_id)) = read_current().filter(|(_, id)| !id.is_empty()) else {
        return Err(Err("couldn't read the current macOS input source".into()));
    };
    if !allowed() {
        return Err(Ok(()));
    }
    if current_id == wanted_id {
        return Ok(None);
    }
    let status = select_wanted();
    if status != 0 {
        return Err(Err(format!(
            "macOS failed to switch to input source {wanted_id} (status {status})"
        )));
    }
    Ok(Some((before, wanted_id)))
}

pub(super) fn restore_source_with(
    wanted_id: &str,
    read_current_id: impl FnOnce() -> Option<String>,
    select_before: impl FnOnce() -> i32,
) -> Result<(), String> {
    let Some(current_id) = read_current_id().filter(|id| !id.is_empty()) else {
        return Err("couldn't read the active macOS input source during restore".into());
    };
    if current_id == wanted_id {
        let status = select_before();
        if status != 0 {
            return Err(format!(
                "macOS failed to restore the prior input source after {wanted_id} (status {status})"
            ));
        }
    }
    Ok(())
}

/// Snapshot the current input source, re-check `allowed()` immediately before
/// `TISSelectInputSource`, and switch to `wanted` in ONE main-queue turn so
/// the user selecting `wanted` between snapshot and switch is a no-op
/// (`Unchanged`) while any TIS read/select failure returns `Failed` instead of
/// silently typing under the wrong source.
pub(super) fn switch_source_if(
    wanted: &Source,
    allowed: &(impl Fn() -> bool + Sync),
) -> SourceSwitch {
    on_main(|| {
        let wanted_id = try_source_id(wanted.0);
        match switch_source_with(
            wanted_id,
            || {
                // SAFETY: returns a retained source or null; `Source` releases it.
                // This runs on the main thread through `on_main`.
                let now = unsafe { TISCopyCurrentKeyboardInputSource() };
                if now.is_null() {
                    return None;
                }
                let before = Source(now);
                let id = try_source_id(before.0)?;
                Some((before, id))
            },
            allowed,
            // SAFETY: `wanted.0` is a retained source that `wanted` keeps alive, and
            // this runs on the main thread through `on_main`.
            || unsafe { TISSelectInputSource(wanted.0) },
        ) {
            Ok(Some((before, wanted_id))) => SourceSwitch::Switched { before, wanted_id },
            Ok(None) => SourceSwitch::Unchanged,
            Err(Ok(())) => SourceSwitch::Cancelled,
            Err(Err(reason)) => SourceSwitch::Failed(reason),
        }
    })
}

/// Restore `before` on the main queue ONLY if our temporary `wanted_id` is
/// still the active input source, logging any TIS read/selection failure so
/// non-zero `TISSelectInputSource` results or unreadable source IDs are never
/// silently ignored.
pub(super) fn restore_source_if_still(before: &Source, wanted_id: &str) -> bool {
    let result = on_main(|| {
        restore_source_with(
            wanted_id,
            || {
                // SAFETY: returns a retained source or null; `Source` releases it.
                // This runs on the main thread through `on_main`.
                let now = unsafe { TISCopyCurrentKeyboardInputSource() };
                if now.is_null() {
                    return None;
                }
                let now = Source(now);
                try_source_id(now.0)
            },
            // SAFETY: `before.0` is a retained source that `before` keeps alive, and
            // this runs on the main thread through `on_main`.
            || unsafe { TISSelectInputSource(before.0) },
        )
    });
    if let Err(why) = &result {
        log::warn!("ime: {why}");
    }
    result.is_ok()
}

impl Drop for Source {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` is non-null and holds the +1 retain that `Source`
            // owns, released exactly once here.
            unsafe { CFRelease(self.0) };
        }
    }
}

fn try_source_id(source: *mut std::ffi::c_void) -> Option<String> {
    if source.is_null() {
        return None;
    }
    // SAFETY: `source` is non-null, and every caller passes a source it keeps
    // alive for this call. The result is unretained and null-checked below.
    let id = unsafe { TISGetInputSourceProperty(source, kTISPropertyInputSourceID) };
    if id.is_null() {
        return None;
    }
    // SAFETY: `id` is non-null, and a source's id property is a CFString that the
    // caller's source keeps alive until the copy by `to_string`.
    let s = unsafe { &*id.cast::<CFString>() }.to_string();
    (!s.is_empty()).then_some(s)
}

/// The input source with this id, if it is enabled.
pub(super) fn find_source(id: &str) -> Option<Source> {
    // SAFETY: a null filter lists the enabled sources. The result is an owned
    // CFArray, or null, and is released below.
    let list = unsafe { TISCreateInputSourceList(std::ptr::null(), false) };
    if list.is_null() {
        return None;
    }
    // SAFETY: `list` is non-null and stays retained until the `CFRelease` below.
    let array = unsafe { &*list };
    // SAFETY: `array` is a live CFArray.
    let count = unsafe { CFArrayGetCount(array) };
    // SAFETY (for the two blocks below): each index is in `0..count`, and the
    // unretained element is a TIS source that `array` keeps alive until the
    // release below, so retaining it is sound.
    let found = (0..count)
        // SAFETY: `i` is below the array's count; see above.
        .map(|i| unsafe { CFArrayGetValueAtIndex(array, i) }.cast_mut())
        .find(|&s| try_source_id(s).as_deref() == Some(id))
        // SAFETY: `s` is an element of the live array; the retain gives `Source` its own reference.
        .map(|s| Source(unsafe { CFRetain(s) }.cast_mut()));
    // SAFETY: releases the array reference `TISCreateInputSourceList` returned, once.
    unsafe { CFRelease(list.cast()) };
    found
}
