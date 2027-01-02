use super::main_executable;
use objc2_app_kit::NSRunningApplication;
use std::ffi::OsString;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};

/// Every running instance of the app at `bundle`. Reads the process table
/// rather than asking AppKit for every running app and its bundle, which
/// takes tens of milliseconds on a busy Mac; `launch_app` asks every 20 ms
/// while an app starts, so this is safe to call off the main thread too.
pub(crate) fn running_pids(bundle: &Path) -> Vec<i32> {
    processes_of(bundle)
        .into_iter()
        // A command-line run of the same binary isn't the app.
        .filter(|&pid| NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some())
        .collect()
}

/// Every process running the bundle's main executable, also one that
/// hasn't registered as an app yet, as in its first moments.
pub(crate) fn processes_of(bundle: &Path) -> Vec<i32> {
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
pub(crate) fn is_bundle_pid_running(pid: i32, bundle: &Path) -> bool {
    if crate::mac::devtools::is_piped_agents(pid) {
        return true;
    }
    let Some(executable) = cached_main_executable(bundle) else {
        return false;
    };
    let mut buffer = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    pid_matches_executable(pid, executable.as_os_str().as_encoded_bytes(), &mut buffer)
        && NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
}

pub(crate) fn is_pid_running(pid: i32) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid).is_some()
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

/// Fill `buffer` with the executable path of `pid`: its length, None when
/// the process is gone or not ours to read.
pub(super) fn pid_path_into(pid: i32, buffer: &mut [u8]) -> Option<usize> {
    // SAFETY: `buffer` is writable for the `buffersize` bytes passed; the call writes at most that many and returns how many, or 0 or less on failure.
    let length = unsafe {
        libc::proc_pidpath(
            pid,
            buffer.as_mut_ptr().cast(),
            crate::num::buffer_len_u32(buffer.len()),
        )
    };
    crate::num::nonneg(length).filter(|&n| n > 0)
}

fn check_pid_executable(pid: i32, wanted: &[u8], buffer: &mut [u8]) -> PidPathCheck {
    match pid_path_into(pid, buffer) {
        None => PidPathCheck::Failed,
        Some(length) => classify_pid_path(&buffer[..length], wanted),
    }
}

/// Incremental 20 ms process poller for `launch_app`. Records only PIDs that
/// were already running another non-trampoline executable during the first
/// (pre-launch) scan, evicting any PID that exits. Every launch trampoline
/// (such as `/usr/libexec/xpcproxy`, even if already present at the first
/// scan), every PID whose `proc_pidpath` failed, and every PID that appears
/// after the first scan is re-checked on every 20 ms tick so cold launches are
/// never delayed.
pub(crate) struct ProcessWatch {
    wanted: Option<Vec<u8>>,
    only: Option<i32>,
    seeded: bool,
    preexisting_other: std::collections::HashSet<i32>,
}

impl ProcessWatch {
    pub(crate) fn new(bundle: &Path, only: Option<i32>) -> Self {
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
    pub(crate) fn poll_running_pids(&mut self) -> Vec<i32> {
        if let Some(only) = self
            .only
            .filter(|&pid| crate::mac::devtools::is_piped_agents(pid))
        {
            return vec![only];
        }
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
    use parking_lot::Mutex;
    use std::collections::HashMap;
    use std::sync::LazyLock;
    use std::time::SystemTime;
    type Entry = (Option<SystemTime>, Option<PathBuf>);
    static CACHE: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);

    let plist_path = bundle.join("Contents/Info.plist");
    let mtime = fs_err::metadata(&plist_path)
        .ok()
        .and_then(|m| m.modified().ok());
    if let Some((cached_mtime, exe)) = CACHE.lock().get(bundle)
        && *cached_mtime == mtime
    {
        return exe.clone();
    }
    // Safari's /Applications entry is a link into a cryptex; the running
    // app reports where it really is.
    let canonical = fs_err::canonicalize(bundle).unwrap_or_else(|_| bundle.to_path_buf());
    let exe = main_executable(&canonical);
    let mut cache = CACHE.lock();
    if cache.len() > 256 {
        cache.clear();
    }
    cache.insert(bundle.to_path_buf(), (mtime, exe.clone()));
    exe
}

pub(crate) fn running_pid(bundle: &Path) -> Option<i32> {
    running_pids(bundle).into_iter().next()
}

/// Every process id on the Mac, empty when macOS doesn't say.
pub(crate) fn process_ids() -> Vec<i32> {
    all_process_ids().unwrap_or_default()
}

/// Every process id on the Mac, or why the list isn't known to be whole.
pub(crate) fn all_process_ids() -> io::Result<Vec<i32>> {
    whole_list(|pids| {
        // SAFETY: `pids` is writable for the byte size passed (its length times four); the call writes at most that
        // many bytes and returns how many pids it wrote, or 0 or less on failure.
        let count = unsafe {
            libc::proc_listallpids(
                pids.as_mut_ptr().cast(),
                crate::num::buffer_len_i32(size_of_val(pids)),
            )
        };
        match crate::num::nonneg(count) {
            Some(count) if count > 0 => Ok(count),
            _ => Err(io::Error::last_os_error()),
        }
    })
}

/// How often a list that isn't whole is read again.
const LIST_TRIES: u32 = 4;

/// The pids `fill` writes, read again with more room while they fill all of
/// it, and again when it fails or leaves out this very process.
pub(super) fn whole_list(
    mut fill: impl FnMut(&mut [i32]) -> io::Result<usize>,
) -> io::Result<Vec<i32>> {
    let own = std::process::id().cast_signed();
    let mut room = 4096;
    let mut failed = None;
    for _ in 0..LIST_TRIES {
        let mut pids = vec![0i32; room];
        match fill(&mut pids) {
            Ok(count) if count < room => {
                pids.truncate(count);
                pids.retain(|&pid| pid > 0);
                if pids.contains(&own) {
                    return Ok(pids);
                }
            }
            Ok(_) => room *= 4,
            Err(error) => failed = Some(error),
        }
    }
    Err(failed.unwrap_or_else(|| io::Error::other("the process list isn't whole")))
}

/// The executable a process runs.
pub(crate) fn process_path(pid: i32) -> Option<PathBuf> {
    executable(pid).ok()
}

/// The executable a process runs, any user's. `ESRCH` for one that exited,
/// waited for by its parent or not.
pub(crate) fn executable(pid: i32) -> io::Result<PathBuf> {
    let mut buffer = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let length = pid_path_into(pid, &mut buffer).ok_or_else(io::Error::last_os_error)?;
    buffer.truncate(length);
    Ok(PathBuf::from(OsString::from_vec(buffer)))
}

/// The first 15 bytes of a process's name, any user's: macOS keeps
/// `proc_bsdinfo` of another user's from this one (`EPERM`), but not its
/// short form.
pub(crate) fn short_name(pid: i32) -> io::Result<String> {
    // SAFETY: `proc_bsdshortinfo` is a plain C struct of integers and a byte array, which is what this flavor fills.
    let info: libc::proc_bsdshortinfo = unsafe { process_info(pid, libc::PROC_PIDT_SHORTBSDINFO) }?;
    let name: Vec<u8> = info
        .pbsi_comm
        .iter()
        .map(|c| c.to_ne_bytes()[0])
        .take_while(|&b| b != 0)
        .collect();
    Ok(String::from_utf8_lossy(&name).into_owned())
}

/// The pid of a process's parent.
pub(crate) fn parent_pid(pid: i32) -> Option<i32> {
    let info = bsd_info(pid).ok()?;
    i32::try_from(info.pbi_ppid).ok()
}

/// Monotonic kernel process start timestamp in microseconds for `pid`.
pub(crate) fn process_start_us(pid: i32) -> Option<u64> {
    process_start(pid).ok()
}

/// `process_start_us`, or why macOS doesn't say: `EPERM` for another
/// user's process, `ESRCH` for one that exited.
pub(crate) fn process_start(pid: i32) -> io::Result<u64> {
    let info = bsd_info(pid)?;
    Ok(info
        .pbi_start_tvsec
        .saturating_mul(1_000_000)
        .saturating_add(info.pbi_start_tvusec))
}

/// Live OS process identity for `pid` (start timestamp, Mach pid version, and
/// live bundle id) used to detect PID reuse before authorizing late windows.
pub(crate) fn process_identity(pid: i32) -> Option<agent_screen_model::launch::ProcessIdentity> {
    let start_time_us = process_start_us(pid)?;
    Some(agent_screen_model::launch::ProcessIdentity {
        pid,
        start_time_us: Some(start_time_us),
        pid_version: pid_version(pid),
        bundle_id: super::bundle_id(pid),
    })
}

fn bsd_info(pid: i32) -> io::Result<libc::proc_bsdinfo> {
    // SAFETY: `proc_bsdinfo` is a plain C struct of integers and byte arrays, which is what this flavor fills.
    unsafe { process_info(pid, libc::PROC_PIDTBSDINFO) }
}

/// `proc_pidinfo`'s answer of `flavor`.
///
/// # Safety
///
/// `T` is the C struct `flavor` fills, and valid with any bytes.
unsafe fn process_info<T>(pid: i32, flavor: i32) -> io::Result<T> {
    let mut info = std::mem::MaybeUninit::<T>::zeroed();
    let size = crate::num::buffer_len_i32(size_of::<T>());
    // SAFETY: `info` is writable for the `size` bytes passed, and the call writes at most that many.
    let read = unsafe { libc::proc_pidinfo(pid, flavor, 0, info.as_mut_ptr().cast(), size) };
    if read != size {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: zeroed and then filled, and the caller vouches that `T` is valid with any bytes.
    Ok(unsafe { info.assume_init() })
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
pub(crate) fn pid_version(pid: i32) -> Option<u32> {
    let mut name: libc::mach_port_t = 0;
    // SAFETY: `name` is a live port slot the call writes one port name into; `mach_task_self()` is this process's own task port. The name is released below.
    let found = unsafe { task_name_for_pid(libc::mach_task_self(), pid, &raw mut name) };
    if found != libc::KERN_SUCCESS {
        return None;
    }
    let mut token: AuditToken = [0; 8];
    let mut count = 8 as libc::mach_msg_type_number_t;
    // SAFETY: `token` has room for the 8 words `count` says, and `task_info` writes at most that many; `name` is the
    // port name obtained above and not yet released.
    let read = unsafe {
        libc::task_info(
            name,
            TASK_AUDIT_TOKEN,
            token.as_mut_ptr().cast(),
            &raw mut count,
        )
    };
    // SAFETY: `name` is the send right `task_name_for_pid` gave this process and is released exactly once, here.
    unsafe {
        mach_port_deallocate(libc::mach_task_self(), name);
    }
    // Word 5 of the token is the pid, stored unsigned.
    (read == libc::KERN_SUCCESS && i32::try_from(token[5]) == Ok(pid)).then_some(token[7])
}

/// The pid version of the process that opened Unix socket `fd`'s other
/// end, from its audit token when it connected.
pub(crate) fn peer_pid_version(fd: std::os::fd::RawFd) -> Option<u32> {
    let mut token: AuditToken = [0; 8];
    let token_size = size_of::<AuditToken>();
    let mut size = libc::socklen_t::try_from(token_size).ok()?;
    // SAFETY: `token` is writable for the `size` bytes passed (its own size), and `getsockopt` writes at most that many and updates `size`.
    let read = unsafe {
        libc::getsockopt(
            fd,
            libc::SOL_LOCAL,
            libc::LOCAL_PEERTOKEN,
            token.as_mut_ptr().cast(),
            &raw mut size,
        )
    };
    (read == 0 && usize::try_from(size) == Ok(token_size)).then_some(token[7])
}

/// A process's arguments, its own path first. None when macOS doesn't give
/// all of them.
pub(crate) fn arguments(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size: libc::size_t = 0;
    // SAFETY: `mib` is a 3-entry MIB array, as the count says; a null output buffer asks only for the needed size, which the call writes to `size`.
    let probe = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            std::ptr::null_mut(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if probe != 0 || size < 4 {
        return None;
    }
    let mut buffer = vec![0u8; size];
    // SAFETY: `buffer` is writable for the `size` bytes it was allocated with and `size` holds that count; the call
    // writes at most that many and updates `size` to the bytes written.
    let read = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if read != 0 {
        return None;
    }
    buffer.truncate(size);
    arguments_in(&buffer)
}

/// The arguments in what `KERN_PROCARGS2` gives: argc, the executable's
/// path, padding, then argc strings that each end with a NUL. None when some
/// are missing or cut off.
pub(super) fn arguments_in(buffer: &[u8]) -> Option<Vec<String>> {
    let argc = usize::try_from(i32::from_ne_bytes(buffer.get(..4)?.try_into().ok()?)).ok()?;
    let rest = &buffer[4..];
    let path_end = rest.iter().position(|&b| b == 0)?;
    let rest = &rest[path_end..];
    let start = rest.iter().position(|&b| b != 0)?;
    let arguments: Vec<String> = rest[start..]
        .split_inclusive(|&b| b == 0)
        .take(argc)
        .filter_map(|a| a.strip_suffix(&[0]))
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect();
    (arguments.len() == argc).then_some(arguments)
}

/// Whether the app started less than `span` ago.
pub(crate) fn launched_within(pid: i32, span: std::time::Duration) -> bool {
    NSRunningApplication::runningApplicationWithProcessIdentifier(pid)
        .and_then(|app| app.launchDate())
        .is_some_and(|date| -date.timeIntervalSinceNow() < span.as_secs_f64())
}
