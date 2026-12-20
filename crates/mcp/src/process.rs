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

/// The identity of the process that has `pid` now; `None` when none runs
/// or macOS won't say.
#[cfg(target_os = "macos")]
pub fn identity(pid: i64) -> Option<Identity> {
    let pid = i32::try_from(pid).ok().filter(|p| *p > 0)?;
    // SAFETY: proc_bsdinfo is plain C data, for which all-zero bytes are a valid value.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = i32::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
    // SAFETY: proc_pidinfo writes at most `size` bytes into `info`, which is exactly `size` bytes long, and the pointer stays valid for the call.
    let read =
        unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, (&raw mut info).cast(), size) };
    if read != size {
        return None;
    }
    let mut path = vec![0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
    let capacity = u32::try_from(path.len()).ok()?;
    // SAFETY: proc_pidpath writes at most `capacity` bytes into `path`, which holds that many, and the pointer stays valid for the call.
    let length = unsafe { libc::proc_pidpath(pid, path.as_mut_ptr().cast(), capacity) };
    let length = usize::try_from(length).ok().filter(|n| *n > 0)?;
    Some(Identity {
        start_us: info.pbi_start_tvsec * 1_000_000 + info.pbi_start_tvusec,
        executable: String::from_utf8_lossy(&path[..length]).into_owned(),
    })
}

#[cfg(windows)]
pub fn identity(pid: i64) -> Option<Identity> {
    use windows_sys::Win32::Foundation::{
        CloseHandle, ERROR_INSUFFICIENT_BUFFER, FILETIME, GetLastError, HANDLE,
    };
    use windows_sys::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
    };

    /// Microseconds between Windows FILETIME epoch (1601-01-01) and Unix epoch (1970-01-01).
    const FILETIME_UNIX_EPOCH_US: u64 = 11_644_473_600_000_000;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            // SAFETY: `HandleGuard` owns the valid process handle returned by `OpenProcess`.
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    let pid = u32::try_from(pid).ok().filter(|p| *p > 0)?;
    // SAFETY: Opening a process with `PROCESS_QUERY_LIMITED_INFORMATION` is read-only.
    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if handle.is_null() {
        return None;
    }
    let _guard = HandleGuard(handle);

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

#[cfg(not(any(target_os = "macos", windows)))]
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

#[cfg(not(any(target_os = "macos", windows)))]
pub fn boot_time() -> Option<SystemTime> {
    None
}

#[cfg(all(test, any(target_os = "macos", windows)))]
mod tests {
    use super::*;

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
