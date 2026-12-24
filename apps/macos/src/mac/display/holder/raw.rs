//! `CGVirtualDisplay` through the private CoreGraphics classes, in the
//! holder's process only.

use super::super::preflight;
use super::{Mode, Spec};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, Bool};
use objc2_foundation::{NSArray, NSSize as CGSize, NSString};
use std::sync::OnceLock;

/// Keeps the display alive; macOS removes it when this is released.
pub(super) struct Raw(Retained<AnyObject>);

impl super::server::Displays for Raw {
    fn make(spec: &Spec) -> Option<(u32, Self)> {
        let classes = preflight::verified()?;
        // SAFETY: `preflight::verified()` confirmed every `CGVirtualDisplay*` class and selector invoked below
        // (including the matched serial setter) exists on this macOS. Argument types match CoreGraphics' private
        // descriptor and display API, every object is retained by `Retained`, and the callback queue lives for the
        // process.
        unsafe {
            let descriptor: Retained<AnyObject> = msg_send![classes.descriptor, new];
            let _: () = msg_send![&descriptor, setQueue: callback_queue()];
            let _: () = msg_send![&descriptor, setName: &*NSString::from_str(&spec.name)];
            let _: () = msg_send![&descriptor, setMaxPixelsWide: spec.max_pixels.0];
            let _: () = msg_send![&descriptor, setMaxPixelsHigh: spec.max_pixels.1];
            let size = CGSize::new(spec.millimeters.0, spec.millimeters.1);
            let _: () = msg_send![&descriptor, setSizeInMillimeters: size];
            let _: () = msg_send![&descriptor, setVendorID: spec.vendor];
            let _: () = msg_send![&descriptor, setProductID: spec.product];
            match classes.serial_setter {
                preflight::SerialSetter::SerialNum => {
                    let _: () = msg_send![&descriptor, setSerialNum: spec.serial];
                }
                preflight::SerialSetter::SerialNumber => {
                    let _: () = msg_send![&descriptor, setSerialNumber: spec.serial];
                }
            }
            let display: Option<Retained<AnyObject>> =
                msg_send![msg_send![classes.display, alloc], initWithDescriptor: &*descriptor];
            let display = Self(display?);
            if !display.set_mode(spec.mode) {
                return None;
            }
            let id: u32 = msg_send![&display.0, displayID];
            // WindowServer refused it, as it does a display whose identity
            // another online display has.
            (id != 0).then_some((id, display))
        }
    }

    fn set_mode(&self, mode: Mode) -> bool {
        let Some(classes) = preflight::verified() else {
            return false;
        };
        // SAFETY: `preflight::verified()` confirmed every `CGVirtualDisplayMode`, `CGVirtualDisplaySettings`, and
        // `applySettings:` selector exists on this macOS; `self.0` is a live `CGVirtualDisplay`, and each object is
        // retained by `Retained` across the calls.
        unsafe {
            let made: Retained<AnyObject> = msg_send![
                msg_send![classes.mode, alloc],
                initWithWidth: mode.width, height: mode.height, refreshRate: mode.hz
            ];
            let settings: Retained<AnyObject> = msg_send![classes.settings, new];
            let _: () = msg_send![&settings, setHiDPI: u32::from(mode.hidpi)];
            let modes = NSArray::from_retained_slice(&[made]);
            let _: () = msg_send![&settings, setModes: &*modes];
            let applied: Bool = msg_send![&self.0, applySettings: &*settings];
            applied.as_bool()
        }
    }
}

/// The serial queue virtual displays call back on.
fn callback_queue() -> &'static AnyObject {
    static QUEUE: OnceLock<usize> = OnceLock::new();
    let queue = *QUEUE.get_or_init(|| {
        let queue = dispatch2::DispatchQueue::new("app.agentscreen.virtual-displays", None);
        // Kept for the process's life.
        dispatch2::DispatchRetained::into_raw(queue).as_ptr() as usize
    });
    // SAFETY: `queue` is the address of the dispatch queue created above, which is retained for the life of the
    // process, and a dispatch queue is an ObjC object, so it is valid as `&AnyObject` for `'static`.
    unsafe { &*(queue as *const AnyObject) }
}
