//! The launchd job Sparkle starts its installer with. The process table
//! can't show an installer that launchd has yet to start; the list of
//! launchd's jobs can. launchd drops this kind of job, which runs only once,
//! as soon as its process exits or can't start.
//!
//! The job is only looked at, never removed. Sparkle 2.10.1 labels it
//! `<bundle id>-sparkle-updater` (`SUInstallerLauncher.m`), which every copy
//! of this app shares, and launchd removes by label: a copy that updates
//! itself meanwhile would lose its job.

use super::installer::Installer;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSDictionary, NSString};
use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

pub(super) type Job = NSDictionary<NSString, AnyObject>;

/// The header calls these deprecated and says that a later macOS drops
/// them, so they are looked up at run time.
struct Calls {
    /// `SMCopyAllJobDictionaries(domain)`: null when launchd doesn't say.
    copy_all: unsafe extern "C" fn(*const c_void) -> *mut NSArray<Job>,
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
    // SAFETY: each symbol is ServiceManagement's of that name: a function with the C signature in its header, and
    // two `CFStringRef` constants, read through their address. A failed lookup returns early.
    unsafe {
        Some(Calls {
            copy_all: std::mem::transmute::<
                *mut c_void,
                unsafe extern "C" fn(*const c_void) -> *mut NSArray<Job>,
            >(find(c"SMCopyAllJobDictionaries")?),
            user: find(c"kSMDomainUserLaunchd")?.cast::<usize>().read(),
            system: find(c"kSMDomainSystemLaunchd")?.cast::<usize>().read(),
        })
    }
}

/// The jobs in launchd's `domain`, None when launchd doesn't say.
fn jobs(calls: &Calls, domain: usize) -> Option<Retained<NSArray<Job>>> {
    // SAFETY: `domain` is one of the framework's two constants. The result is null or a new CFArray of CFDictionary,
    // bridged to their Foundation classes, which the caller owns.
    let jobs = unsafe { Retained::from_raw((calls.copy_all)(domain as *const c_void)) };
    if jobs.is_none() {
        tracing::warn!("update: launchd doesn't list its jobs");
    }
    jobs
}

impl Installer {
    pub(super) fn job_label(&self) -> String {
        format!("{}-sparkle-updater", self.bundle_id)
    }

    /// Whether launchd has no job for this app's installer, neither to start
    /// nor running. Also false when launchd doesn't say.
    pub(super) fn job_is_gone(&self) -> bool {
        let Some(calls) = calls() else {
            tracing::warn!("update: macOS has no call to list launchd's jobs");
            return false;
        };
        [calls.user, calls.system]
            .into_iter()
            .all(|domain| jobs(calls, domain).is_some_and(|jobs| !self.may_have_one_of(&jobs)))
    }

    pub(super) fn may_have_one_of(&self, jobs: &NSArray<Job>) -> bool {
        let label = NSString::from_str(&self.job_label());
        jobs.iter()
            .any(|job| labelled(&job, &label) && !self.is_of_another_copy(&job))
    }

    /// Whether `job` runs a program outside this app. A label names one job,
    /// so this app then has none. False for a job that doesn't name an
    /// existing file by its whole path: it may be this app's.
    fn is_of_another_copy(&self, job: &Job) -> bool {
        program(job)
            .filter(|program| program.is_absolute())
            .and_then(|program| fs_err::canonicalize(program).ok())
            .is_some_and(|program| program.is_file() && !program.starts_with(&self.bundle))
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
