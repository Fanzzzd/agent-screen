//! WindowServer's tag bits for a window, which tell an open menu from a panel
//! that only sits at the menus' level.

use std::ffi::c_void;

/// The tag bit on the windows of open menus. Measured on macOS 26.6.2: set on
/// an `NSMenu` pop-up, an `NSPopUpButton` menu and a status item's menu, clear
/// on panels an app keeps at `NSPopUpMenuWindowLevel`.
pub(super) const MENU_TAG: u64 = 1 << 17;

/// The bits `SLSGetWindowTags` fills. It takes 32 or 64 and ignores a call
/// with any other size.
const TAG_BITS: i32 = 64;

/// The tag bits of `window`, or `None` when SkyLight's symbols cannot be loaded
/// or the call returns an error. A window that has closed reads as `Some(0)`:
/// SkyLight reports success for an id it does not know. Any thread.
pub(super) fn window_tags(window: u32) -> Option<u64> {
    type MainConn = unsafe extern "C" fn() -> i32;
    // The window id goes by value. Given a pointer, SkyLight takes its low half
    // for an unknown id and still reports success, with no tags.
    type GetTags = unsafe extern "C" fn(i32, u32, *mut u64, i32) -> i32;
    struct TagCalls {
        main_connection: MainConn,
        get: GetTags,
    }
    static CALLS: std::sync::OnceLock<Option<TagCalls>> = std::sync::OnceLock::new();
    let calls = CALLS
        .get_or_init(|| {
            let path = c"/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight";
            // SAFETY: `path` is a NUL-terminated C string literal.
            let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
            if lib.is_null() {
                return None;
            }
            let find = |name: &std::ffi::CStr| {
                // SAFETY: `lib` is a live dlopen handle kept for process life and `name` is NUL-terminated.
                let sym = unsafe { libc::dlsym(lib, name.as_ptr()) };
                (!sym.is_null()).then_some(sym)
            };
            // SAFETY: `SLSMainConnectionID` and `SLSGetWindowTags` match SkyLight's C ABI, read from its
            // disassembly on macOS 26.2; failed lookups return early so no null pointer is transmuted.
            unsafe {
                Some(TagCalls {
                    main_connection: std::mem::transmute::<*mut c_void, MainConn>(find(
                        c"SLSMainConnectionID",
                    )?),
                    get: std::mem::transmute::<*mut c_void, GetTags>(find(c"SLSGetWindowTags")?),
                })
            }
        })
        .as_ref()?;
    let mut tags = 0u64;
    // SAFETY: `calls` holds valid SkyLight function pointers and `tags` is a live `u64`, the 64 bits `TAG_BITS`
    // tells SkyLight it may write.
    let err = unsafe { (calls.get)((calls.main_connection)(), window, &raw mut tags, TAG_BITS) };
    (err == 0).then_some(tags)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wrong signature would not fail: SkyLight would report no tags for
    /// every window, and each open menu would pass for a panel.
    #[test]
    fn live_windows_have_tags_and_unknown_ids_have_none() {
        assert_eq!(window_tags(0), Some(0));
        assert_eq!(window_tags(u32::MAX), Some(0));
        let windows = crate::mac::cg::on_screen_ids();
        assert!(
            windows.is_empty()
                || windows
                    .iter()
                    .any(|&id| window_tags(id).is_some_and(|tags| tags != 0)),
            "no window on screen has a tag"
        );
    }
}
