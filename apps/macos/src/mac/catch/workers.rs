//! The run-loop threads that hold the catches' observers, one per app
//! (`agent_screen_model::catch_workers`). Registering an observer waits on
//! the app, a quarter second or more for one that is starting or busy,
//! and each notification asks the app about the window: none of it holds
//! up the main thread, which draws the menu bar icon and the Viewer, and
//! a slow app holds up only its own catches.

use agent_screen_model::catch_workers::{Assigned, Workers};
use objc2_core_foundation::CFString;
use std::ffi::c_void;
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRunLoopGetCurrent() -> *mut c_void;
    fn CFRunLoopRun();
    fn CFRunLoopStop(run_loop: *mut c_void);
    fn CFRunLoopWakeUp(run_loop: *mut c_void);
    fn CFRunLoopSourceCreate(
        allocator: *const c_void,
        order: isize,
        context: *mut SourceContext,
    ) -> *mut c_void;
    fn CFRunLoopSourceSignal(source: *mut c_void);
    fn CFRunLoopAddSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRunLoopRemoveSource(run_loop: *mut c_void, source: *mut c_void, mode: *const CFString);
    fn CFRelease(object: *const c_void);
    static kCFRunLoopDefaultMode: *const CFString;
}

/// `CFRunLoopSourceContext`, version 0.
#[repr(C)]
struct SourceContext {
    version: isize,
    info: *mut c_void,
    retain: *const c_void,
    release: *const c_void,
    copy_description: *const c_void,
    equal: *const c_void,
    hash: *const c_void,
    schedule: *const c_void,
    cancel: *const c_void,
    perform: extern "C" fn(*mut c_void),
}

type Job = Box<dyn FnOnce() + Send>;

/// A thread whose run loop runs the jobs sent to it and holds the
/// observers they add, until it is ended.
struct Worker {
    id: u64,
    jobs: Mutex<Sender<Job>>,
    run_loop: usize,
    source: usize,
}

/// Runs the jobs sent so far, on the worker's thread. `info` is its
/// receiver.
extern "C" fn perform(info: *mut c_void) {
    // SAFETY: `info` is the worker's receiver, boxed by `Worker::start`
    // and freed only after its run loop, which calls this, has stopped.
    let jobs = unsafe { &*info.cast::<Receiver<Job>>() };
    while let Ok(job) = jobs.try_recv() {
        job();
    }
}

impl Worker {
    fn start(id: u64) -> Option<Arc<Self>> {
        let (tx, rx) = std::sync::mpsc::channel::<Job>();
        let (ready, started) = std::sync::mpsc::channel::<(usize, usize)>();
        std::thread::Builder::new()
            .name(format!("agent-screen-catch-{id}"))
            // SAFETY: the run loop source and its context live on this
            // thread until the loop stops; `perform` reads `jobs` only
            // while the loop runs, and it is freed after.
            .spawn(move || unsafe {
                let jobs = Box::into_raw(Box::new(rx));
                let mut context = SourceContext {
                    version: 0,
                    info: jobs.cast(),
                    retain: std::ptr::null(),
                    release: std::ptr::null(),
                    copy_description: std::ptr::null(),
                    equal: std::ptr::null(),
                    hash: std::ptr::null(),
                    schedule: std::ptr::null(),
                    cancel: std::ptr::null(),
                    perform,
                };
                let source = CFRunLoopSourceCreate(std::ptr::null(), 0, &raw mut context);
                let run_loop = CFRunLoopGetCurrent();
                CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode);
                if ready.send((run_loop as usize, source as usize)).is_err() {
                    log::warn!("catch: worker {id} wasn't waited for");
                }
                // The source keeps the loop running until `end` stops it.
                CFRunLoopRun();
                CFRunLoopRemoveSource(run_loop, source, kCFRunLoopDefaultMode);
                CFRelease(source);
                drop(Box::from_raw(jobs));
                log::debug!("catch: worker {id} ended");
            })
            .ok()?;
        let (run_loop, source) = started.recv().ok()?;
        log::debug!("catch: worker {id} started");
        Some(Arc::new(Self {
            id,
            jobs: Mutex::new(tx),
            run_loop,
            source,
        }))
    }

    fn send(&self, job: Job) {
        let sent = self
            .jobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .send(job);
        if sent.is_err() {
            log::warn!("catch: worker {} has ended", self.id);
            return;
        }
        // SAFETY: the source and run loop live until the loop stops, which
        // only `end`'s job, sent after every other, does.
        unsafe {
            CFRunLoopSourceSignal(self.source as *mut c_void);
            CFRunLoopWakeUp(self.run_loop as *mut c_void);
        }
    }

    /// Stop the run loop once the jobs sent before have run.
    fn end(&self) {
        // SAFETY: runs on the worker's own thread, inside its run loop.
        self.send(Box::new(|| unsafe { CFRunLoopStop(CFRunLoopGetCurrent()) }));
    }
}

/// The running workers and which app's catches each holds.
static DISPATCH: Mutex<(Workers, Vec<Arc<Worker>>)> = Mutex::new((Workers::new(), Vec::new()));

/// A catch's place on its app's worker, held while the catch lives.
pub(super) struct Lease {
    pid: i32,
    worker: Arc<Worker>,
}

/// A place for a catch of `pid` on its app's worker, started if none runs.
pub(super) fn lease(pid: i32) -> Option<Lease> {
    let mut dispatch = DISPATCH
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let worker = match dispatch.0.assign(pid) {
        Assigned::Existing(id) => dispatch.1.iter().find(|w| w.id == id).cloned(),
        Assigned::New(id) => {
            let started = Worker::start(id);
            if let Some(worker) = &started {
                dispatch.1.push(Arc::clone(worker));
            }
            started
        }
    };
    if let Some(worker) = worker {
        return Some(Lease { pid, worker });
    }
    log::warn!("catch: no worker for pid {pid}");
    if let Some(id) = dispatch.0.release(pid) {
        dispatch.1.retain(|w| w.id != id);
    }
    None
}

impl Lease {
    /// Run `job` on the worker, after the jobs sent before.
    pub(super) fn run(&self, job: impl FnOnce() + Send + 'static) {
        self.worker.send(Box::new(job));
    }

    /// `job`'s answer from the worker.
    pub(super) async fn ask<T: Send + 'static>(
        &self,
        job: impl FnOnce() -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = futures::channel::oneshot::channel();
        self.run(move || {
            // The caller may have stopped waiting.
            let _unheard = tx.send(job());
        });
        rx.await.ok()
    }
}

impl Drop for Lease {
    /// The worker ends after the jobs sent before, the catch's teardown
    /// among them, when this was its last catch.
    fn drop(&mut self) {
        let ended = {
            let mut dispatch = DISPATCH
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            dispatch.0.release(self.pid).and_then(|id| {
                let at = dispatch.1.iter().position(|w| w.id == id)?;
                Some(dispatch.1.remove(at))
            })
        };
        if let Some(worker) = ended {
            worker.end();
        }
    }
}
