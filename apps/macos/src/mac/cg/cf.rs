use std::ffi::c_void;
pub type Ref = *const c_void;
#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    pub fn CFArrayGetCount(array: &objc2_core_foundation::CFArray) -> isize;
    pub fn CFArrayGetValueAtIndex(array: &objc2_core_foundation::CFArray, index: isize) -> Ref;
    pub fn CFDictionaryGetValue(dict: Ref, key: Ref) -> Ref;
    pub fn CFNumberGetValue(number: Ref, kind: isize, out: *mut c_void) -> bool;
    pub fn CFStringGetCStringPtr(string: Ref, encoding: u32) -> *const std::ffi::c_char;
    pub fn CFStringGetCString(
        string: Ref,
        buffer: *mut std::ffi::c_char,
        size: isize,
        encoding: u32,
    ) -> bool;
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    pub static kCGWindowNumber: Ref;
    pub static kCGWindowOwnerPID: Ref;
    pub static kCGWindowOwnerName: Ref;
    pub static kCGWindowName: Ref;
    pub static kCGWindowBounds: Ref;
    pub static kCGWindowLayer: Ref;
    pub static kCGWindowAlpha: Ref;
    pub fn CGRectMakeWithDictionaryRepresentation(
        dict: Ref,
        rect: *mut objc2_core_foundation::CGRect,
    ) -> bool;
}

const SINT64: isize = 4;
const FLOAT64: isize = 6;
const UTF8: u32 = 0x0800_0100;

pub unsafe fn int(dict: Ref, key: Ref) -> Option<i64> {
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    let mut out = 0i64;
    (!value.is_null() && unsafe { CFNumberGetValue(value, SINT64, (&raw mut out).cast()) })
        .then_some(out)
}

pub unsafe fn float(dict: Ref, key: Ref) -> Option<f64> {
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    let mut out = 0f64;
    (!value.is_null() && unsafe { CFNumberGetValue(value, FLOAT64, (&raw mut out).cast()) })
        .then_some(out)
}

pub unsafe fn string(dict: Ref, key: Ref) -> String {
    let value = unsafe { CFDictionaryGetValue(dict, key) };
    if value.is_null() {
        return String::new();
    }
    let fast = unsafe { CFStringGetCStringPtr(value, UTF8) };
    if !fast.is_null() {
        return unsafe { std::ffi::CStr::from_ptr(fast) }
            .to_string_lossy()
            .into_owned();
    }
    let mut buffer = [0 as std::ffi::c_char; 1024];
    if unsafe { CFStringGetCString(value, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) } {
        unsafe { std::ffi::CStr::from_ptr(buffer.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    } else {
        String::new()
    }
}
