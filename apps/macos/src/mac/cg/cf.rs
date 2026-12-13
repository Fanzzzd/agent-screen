use std::ffi::c_void;
pub(super) type Ref = *const c_void;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub(super) fn CFArrayGetCount(array: &objc2_core_foundation::CFArray) -> isize;
    pub(super) fn CFArrayGetValueAtIndex(
        array: &objc2_core_foundation::CFArray,
        index: isize,
    ) -> Ref;
    pub(super) fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    pub(super) fn CFNumberGetValue(number: Ref, kind: isize, out: *mut c_void) -> bool;
    pub(super) fn CFStringGetCStringPtr(string: Ref, encoding: u32) -> *const std::ffi::c_char;
    pub(super) fn CFStringGetCString(
        string: Ref,
        buffer: *mut std::ffi::c_char,
        size: isize,
        encoding: u32,
    ) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub(super) static kCGWindowNumber: Ref;
    pub(super) static kCGWindowOwnerPID: Ref;
    pub(super) static kCGWindowOwnerName: Ref;
    pub(super) static kCGWindowName: Ref;
    pub(super) static kCGWindowBounds: Ref;
    pub(super) static kCGWindowLayer: Ref;
    pub(super) static kCGWindowAlpha: Ref;
    pub(super) fn CGRectMakeWithDictionaryRepresentation(
        dict: Ref,
        rect: *mut objc2_core_foundation::CGRect,
    ) -> bool;
}

const SINT64: isize = 4;
const FLOAT64: isize = 6;
const UTF8: u32 = 0x0800_0100;

/// The number under `key` in a window-info dictionary, as an `i64`.
///
/// # Safety
/// `dict` must be a live `CFDictionary` and `key` a live CF key (a
/// `kCGWindow*` constant); both stay borrowed for the call.
pub(super) unsafe fn int(dict: Ref, key: Ref) -> Option<i64> {
    // SAFETY: the caller guarantees a live dictionary and key; the value is
    // borrowed from the dictionary (the "get" rule) and only read here.
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    let mut out = 0i64;
    // SAFETY: `value` is non-null (checked first, so `&&` short-circuits). If
    // it is a CFNumber, `CFNumberGetValue` writes a SInt64 into `out`, an
    // 8-byte local that outlives the call; if it is another CF type the
    // call reports `false` and writes nothing.
    (!value.is_null() && unsafe { CFNumberGetValue(value, SINT64, (&raw mut out).cast()) })
        .then_some(out)
}

/// The number under `key` in a window-info dictionary, as an `f64`.
///
/// # Safety
/// As for [`int`].
pub(super) unsafe fn float(dict: Ref, key: Ref) -> Option<f64> {
    // SAFETY: the caller guarantees a live dictionary and key; the value is
    // borrowed from the dictionary and only read here.
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    let mut out = 0f64;
    // SAFETY: `value` is non-null (checked first). If it is a CFNumber,
    // `CFNumberGetValue` writes a Float64 into `out`, an 8-byte local that
    // outlives the call; any other type makes it report `false`.
    (!value.is_null() && unsafe { CFNumberGetValue(value, FLOAT64, (&raw mut out).cast()) })
        .then_some(out)
}

/// The string under `key` in a window-info dictionary; empty when it is
/// missing or not a string.
///
/// # Safety
/// As for [`int`].
pub(super) unsafe fn string(dict: Ref, key: Ref) -> String {
    // SAFETY: the caller guarantees a live dictionary and key; the value is
    // borrowed from the dictionary and only read here.
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    if value.is_null() {
        return String::new();
    }
    // SAFETY: `value` is non-null. `CFStringGetCStringPtr` returns the
    // string's internal UTF-8 buffer or null, never writes, and gives null
    // for a value that is not a CFString.
    let fast = unsafe { CFStringGetCStringPtr(value, UTF8) };
    if !fast.is_null() {
        // SAFETY: a non-null pointer from `CFStringGetCStringPtr` is a
        // NUL-terminated C string owned by `value`, which the dictionary
        // keeps alive while it is copied out here.
        return unsafe { std::ffi::CStr::from_ptr(fast) }
            .to_string_lossy()
            .into_owned();
    }
    let mut buffer = [0 as std::ffi::c_char; 1024];
    // SAFETY: `buffer` is writable for its `size` bytes; the function writes
    // at most that many, NUL-terminated, or returns `false` and the zeroed
    // buffer stays an empty C string.
    if unsafe {
        CFStringGetCString(
            value,
            buffer.as_mut_ptr(),
            isize::try_from(buffer.len()).unwrap_or(isize::MAX),
            UTF8,
        )
    } {
        // SAFETY: `CFStringGetCString` returned `true`, so `buffer` holds a
        // NUL-terminated string within its bounds.
        unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        String::new()
    }
}
