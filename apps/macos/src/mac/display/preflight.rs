//! Runtime preflight for CoreGraphics' private `CGVirtualDisplay*` Objective-C
//! classes and selectors.
//!
//! `objc2` aborts the process when `msg_send!` targets an unrecognized
//! selector. Verifying every class, class selector, and instance selector once
//! up front turns private-API drift into a logged refusal instead of a crash.

use objc2::runtime::{AnyClass, Sel};
use std::ffi::CStr;
use std::fmt;
use std::sync::OnceLock;

const DESCRIPTOR: &CStr = c"CGVirtualDisplayDescriptor";
const DISPLAY: &CStr = c"CGVirtualDisplay";
const MODE: &CStr = c"CGVirtualDisplayMode";
const SETTINGS: &CStr = c"CGVirtualDisplaySettings";

const SERIAL_NUM: &CStr = c"setSerialNum:";
const SERIAL_NUMBER: &CStr = c"setSerialNumber:";

struct ClassSpec {
    name: &'static CStr,
    class_selectors: &'static [&'static CStr],
    instance_selectors: &'static [&'static CStr],
}

const REQUIRED_CLASSES: [ClassSpec; 4] = [
    ClassSpec {
        name: DESCRIPTOR,
        class_selectors: &[c"new"],
        instance_selectors: &[
            c"setQueue:",
            c"setName:",
            c"setMaxPixelsWide:",
            c"setMaxPixelsHigh:",
            c"setSizeInMillimeters:",
            c"setVendorID:",
            c"setProductID:",
        ],
    },
    ClassSpec {
        name: DISPLAY,
        class_selectors: &[c"alloc"],
        instance_selectors: &[c"initWithDescriptor:", c"displayID", c"applySettings:"],
    },
    ClassSpec {
        name: MODE,
        class_selectors: &[c"alloc"],
        instance_selectors: &[c"initWithWidth:height:refreshRate:"],
    },
    ClassSpec {
        name: SETTINGS,
        class_selectors: &[c"new"],
        instance_selectors: &[c"setHiDPI:", c"setModes:"],
    },
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SerialSetter {
    SerialNum,
    SerialNumber,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum Missing {
    Class(&'static CStr),
    ClassSelector {
        class: &'static CStr,
        selector: &'static CStr,
    },
    InstanceSelector {
        class: &'static CStr,
        selector: &'static CStr,
    },
    SerialSetter(&'static CStr),
}

impl fmt::Display for Missing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Class(class) => {
                write!(f, "missing Objective-C class {}", class.to_string_lossy())
            }
            Self::ClassSelector { class, selector } => write!(
                f,
                "missing Objective-C class selector +[{} {}]",
                class.to_string_lossy(),
                selector.to_string_lossy()
            ),
            Self::InstanceSelector { class, selector } => write!(
                f,
                "missing Objective-C instance selector -[{} {}]",
                class.to_string_lossy(),
                selector.to_string_lossy()
            ),
            Self::SerialSetter(class) => write!(
                f,
                "missing Objective-C serial setter -[{} setSerialNum:] and -[{} setSerialNumber:]",
                class.to_string_lossy(),
                class.to_string_lossy()
            ),
        }
    }
}

trait RuntimeProbe {
    fn has_class(&self, class: &CStr) -> bool;
    fn has_class_selector(&self, class: &CStr, selector: &CStr) -> bool;
    fn has_instance_selector(&self, class: &CStr, selector: &CStr) -> bool;
}

struct ObjcRuntime;

impl RuntimeProbe for ObjcRuntime {
    fn has_class(&self, class: &CStr) -> bool {
        AnyClass::get(class).is_some()
    }

    fn has_class_selector(&self, class: &CStr, selector: &CStr) -> bool {
        AnyClass::get(class).is_some_and(|cls| cls.metaclass().responds_to(Sel::register(selector)))
    }

    fn has_instance_selector(&self, class: &CStr, selector: &CStr) -> bool {
        AnyClass::get(class).is_some_and(|cls| cls.responds_to(Sel::register(selector)))
    }
}

fn check_runtime(probe: &impl RuntimeProbe) -> Result<SerialSetter, Missing> {
    for spec in &REQUIRED_CLASSES {
        if !probe.has_class(spec.name) {
            return Err(Missing::Class(spec.name));
        }
        for &selector in spec.class_selectors {
            if !probe.has_class_selector(spec.name, selector) {
                return Err(Missing::ClassSelector {
                    class: spec.name,
                    selector,
                });
            }
        }
        for &selector in spec.instance_selectors {
            if !probe.has_instance_selector(spec.name, selector) {
                return Err(Missing::InstanceSelector {
                    class: spec.name,
                    selector,
                });
            }
        }
    }

    if probe.has_instance_selector(DESCRIPTOR, SERIAL_NUM) {
        Ok(SerialSetter::SerialNum)
    } else if probe.has_instance_selector(DESCRIPTOR, SERIAL_NUMBER) {
        Ok(SerialSetter::SerialNumber)
    } else {
        Err(Missing::SerialSetter(DESCRIPTOR))
    }
}

#[derive(Clone, Copy)]
pub(super) struct VirtualDisplayClasses {
    pub(super) descriptor: &'static AnyClass,
    pub(super) display: &'static AnyClass,
    pub(super) mode: &'static AnyClass,
    pub(super) settings: &'static AnyClass,
    pub(super) serial_setter: SerialSetter,
}

fn probe_live() -> Result<VirtualDisplayClasses, Missing> {
    let serial_setter = check_runtime(&ObjcRuntime)?;
    let class = |name| AnyClass::get(name).ok_or(Missing::Class(name));
    Ok(VirtualDisplayClasses {
        descriptor: class(DESCRIPTOR)?,
        display: class(DISPLAY)?,
        mode: class(MODE)?,
        settings: class(SETTINGS)?,
        serial_setter,
    })
}

pub(super) fn verified() -> Option<VirtualDisplayClasses> {
    static RESULT: OnceLock<Result<VirtualDisplayClasses, Missing>> = OnceLock::new();
    match RESULT.get_or_init(probe_live) {
        Ok(classes) => Some(*classes),
        Err(error) => {
            tracing::warn!("CGVirtualDisplay preflight failed: {error}");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    struct FakeRuntime {
        classes: HashSet<&'static CStr>,
        class_selectors: HashSet<(&'static CStr, &'static CStr)>,
        instance_selectors: HashSet<(&'static CStr, &'static CStr)>,
    }

    impl FakeRuntime {
        fn complete() -> Self {
            let mut classes = HashSet::new();
            let mut class_selectors = HashSet::new();
            let mut instance_selectors = HashSet::new();
            for spec in &REQUIRED_CLASSES {
                classes.insert(spec.name);
                for &sel in spec.class_selectors {
                    class_selectors.insert((spec.name, sel));
                }
                for &sel in spec.instance_selectors {
                    instance_selectors.insert((spec.name, sel));
                }
            }
            instance_selectors.insert((DESCRIPTOR, SERIAL_NUM));
            Self {
                classes,
                class_selectors,
                instance_selectors,
            }
        }
    }

    impl RuntimeProbe for FakeRuntime {
        fn has_class(&self, class: &CStr) -> bool {
            self.classes.contains(class)
        }

        fn has_class_selector(&self, class: &CStr, selector: &CStr) -> bool {
            self.class_selectors.contains(&(class, selector))
        }

        fn has_instance_selector(&self, class: &CStr, selector: &CStr) -> bool {
            self.instance_selectors.contains(&(class, selector))
        }
    }

    #[test]
    fn all_present_prefers_set_serial_num() {
        let mut rt = FakeRuntime::complete();
        assert_eq!(check_runtime(&rt), Ok(SerialSetter::SerialNum));
        rt.instance_selectors.insert((DESCRIPTOR, SERIAL_NUMBER));
        assert_eq!(check_runtime(&rt), Ok(SerialSetter::SerialNum));
    }

    #[test]
    fn any_missing_class_returns_err_naming_it() {
        for spec in &REQUIRED_CLASSES {
            let mut rt = FakeRuntime::complete();
            rt.classes.remove(spec.name);
            let err = check_runtime(&rt).unwrap_err();
            assert_eq!(err, Missing::Class(spec.name));
            assert!(err.to_string().contains(&*spec.name.to_string_lossy()));
        }
    }

    #[test]
    fn any_missing_class_selector_returns_err_naming_symbol() {
        for spec in &REQUIRED_CLASSES {
            for &sel in spec.class_selectors {
                let mut rt = FakeRuntime::complete();
                rt.class_selectors.remove(&(spec.name, sel));
                let err = check_runtime(&rt).unwrap_err();
                assert_eq!(
                    err,
                    Missing::ClassSelector {
                        class: spec.name,
                        selector: sel,
                    }
                );
                let text = err.to_string();
                assert!(text.contains(&*spec.name.to_string_lossy()), "{text}");
                assert!(text.contains(&*sel.to_string_lossy()), "{text}");
            }
        }
    }

    #[test]
    fn any_missing_instance_selector_returns_err_naming_symbol() {
        for spec in &REQUIRED_CLASSES {
            for &sel in spec.instance_selectors {
                let mut rt = FakeRuntime::complete();
                rt.instance_selectors.remove(&(spec.name, sel));
                let err = check_runtime(&rt).unwrap_err();
                assert_eq!(
                    err,
                    Missing::InstanceSelector {
                        class: spec.name,
                        selector: sel,
                    }
                );
                let text = err.to_string();
                assert!(text.contains(&*spec.name.to_string_lossy()), "{text}");
                assert!(text.contains(&*sel.to_string_lossy()), "{text}");
            }
        }
    }

    #[test]
    fn serial_number_fallback_accepted_when_serial_num_absent() {
        let mut rt = FakeRuntime::complete();
        rt.instance_selectors.remove(&(DESCRIPTOR, SERIAL_NUM));
        rt.instance_selectors.insert((DESCRIPTOR, SERIAL_NUMBER));
        assert_eq!(check_runtime(&rt), Ok(SerialSetter::SerialNumber));
    }

    #[test]
    fn missing_both_serial_setters_returns_err() {
        let mut rt = FakeRuntime::complete();
        rt.instance_selectors.remove(&(DESCRIPTOR, SERIAL_NUM));
        let err = check_runtime(&rt).unwrap_err();
        assert_eq!(err, Missing::SerialSetter(DESCRIPTOR));
        let text = err.to_string();
        assert!(text.contains("setSerialNum:"), "{text}");
        assert!(text.contains("setSerialNumber:"), "{text}");
    }

    #[test]
    fn live_macos_runtime_passes_preflight() {
        let verified = probe_live().expect("CoreGraphics CGVirtualDisplay classes and selectors");
        assert!(matches!(
            verified.serial_setter,
            SerialSetter::SerialNum | SerialSetter::SerialNumber
        ));
    }
}
