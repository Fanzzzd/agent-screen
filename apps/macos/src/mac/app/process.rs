use super::main_executable;
use objc2_app_kit::NSRunningApplication;
use std::path::{Path, PathBuf};

/// Every running instance of the app at `bundle`. Reads the process table
/// rather than asking AppKit for every running app and its bundle, which
/// takes tens of milliseconds on a busy Mac; launch_app asks every 20 ms
/// while an app starts, so this is safe to call off the main thread too.
pub fn running_pids(bundle: &Path) -> Vec<i32> {
    processes_of(bundle)
        .into_iter()
        // A command-line run of the same binary isn't the app.
        .filter(|&pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some())
        .collect()
}

/// Every process running the bundle's main executable, also one that
/// hasn't registered as an app yet, as in its first moments.
pub fn processes_of(bundle: &Path) -> Vec<i32> {
    let Some(executable) = cached_main_executable(bundle) else {
        return Vec::new();
    };
    let wanted = executable.as_os_str().as_encoded_bytes();
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    process_ids()
        .into_iter()
        .filter(|&pid| pid_matches_executable(pid, wanted, &mut buffer))
        .collect()
}

/// Whether one known `pid` is still a running app instance of `bundle`,
/// without scanning every process on the Mac.
pub fn is_bundle_pid_running(pid: i32, bundle: &Path) -> bool {
    let Some(executable) = cached_main_executable(bundle) else {
        return false;
    };
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    pid_matches_executable(pid, executable.as_os_str().as_encoded_bytes(), &mut buffer)
        && NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
}

fn pid_matches_executable(pid: i32, wanted: &[u8], buffer: &mut [u8]) -> bool {
    matches!(
        check_pid_executable(pid, wanted, buffer),
        PidPathCheck::Match
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PidPathCheck {
    Match,
    Other,
    /// Launch trampoline (such as `/usr/libexec/xpcproxy`) that may `exec()`
    /// into the target binary under the same PID; never cached as unrelated.
    Trampoline,
    Failed,
}

fn is_launch_trampoline(path: &[u8]) -> bool {
    matches!(path.rsplit(|&b| b == b'/').next(), Some(b"xpcproxy"))
}

pub(super) fn classify_pid_path(path: &[u8], wanted: &[u8]) -> PidPathCheck {
    if path == wanted {
        PidPathCheck::Match
    } else if is_launch_trampoline(path) {
        PidPathCheck::Trampoline
    } else {
        PidPathCheck::Other
    }
}

fn check_pid_executable(pid: i32, wanted: &[u8], buffer: &mut [u8]) -> PidPathCheck {
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        PidPathCheck::Failed
    } else {
        classify_pid_path(&buffer[..length as usize], wanted)
    }
}

/// Incremental 20 ms process poller for `launch_app`. Records only PIDs that
/// were already running another non-trampoline executable during the first
/// (pre-launch) scan, evicting any PID that exits. Every launch trampoline
/// (such as `/usr/libexec/xpcproxy`, even if already present at the first
/// scan), every PID whose `proc_pidpath` failed, and every PID that appears
/// after the first scan is re-checked on every 20 ms tick so cold launches are
/// never delayed.
pub struct ProcessWatch {
    wanted: Option<Vec<u8>>,
    only: Option<i32>,
    seeded: bool,
    preexisting_other: std::collections::HashSet<i32>,
}

impl ProcessWatch {
    pub fn new(bundle: &Path, only: Option<i32>) -> Self {
        let wanted =
            cached_main_executable(bundle).map(|p| p.as_os_str().as_encoded_bytes().to_vec());
        Self::with_wanted(wanted, only)
    }

    pub(super) fn with_wanted(wanted: Option<Vec<u8>>, only: Option<i32>) -> Self {
        Self {
            wanted,
            only,
            seeded: false,
            preexisting_other: std::collections::HashSet::new(),
        }
    }

    /// Running app PIDs matching the bundle (and `only` if set), matching
    /// `running_pids(bundle)` without re-probing pre-existing unrelated PIDs.
    pub fn poll_running_pids(&mut self) -> Vec<i32> {
        let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
        self.poll_with(
            process_ids,
            |pid, wanted| check_pid_executable(pid, wanted, &mut buffer),
            |pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some(),
        )
    }

    pub(super) fn poll_with(
        &mut self,
        list_pids: impl FnOnce() -> Vec<i32>,
        mut check_path: impl FnMut(i32, &[u8]) -> PidPathCheck,
        mut is_app: impl FnMut(i32) -> bool,
    ) -> Vec<i32> {
        let Some(wanted) = self.wanted.as_deref() else {
            return Vec::new();
        };
        if let Some(only) = self.only {
            return if check_path(only, wanted) == PidPathCheck::Match && is_app(only) {
                vec![only]
            } else {
                Vec::new()
            };
        }
        let all = list_pids();
        if self.seeded {
            let present: std::collections::HashSet<i32> = all.iter().copied().collect();
            self.preexisting_other.retain(|pid| present.contains(pid));
        }
        let first_scan = !self.seeded;
        self.seeded = true;
        let mut found = Vec::new();
        for pid in all {
            if !first_scan && self.preexisting_other.contains(&pid) {
                continue;
            }
            match check_path(pid, wanted) {
                PidPathCheck::Match => {
                    if is_app(pid) {
                        found.push(pid);
                    }
                }
                PidPathCheck::Other => {
                    // Only cache PIDs confirmed unrelated before launch; every
                    // PID that appears later is re-checked on every tick.
                    if first_scan {
                        self.preexisting_other.insert(pid);
                    }
                }
                PidPathCheck::Trampoline | PidPathCheck::Failed => {}
            }
        }
        found
    }
}

fn cached_main_executable(bundle: &Path) -> Option<PathBuf> {
    use std::collections::HashMap;
    use std::sync::{LazyLock, Mutex};
    use std::time::SystemTime;
    type Entry = (Option<SystemTime>, Option<PathBuf>);
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);

    let plist_path = bundle.join("Contents/Info.plist");
    let mtime = std::fs::metadata(&plist_path)
        .ok()
        .and_then(|m| m.modified().ok());
    if let Some((cached_mtime, exe)) = CACHE.lock().unwrap_or_else(|e| e.into_inner()).get(bundle)
        && *cached_mtime == mtime
    {
        return exe.clone();
    }
    // Safari's /Applications entry is a link into a cryptex; the running
    // app reports where it really is.
    let canonical = std::fs::canonicalize(bundle).unwrap_or_else(|_| bundle.to_path_buf());
    let exe = main_executable(&canonical);
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if cache.len() > 256 {
        cache.clear();
    }
    cache.insert(bundle.to_path_buf(), (mtime, exe.clone()));
    exe
}

pub fn running_pid(bundle: &Path) -> Option<i32> {
    running_pids(bundle).into_iter().next()
}

/// Every process id on the Mac.
fn process_ids() -> Vec<i32> {
    let mut pids = vec![0i32; 4096];
    let bytes = unsafe {
        libc::proc_listallpids(
            pids.as_mut_ptr().cast(),
            (pids.len() * std::mem::size_of::<i32>()) as i32,
        )
    };
    if bytes <= 0 {
        return Vec::new();
    }
    pids.truncate(bytes as usize);
    pids.retain(|&pid| pid > 0);
    pids
}

/// The executable a process runs.
pub fn process_path(pid: i32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length =
        unsafe { libc::proc_pidpath(pid, buffer.as_mut_ptr().cast(), buffer.len() as u32) };
    if length <= 0 {
        return None;
    }
    buffer.truncate(length as usize);
    Some(PathBuf::from(String::from_utf8(buffer).ok()?))
}

/// The pid of a process's parent.
pub fn parent_pid(pid: i32) -> Option<i32> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as i32;
    let read = unsafe {
        libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTBSDINFO,
            0,
            (&mut info as *mut libc::proc_bsdinfo).cast(),
            size,
        )
    };
    (read == size).then_some(info.pbi_ppid as i32)
}

/// An audit token's eight words; word 7 is the pid version, which macOS
/// changes whenever it gives the pid to a new process.
type AuditToken = [u32; 8];

unsafe extern "C" {
    fn task_name_for_pid(
        target: libc::mach_port_t,
        pid: libc::c_int,
        name: *mut libc::mach_port_t,
    ) -> libc::kern_return_t;
    fn mach_port_deallocate(
        task: libc::mach_port_t,
        name: libc::mach_port_t,
    ) -> libc::kern_return_t;
}

/// `task_info` flavor for a task's audit token.
const TASK_AUDIT_TOKEN: libc::task_flavor_t = 15;

/// The pid version of the process that has `pid` now, one of this user's.
#[expect(
    deprecated,
    reason = "libc marks mach_task_self/task_for_pid deprecated in favour of mach2"
)]
pub fn pid_version(pid: i32) -> Option<u32> {
    let mut name: libc::mach_port_t = 0;
    // SAFETY: task_name_for_pid writes one port name; it is released below.
    let found = unsafe { task_name_for_pid(libc::mach_task_self(), pid, &mut name) };
    if found != libc::KERN_SUCCESS {
        return None;
    }
    let mut token: AuditToken = [0; 8];
    let mut count = 8 as libc::mach_msg_type_number_t;
    // SAFETY: task_info writes at most `count` words into `token`.
    let read = unsafe {
        libc::task_info(
            name,
            TASK_AUDIT_TOKEN,
            token.as_mut_ptr().cast(),
            &mut count,
        )
    };
    unsafe {
        mach_port_deallocate(libc::mach_task_self(), name);
    }
    (read == libc::KERN_SUCCESS && token[5] as i32 == pid).then_some(token[7])
}

/// The pid version of the process that opened Unix socket `fd`'s other
/// end, from its audit token when it connected.
pub fn peer_pid_version(fd: std::os::fd::RawFd) -> Option<u32> {
    let mut token: AuditToken = [0; 8];
    let mut size = std::mem::size_of::<AuditToken>() as libc::socklen_t;
    // SAFETY: getsockopt writes at most `size` bytes into `token`.
    let read = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (read == 0 && size as usize == std::mem::size_of::<AuditToken>()).then_some(token[7])
}

/// A process's arguments, its own path first.
pub fn arguments(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    let probe = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if probe != 0 || size < 4 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    // argc, the executable's path, padding, then argc strings.
    let argc = i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?) as usize;
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[path_end..];
    let start = rest.iter().position(|&b| b != 0)?;
    Some(
        rest[start..]
            .split(|&b| b == 0)
            .take(argc)
            .map(|a| String::from_utf8_lossy(a).into_owned())
            .collect(),
    )
}

/// Whether the app started less than `span` ago.
pub fn launched_within(pid: i32, span: std::time::Duration) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.launchDate())
        .is_some_and(|date| -date.timeIntervalSinceNow() < span.as_secs_f64())
}
