//! Per-UDID session registry: one actor per attached phone, made on first
//! use and stopped on disconnect or quit.

use super::command::CdSessionHandle;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};

fn sessions() -> MutexGuard<'static, HashMap<String, CdSessionHandle>> {
    static MAP: OnceLock<Mutex<HashMap<String, CdSessionHandle>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}

/// Get the existing session actor for `udid`, or spawn one lazily.
pub(crate) fn get_or_create(udid: &str) -> CdSessionHandle {
    sessions()
        .entry(udid.to_string())
        .or_insert_with(|| CdSessionHandle::spawn(udid.to_string()))
        .clone()
}

/// Look up an already-running session actor for `udid` without creating one.
pub(crate) fn get(udid: &str) -> Option<CdSessionHandle> {
    sessions().get(udid).cloned()
}

/// Discovery's view of USB, every attached phone's usbmuxd `DeviceID` by
/// UDID: a session whose tunnel runs on an attachment that is gone, or whose
/// phone is back after a USB loss, drops or rebuilds its tunnel.
pub(crate) fn observe_usb(attached: &HashMap<String, u32>) {
    let handles: Vec<CdSessionHandle> = sessions().values().cloned().collect();
    for handle in handles {
        handle.observe_usb(attached.get(&handle.udid).copied());
    }
}

/// Stop and remove the session actor for `udid`, awaiting clean teardown.
pub(crate) async fn stop(udid: &str) -> bool {
    let handle = sessions().remove(udid);
    if let Some(h) = handle {
        h.shutdown().await;
        true
    } else {
        false
    }
}

/// Stop and remove every active `CoreDevice` session actor.
pub(crate) async fn stop_all() -> Vec<String> {
    let all: Vec<(String, CdSessionHandle)> = sessions().drain().collect();
    let mut stopped = Vec::with_capacity(all.len());
    for (udid, handle) in all {
        handle.shutdown().await;
        stopped.push(udid);
    }
    stopped
}

/// Snapshot of every active `CoreDevice` session keyed by UDID (`debugPhones.coredevice`).
pub(crate) fn debug_all() -> Value {
    let handles: Vec<(String, CdSessionHandle)> = sessions()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let map = handles
        .into_iter()
        .map(|(udid, handle)| (udid, handle.debug_state()))
        .collect();
    Value::Object(map)
}
