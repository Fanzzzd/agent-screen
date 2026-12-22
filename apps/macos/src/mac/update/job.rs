//! The launchd job Sparkle starts its installer with. The process table
//! can't show an installer that launchd has yet to start; the list of
//! launchd's jobs can. Sparkle 2.10.1 submits the job with these same calls
//! (`SUInstallerLauncher.m`), whose header says that a later macOS may drop
//! them, so they are looked up at run time.

use super::installer::Installer;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSDictionary, NSString};
use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

type Job = NSDictionary<NSString, AnyObject>;

struct Calls {
    /// `SMCopyAllJobDictionaries(domain)`: null when launchd doesn't say.
    copy_all: unsafe extern "C" fn(*const c_void) -> *mut NSArray<Job>,
    /// `SMJobRemove(domain, label, auth, wait, &error)`. In the user's domain
    /// it returns true even for a job that isn't there.
    remove:
        unsafe extern "C" fn(*const c_void, *const c_void, *const c_void, u8, *mut c_void) -> u8,
    user: usize,
    system: usize,
}

fn calls() -> Option<&'static Calls> {
    static CALLS: OnceLock<Option<Calls>> = OnceLock::new();
    CALLS.get_or_init(load).as_ref()
}

fn load() -> Option<Calls> {
    let path = c"/System/Library/Frameworks/ServiceManagement.framework/ServiceManagement";
    // SAFETY: `path` is a NUL-terminated C string literal.
    let lib = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) };
    if lib.is_null() {
        return None;
    }
    let find = |name: &std::ffi::CStr| {
        // SAFETY: `lib` is the live handle `dlopen` returned and is never closed; `name` is a NUL-terminated C string.
        let symbol = unsafe { libc::dlsym(lib, name.as_ptr()) };
        (!symbol.is_null()).then_some(symbol)
    };
    // SAFETY: each symbol is ServiceManagement's of that name: two functions with the C signatures in its header, and
    // two `CFStringRef` constants, read through their address. A failed lookup returns early.
    unsafe {
        Some(Calls {
            copy_all: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*const c_void) -> *mut NSArray<Job>,
            >(find(c"SMCopyAllJobDictionaries")?),
            remove: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(
                    *const c_void,
                    *const c_void,
                    *const c_void,
                    u8,
                    *mut c_void,
                ) -> u8,
            >(find(c"SMJobRemove")?),
            user: find(c"kSMDomainUserLaunchd")?.cast::<usize>().read(),
            system: find(c"kSMDomainSystemLaunchd")?.cast::<usize>().read(),
        })
    }
}

impl Installer {
    /// Whether launchd has no job for this app's installer, neither to start
    /// nor running. It is asked to remove one it has, which a later call
    /// then finds gone. Also false when launchd doesn't say.
    pub(super) fn withdraw(&self) -> bool {
        let Some(calls) = calls() else {
            tracing::warn!("update: macOS has no calls to list launchd's jobs");
            return false;
        };
        let label = NSString::from_str(&format!("{}-sparkle-updater", self.bundle_id));
        // Both, one after the other: each may have the job.
        [calls.user, calls.system]
            .map(|domain| self.withdraw_from(calls, domain, &label))
            .iter()
            .all(|gone| *gone)
    }

    fn withdraw_from(&self, calls: &Calls, domain: usize, label: &NSString) -> bool {
        let domain = domain as *const c_void;
        // SAFETY: `domain` is one of the framework's two constants. The result is null or a new CFArray of CFDictionary,
        // bridged to their Foundation classes, which the caller owns.
        let jobs = unsafe { Retained::from_raw((calls.copy_all)(domain)) };
        let Some(jobs) = jobs else {
            tracing::warn!("update: launchd doesn't list its jobs");
            return false;
        };
        let ours = jobs
            .iter()
            .any(|job| labelled(&job, label) && self.has(program(&job).as_deref()));
        if ours {
            tracing::info!("update: removing the cancelled installer's job from launchd");
            let label: *const NSString = label;
            // SAFETY: a live NSString is a CFString; no authorization and no error out-parameter are both allowed, and
            // 0 returns at once. The system's domain refuses this without an authorization.
            unsafe {
                (calls.remove)(
                    domain,
                    label.cast(),
                    std::ptr::null(),
                    0,
                    std::ptr::null_mut(),
                )
            };
        }
        !ours
    }

    /// Whether `program` is in this app. Every copy of the app has the same
    /// label, and the last one to launch an installer has the job. One
    /// without a program may be this app's.
    fn has(&self, program: Option<&Path>) -> bool {
        program.is_none_or(|program| {
            let real = fs_err::canonicalize(program);
            real.unwrap_or_else(|_| program.into())
                .starts_with(&self.bundle)
        })
    }
}

fn labelled(job: &Job, label: &NSString) -> bool {
    job.objectForKey(&NSString::from_str("Label"))
        .and_then(|value| value.downcast::<NSString>().ok())
        .is_some_and(|value| *value == *label)
}

fn program(job: &Job) -> Option<PathBuf> {
    let arguments = job.objectForKey(&NSString::from_str("ProgramArguments"))?;
    let arguments = arguments.downcast::<NSArray>().ok()?;
    let program = arguments.firstObject()?.downcast::<NSString>().ok()?;
    Some(program.to_string().into())
}
