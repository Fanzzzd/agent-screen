//! Windows parent-process discovery and exit watching for the MCP pipe.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use windows_sys::Win32::Foundation::{
    ERROR_INVALID_PARAMETER, FILETIME, GetLastError, HANDLE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, INFINITE, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

/// The pid of the process that created this process, or `0` if unavailable.
pub(super) fn parent_pid() -> u32 {
    let me = std::process::id();
    // SAFETY: Creating a process snapshot takes no borrowed memory.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if snapshot.is_null() || snapshot == INVALID_HANDLE_VALUE {
        return 0;
    }
    // SAFETY: `CreateToolhelp32Snapshot` gave this function `snapshot` to close.
    let _guard = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let Ok(size) = u32::try_from(size_of::<PROCESSENTRY32W>()) else {
        return 0;
    };
    // SAFETY: `PROCESSENTRY32W` is plain C data; setting `dwSize` is required by ToolHelp.
    let mut entry: PROCESSENTRY32W = unsafe { std::mem::zeroed() };
    entry.dwSize = size;
    // SAFETY: `snapshot` is valid for `_guard`'s lifetime and `entry.dwSize` matches its size.
    let mut ok = unsafe { Process32FirstW(snapshot, &raw mut entry) };
    while ok != 0 {
        if entry.th32ProcessID == me {
            return entry.th32ParentProcessID;
        }
        // SAFETY: `snapshot` is valid and `entry` has `dwSize` initialized.
        ok = unsafe { Process32NextW(snapshot, &raw mut entry) };
    }
    0
}

fn creation_time(handle: HANDLE) -> Option<u64> {
    let mut created = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let mut exit = created;
    let mut kernel = created;
    let mut user = created;
    // SAFETY: `handle` is a valid process handle with query access and all output pointers are valid.
    let ok = unsafe {
        GetProcessTimes(
            handle,
            &raw mut created,
            &raw mut exit,
            &raw mut kernel,
            &raw mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    Some((u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime))
}

/// Block until `pid` exits. Returns immediately when `pid` has already exited
/// or was recycled by a process started after this one.
pub(super) fn watch_exit(pid: u32) -> std::io::Result<()> {
    let (handle, can_query) = {
        // SAFETY: Opening a process with synchronize and limited query access requests wait and timestamp reads only.
        let with_query = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        if !with_query.is_null() {
            (with_query, true)
        } else {
            // SAFETY: Fallback requests synchronize-only wait permission on `pid`.
            let sync_only = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
            (sync_only, false)
        }
    };
    if handle.is_null() {
        // SAFETY: Reading the thread-local Win32 error code immediately after failure.
        let code = unsafe { GetLastError() };
        // ERROR_INVALID_PARAMETER means the process already exited before OpenProcess.
        return if code == ERROR_INVALID_PARAMETER {
            Ok(())
        } else {
            Err(std::io::Error::from_raw_os_error(
                i32::try_from(code).unwrap_or(i32::MAX),
            ))
        };
    }
    // SAFETY: `OpenProcess` gave this function `handle` to close.
    let guard = unsafe { OwnedHandle::from_raw_handle(handle) };
    // Windows retains the original parent PID even after exit; if the PID was
    // recycled, the new process has a later creation timestamp than this one.
    // An elevated parent can deny PROCESS_QUERY_LIMITED_INFORMATION while still
    // granting PROCESS_SYNCHRONIZE; in that fallback we cannot read its creation
    // time and wait on the handle directly rather than leaving an orphan pipe.
    if can_query {
        // SAFETY: `GetCurrentProcess` returns a pseudo-handle valid for the current process.
        let self_handle = unsafe { GetCurrentProcess() };
        if let (Some(parent_started), Some(self_started)) = (
            creation_time(guard.as_raw_handle()),
            creation_time(self_handle),
        ) && parent_started > self_started
        {
            return Ok(());
        }
    }
    // SAFETY: `guard` is a valid process handle with `PROCESS_SYNCHRONIZE` access.
    let waited = unsafe { WaitForSingleObject(guard.as_raw_handle(), INFINITE) };
    if waited == WAIT_OBJECT_0 {
        Ok(())
    } else {
        // SAFETY: Reading the thread-local Win32 error code after wait failure.
        let code = unsafe { GetLastError() };
        Err(std::io::Error::from_raw_os_error(
            i32::try_from(code).unwrap_or(i32::MAX),
        ))
    }
}
