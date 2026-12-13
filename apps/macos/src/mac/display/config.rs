//! CoreGraphics display configuration changes and display modes, wrapped so
//! their raw pointers and release rules live in one place.

use core_foundation::array::{CFArrayGetCount, CFArrayGetValueAtIndex, CFArrayRef};
use core_foundation::base::{CFRelease, TCFType};
use std::ffi::c_void;
use std::marker::PhantomData;

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGDisplayCopyAllDisplayModes(display: u32, options: *const c_void) -> *const c_void;
    static kCGDisplayShowDuplicateLowResolutionModes: core_foundation::string::CFStringRef;
    fn CGDisplayCopyDisplayMode(display: u32) -> *const c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetIOFlags(mode: *const c_void) -> u32;
    fn CGDisplayModeRelease(mode: *const c_void);
    fn CGConfigureDisplayWithDisplayMode(
        config: *mut c_void,
        display: u32,
        mode: *const c_void,
        options: *const c_void,
    ) -> i32;
    fn CGBeginDisplayConfiguration(config: *mut *mut c_void) -> i32;
    fn CGCancelDisplayConfiguration(config: *mut c_void) -> i32;
    fn CGConfigureDisplayOrigin(config: *mut c_void, display: u32, x: i32, y: i32) -> i32;
    fn CGCompleteDisplayConfiguration(config: *mut c_void, option: u32) -> i32;
    fn CGConfigureDisplayMirrorOfDisplay(config: *mut c_void, display: u32, master: u32) -> i32;
}

/// `CGCompleteDisplayConfiguration` options.
pub(super) const FOR_SESSION: u32 = 1;
pub(super) const PERMANENTLY: u32 = 2;

/// A display configuration change that has begun and not yet completed. Each
/// step is a status code, 0 when CoreGraphics took it. A change that is
/// dropped without `complete` is cancelled, so none stays open.
pub(super) struct Config(*mut c_void);

impl Config {
    /// Begin a change. The `CGError` when CoreGraphics refuses.
    pub(super) fn begin() -> Result<Self, i32> {
        let mut config = std::ptr::null_mut();
        // SAFETY: `config` is a live slot the call writes the new
        // configuration reference into.
        let code = unsafe { CGBeginDisplayConfiguration(&raw mut config) };
        if code == 0 {
            Ok(Self(config))
        } else {
            Err(code)
        }
    }

    /// Move a display's origin, in global points.
    pub(super) fn origin(&mut self, display: u32, x: i32, y: i32) -> i32 {
        // SAFETY: `self.0` is the live configuration `begin` returned and
        // neither completed nor cancelled yet; the arguments are plain values.
        unsafe { CGConfigureDisplayOrigin(self.0, display, x, y) }
    }

    /// Make `display` mirror `master`, or stop mirroring when `master` is 0.
    pub(super) fn mirror_of(&mut self, display: u32, master: u32) -> i32 {
        // SAFETY: `self.0` is the live configuration `begin` returned and
        // neither completed nor cancelled yet; the arguments are plain values.
        unsafe { CGConfigureDisplayMirrorOfDisplay(self.0, display, master) }
    }

    /// Set a display's mode.
    pub(super) fn mode(&mut self, display: u32, mode: ModeRef<'_>) -> i32 {
        // SAFETY: `self.0` is the live configuration `begin` returned; `mode`
        // is a live display mode its owner keeps for the call, and null
        // options ask for none.
        unsafe { CGConfigureDisplayWithDisplayMode(self.0, display, mode.raw, std::ptr::null()) }
    }

    /// Apply the change, for this session or permanently (`FOR_SESSION`,
    /// `PERMANENTLY`).
    pub(super) fn complete(mut self, option: u32) -> i32 {
        let config = std::mem::replace(&mut self.0, std::ptr::null_mut());
        // SAFETY: `config` is the live configuration `begin` returned; taking
        // it out of `self` means `drop` will not cancel it a second time.
        unsafe { CGCompleteDisplayConfiguration(config, option) }
    }

    /// Throw the change away.
    pub(super) fn cancel(mut self) {
        self.cancel_open();
    }

    fn cancel_open(&mut self) {
        let config = std::mem::replace(&mut self.0, std::ptr::null_mut());
        if !config.is_null() {
            // SAFETY: `config` is the live configuration `begin` returned and
            // was not completed, since `complete` nulls the pointer.
            unsafe { CGCancelDisplayConfiguration(config) };
        }
    }
}

impl Drop for Config {
    fn drop(&mut self) {
        self.cancel_open();
    }
}

/// A display mode CoreGraphics gave, released when dropped.
pub(super) struct Mode(*const c_void);

// SAFETY: CoreGraphics display modes are immutable reference-counted
// objects, which any thread may use and release.
unsafe impl Send for Mode {}

impl Mode {
    /// The mode a display runs now, None when it has none.
    pub(super) fn current(display: u32) -> Option<Self> {
        // SAFETY: the call takes a display id and returns a retained mode or
        // null; the copy rule makes this `Mode` its owner.
        let raw = unsafe { CGDisplayCopyDisplayMode(display) };
        (!raw.is_null()).then_some(Self(raw))
    }

    /// A borrow of this mode, valid while it lives.
    pub(super) fn view(&self) -> ModeRef<'_> {
        ModeRef {
            raw: self.0,
            owner: PhantomData,
        }
    }
}

impl Drop for Mode {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a non-null mode this value owns (copy rule),
        // released exactly once here.
        unsafe { CGDisplayModeRelease(self.0) };
    }
}

/// A display mode borrowed from its owner (`Mode` or `ModeList`).
#[derive(Clone, Copy)]
pub(super) struct ModeRef<'a> {
    raw: *const c_void,
    owner: PhantomData<&'a ()>,
}

impl ModeRef<'_> {
    /// Width in points.
    pub(super) fn width(self) -> usize {
        // SAFETY: `raw` is a live mode, kept alive by the owner `'a` borrows.
        unsafe { CGDisplayModeGetWidth(self.raw) }
    }

    /// Height in points.
    pub(super) fn height(self) -> usize {
        // SAFETY: `raw` is a live mode, kept alive by the owner `'a` borrows.
        unsafe { CGDisplayModeGetHeight(self.raw) }
    }

    /// Width of its backing store in pixels.
    pub(super) fn pixel_width(self) -> usize {
        // SAFETY: `raw` is a live mode, kept alive by the owner `'a` borrows.
        unsafe { CGDisplayModeGetPixelWidth(self.raw) }
    }

    /// Height of its backing store in pixels.
    pub(super) fn pixel_height(self) -> usize {
        // SAFETY: `raw` is a live mode, kept alive by the owner `'a` borrows.
        unsafe { CGDisplayModeGetPixelHeight(self.raw) }
    }

    /// `IOKit` display mode flags.
    pub(super) fn io_flags(self) -> u32 {
        // SAFETY: `raw` is a live mode, kept alive by the owner `'a` borrows.
        unsafe { CGDisplayModeGetIOFlags(self.raw) }
    }
}

/// Every mode of a display, the `HiDPI` ones included.
pub(super) struct ModeList(CFArrayRef);

impl ModeList {
    /// A display's modes, None when CoreGraphics has none to list.
    pub(super) fn of(display: u32) -> Option<Self> {
        // SAFETY: the option key is a CoreGraphics constant CFString, valid
        // for the life of the process; the get rule retains it for the
        // wrapper.
        let key = unsafe {
            core_foundation::string::CFString::wrap_under_get_rule(
                kCGDisplayShowDuplicateLowResolutionModes,
            )
        };
        // HiDPI modes only show among the "duplicate" ones.
        let options = core_foundation::dictionary::CFDictionary::from_CFType_pairs(&[(
            key,
            core_foundation::boolean::CFBoolean::true_value(),
        )]);
        // SAFETY: `options` is a live CFDictionary for the call; the copy
        // rule hands back an owned CFArray of modes, or null.
        let modes = unsafe {
            CGDisplayCopyAllDisplayModes(display, options.as_concrete_TypeRef().cast::<c_void>())
        };
        (!modes.is_null()).then(|| Self(modes.cast()))
    }

    /// How many modes there are.
    pub(super) fn len(&self) -> usize {
        // SAFETY: `self.0` is a live CFArray this value owns.
        let count = unsafe { CFArrayGetCount(self.0) };
        usize::try_from(count).unwrap_or(0)
    }

    /// The modes, borrowed from the list.
    pub(super) fn iter(&self) -> impl Iterator<Item = ModeRef<'_>> {
        (0..self.len()).filter_map(|i| {
            // SAFETY: `i` is below the array's count, and the entry is a
            // CGDisplayMode borrowed from the array (get rule), which the
            // returned `ModeRef` keeps borrowed.
            let raw = unsafe { CFArrayGetValueAtIndex(self.0, isize::try_from(i).ok()?) };
            Some(ModeRef {
                raw,
                owner: PhantomData,
            })
        })
    }
}

impl Drop for ModeList {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a CFArray this value owns (copy rule), released
        // exactly once here.
        unsafe { CFRelease(self.0.cast::<c_void>()) };
    }
}
