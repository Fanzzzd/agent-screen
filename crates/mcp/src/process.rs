//! Who a pid is: the process's start time and executable, which a pid that
//! macOS gave to a new process doesn't share, and when this Mac booted.

use serde::{Deserialize, Serialize};
use std::time::SystemTime;

/// One process, as opposed to its pid, which macOS reuses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    /// Microseconds since 1970 when the process started.
    pub start_us: u64,
    pub executable: String,
}

/// Microseconds since 1970 when the process that has `pid` now started;
/// `None` when none runs. Unlike `identity`, it still answers once the
/// process's executable is replaced or gone, which macOS then has no path
/// for: an app update does that to the app's own MCP processes.
#[cfg(target_os = "macos")]
pub fn start_us(pid: i64) -> Option<u64> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 0)?;
    // SAFETY: proc_bsdinfo is plain C data, for which all-zero bytes are a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`, which is exactly `size` bytes long, and the pointer stays valid for the call.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    (read == size).then(|| info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec)
}

/// The identity of the process that has `pid` now; `None` when none runs
/// or macOS won't say.
#[cfg(target_os = "macos")]
pub fn identity(pid: i64) -> Option<Identity> {
    let start_us = start_us(pid)?;
    let pid = i32::try_from(pid).ok()?;
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let capacity = u32::try_from(path.len()).ok()?;
    // SAFETY: proc_pidpath writes at most `capacity` bytes into `path`, which holds that many, and the pointer stays valid for the call.
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), capacity) };
    let length = usize::try_from(length).ok().filter(|n| *n > 0)?;
    Some(Identity {
        start_us,
        executable: String::from_utf8_lossy(&path[..length]).into_owned(),
    })
}

#[cfg(windows)]
pub fn identity(pid: i64) -> Option<Identity> {
    use std::os::windows::io::{FromRawHandle, OwnedHandle};
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, FILETIME, GetLastError};
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// Microseconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
    const FILETIME_UNIX_EPOCH_US: u64 = 11_644_473_600_000_000;

    let pid = u32::try_from(pid).ok().filter(|p| *p > 0)?;
    // SAFETY: Opening a process with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: `OpenProcess` gave this function `handle` to close.
    let _guard = unsafe { OwnedHandle::from_raw_handle(handle) };

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `handle` is valid and all four `FILETIME` out-pointers are valid writable locals.
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &raw mut creation,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    let ticks_100ns =
        (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
    let start_us = (ticks_100ns / 10).checked_sub(FILETIME_UNIX_EPOCH_US)?;

    let mut capacity = 1024usize;
    let executable = loop {
        let mut buf = vec![0u16; capacity];
        let mut len = u32::try_from(buf.len()).ok()?;
        // SAFETY: `buf` holds `len` writable UTF-16 code units for `QueryFullProcessImageNameW`.
        let ok = unsafe { QueryFullProcessImageNameW(handle, 0, buf.as_mut_ptr(), &raw mut len) };
        if ok != 0 {
            let len = usize::try_from(len)
                .ok()
                .filter(|n| *n > 0 && *n <= buf.len())?;
            break String::from_utf16_lossy(&buf[..len]);
        }
        // SAFETY: Reading the thread-local error code immediately after a failed Win32 call.
        if unsafe { GetLastError() } == ERROR_INSUFFICIENT_BUFFER && capacity < 32_768 {
            capacity *= 2;
            continue;
        }
        return None;
    };

    Some(Identity {
        start_us,
        executable,
    })
}

#[cfg(any(target_os = "linux", test))]
/// Extract `starttime` (field 22, clock ticks since boot) from `/proc/<pid>/stat`.
/// Splits after the final `)` so spaces or parentheses inside `comm` never shift fields.
fn parse_proc_stat_starttime(stat: &str) -> Option<u64> {
    let close = stat.rfind(')')?;
    let after = stat.get(close + 1..)?.trim_start();
    // Fields after `)` begin at field 3 (`state`), so field 22 (`starttime`) is index 19.
    after.split_ascii_whitespace().nth(19)?.parse().ok()
}

#[cfg(any(target_os = "linux", test))]
/// Extract `btime` (Unix epoch seconds at boot) from `/proc/stat`.
fn parse_proc_btime(proc_stat: &str) -> Option<u64> {
    proc_stat
        .lines()
        .find_map(|line| line.strip_prefix("btime "))
        .and_then(|s| s.trim().parse().ok())
        .filter(|secs| *secs > 0)
}

#[cfg(target_os = "linux")]
fn linux_boot_secs() -> Option<u64> {
    let text = fs_err::read_to_string("/proc/stat").ok()?;
    parse_proc_btime(&text)
}

#[cfg(target_os = "linux")]
pub fn identity(pid: i64) -> Option<Identity> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 0)?;
    let stat_path = format!("/proc/{pid}/stat");
    let stat_before = fs_err::read_to_string(&stat_path).ok()?;
    let starttime_ticks = parse_proc_stat_starttime(&stat_before)?;
    let executable = fs_err::read_link(format!("/proc/{pid}/exe"))
        .ok()?
        .to_string_lossy()
        .into_owned();
    if executable.is_empty() {
        return None;
    }
    // Re-read starttime after `/proc/<pid>/exe` so PID reuse between lookups is rejected.
    let stat_after = fs_err::read_to_string(&stat_path).ok()?;
    if parse_proc_stat_starttime(&stat_after) != Some(starttime_ticks) {
        return None;
    }
    let boot_secs = linux_boot_secs()?;
    // SAFETY: `sysconf(_SC_CLK_TCK)` is a read-only POSIX query for clock ticks per second.
    let ticks_per_sec = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
        .ok()
        .filter(|t| *t > 0)?;
    let offset_us = (u128::from(starttime_ticks) * 1_000_000) / u128::from(ticks_per_sec);
    let start_us = u64::try_from(u128::from(boot_secs) * 1_000_000 + offset_us).ok()?;
    Some(Identity {
        start_us,
        executable,
    })
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn identity(_pid: i64) -> Option<Identity> {
    None
}

/// When this Mac last booted.
#[cfg(target_os = "macos")]
pub fn boot_time() -> Option<SystemTime> {
    let mut mib = [libc::CTL_KERN, libc::KERN_BOOTTIME];
    // SAFETY: timeval is plain C data, for which all-zero bytes are a valid value.
    let mut boot: libc::timeval = unsafe { std::mem::zeroed() };
    let mut size = size_of::<libc::timeval>();
    // SAFETY: `mib` names two levels, as the count says; sysctl writes at most `size` bytes into `boot`, which is that
    // large, and updates `size`. No new value is passed in (null pointer, zero length).
    let result = unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            2,
            (&raw mut boot).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    if result != 0 {
        return None;
    }
    let seconds = u64::try_from(boot.tv_sec).ok().filter(|s| *s > 0)?;
    let micros = u32::try_from(boot.tv_usec).ok()?;
    Some(SystemTime::UNIX_EPOCH + std::time::Duration::new(seconds, micros * 1000))
}

#[cfg(windows)]
pub fn boot_time() -> Option<SystemTime> {
    use windows_sys::Win32::System::SystemInformation::GetTickCount64;
    // SAFETY: `GetTickCount64` takes no parameters and returns uptime in milliseconds.
    let uptime_ms = unsafe { GetTickCount64() };
    SystemTime::now().checked_sub(std::time::Duration::from_millis(uptime_ms))
}

#[cfg(target_os = "linux")]
pub fn boot_time() -> Option<SystemTime> {
    let secs = linux_boot_secs()?;
    Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs))
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
pub fn boot_time() -> Option<SystemTime> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_linux_proc_stat_with_spaces_and_parens() {
        let stat = "4242 (Web Content (1)) S 1 4242 4242 0 -1 4194304 100 0 0 0 10 5 0 0 20 0 4 0 987654 12345 100";
        assert_eq!(parse_proc_stat_starttime(stat), Some(987_654));
        assert_eq!(parse_proc_stat_starttime("1 (init) S 0"), None);
        assert_eq!(
            parse_proc_btime("cpu 1 2 3\nbtime 1700000000\nprocesses 50\n"),
            Some(1_700_000_000)
        );
        assert_eq!(parse_proc_btime("cpu 1 2 3\nbtime 0\n"), None);
    }

    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    #[test]
    fn this_process_has_an_identity_after_boot() {
        let me = identity(i64::from(std::process::id())).expect("this process");
        assert_eq!(
            std::path::Path::new(&me.executable).canonicalize().unwrap(),
            std::env::current_exe().unwrap().canonicalize().unwrap(),
        );
        let boot = boot_time().expect("boot time");
        let started = SystemTime::UNIX_EPOCH + std::time::Duration::from_micros(me.start_us);
        assert!(
            boot <= started && started <= SystemTime::now() + std::time::Duration::from_secs(1)
        );
        assert_eq!(identity(0), None);
        assert_eq!(identity(i64::from(i32::MAX)), None);
    }
}
