//! Agent Screen's producer for `OmniWM`'s `omniwm.external-claims` protocol.
//! The file is published before a display or window move; an acknowledgement
//! for the exact generation gates the operation.

mod desired;
mod fs;
#[cfg(test)]
mod fs_tests;
mod provider;
mod publisher;
#[cfg(test)]
mod tests;

pub(crate) use provider::PROVIDER;
pub(crate) use publisher::{Reservation, WindowOwnerReservationGuard};

use self::desired::{Desired, Part};
use self::fs::{
    CapabilityFile, ProducerLiveness, read_capability, read_capability_raw, sweep_dead_in,
};
use self::publisher::Publisher;
use crate::mac::claims::OwnerReservationError;
use agent_screen_model::claims::Claims;
use agent_screen_model::omniwm_claims::{
    DisplayClaim, StartTime, WindowClaim, capability_is_current,
};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const ROOT: &str = "com.barut.OmniWM/external-claims";
const WATCH: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ready,
    Off,
    Unsupported,
}

static PUBLISHER: OnceLock<Arc<Publisher>> = OnceLock::new();
static WATCHER: OnceLock<()> = OnceLock::new();

fn root() -> PathBuf {
    dirs::data_dir().unwrap_or_default().join(ROOT)
}

fn publisher() -> &'static Arc<Publisher> {
    PUBLISHER.get_or_init(|| Arc::new(Publisher::new(root())))
}

fn random_bytes<const N: usize>() -> [u8; N] {
    use std::io::Read;
    let mut bytes = [0u8; N];
    fs_err::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .expect("read random bytes");
    bytes
}

pub(crate) fn nonce() -> String {
    agent_screen_model::omniwm_claims::short_nonce(random_bytes())
}

pub(super) fn new_id() -> String {
    agent_screen_model::omniwm_claims::uuid_v4(random_bytes())
}

pub(super) fn own_start_time() -> StartTime {
    let pid = std::process::id();
    let identity = agent_screen_mcp::process::identity(i64::from(pid)).expect("own process start");
    StartTime {
        seconds: identity.start_us / 1_000_000,
        microseconds: identity.start_us % 1_000_000,
    }
}

fn classify_liveness(
    observed_start: Option<StartTime>,
    expected: StartTime,
    kill_errno: Option<i32>,
) -> ProducerLiveness {
    if let Some(current) = observed_start {
        return if current == expected {
            ProducerLiveness::Alive
        } else {
            ProducerLiveness::Dead
        };
    }
    match kill_errno {
        Some(libc::ESRCH) => ProducerLiveness::Dead,
        _ => ProducerLiveness::Unknown,
    }
}

fn process_start(pid: i32) -> Option<StartTime> {
    agent_screen_mcp::process::identity(i64::from(pid)).map(|identity| StartTime {
        seconds: identity.start_us / 1_000_000,
        microseconds: identity.start_us % 1_000_000,
    })
}

fn producer_liveness(pid: i32, start_time: StartTime) -> ProducerLiveness {
    if pid <= 0 {
        return ProducerLiveness::Unknown;
    }
    let observed = process_start(pid);
    if observed.is_some() {
        return classify_liveness(observed, start_time, None);
    }
    // SAFETY: `pid > 0` and signal 0 only checks whether the process exists without sending a signal.
    let kill_errno = if unsafe { libc::kill(pid, 0) } == 0 {
        None
    } else {
        std::io::Error::last_os_error().raw_os_error()
    };
    classify_liveness(None, start_time, kill_errno)
}

pub(crate) fn available() -> bool {
    provider_available_with(read_capability(&root()).as_ref(), omniwm_running)
}

fn omniwm_running() -> Vec<Option<StartTime>> {
    use objc2_app_kit::NSRunningApplication;
    use objc2_foundation::NSString;

    static SEEN: Mutex<BTreeMap<i32, StartTime>> = Mutex::new(BTreeMap::new());
    let mut found = Vec::new();
    for bundle in ["com.barut.OmniWM", "com.barut.OmniWM.dev"] {
        for app in &NSRunningApplication::runningApplicationsWithBundleIdentifier(
            &NSString::from_str(bundle),
        ) {
            let launched = app.launchDate().and_then(|date| {
                let time = Duration::try_from_secs_f64(date.timeIntervalSince1970()).ok()?;
                Some(StartTime {
                    seconds: time.as_secs(),
                    microseconds: u64::from(time.subsec_micros()),
                })
            });
            found.push((app.processIdentifier(), launched));
        }
    }
    still_running(&mut SEEN.lock(), found, process_start)
}

/// The start times of the instances `found` now or `seen` before that still
/// run. `NSRunningApplication` now and then finds no instance of an app that
/// runs, mostly while another app starts or quits.
fn still_running(
    seen: &mut BTreeMap<i32, StartTime>,
    found: Vec<(i32, Option<StartTime>)>,
    start_of: impl Fn(i32) -> Option<StartTime>,
) -> Vec<Option<StartTime>> {
    seen.retain(|&pid, start| start_of(pid) == Some(*start));
    let mut unread = Vec::new();
    for (pid, launched) in found {
        if seen.contains_key(&pid) {
            continue;
        }
        if let Some(start) = start_of(pid) {
            seen.insert(pid, start);
        } else {
            unread.push(launched);
        }
    }
    seen.values().copied().map(Some).chain(unread).collect()
}

fn provider_available_with(
    file: Option<&CapabilityFile>,
    running: impl FnOnce() -> Vec<Option<StartTime>>,
) -> bool {
    file.is_some_and(|file| capability_is_current(file.modified, &running()))
}

fn provider_status(file: Option<CapabilityFile>, starts: &[Option<StartTime>]) -> Option<Status> {
    if starts.is_empty() {
        return None;
    }
    Some(match file {
        Some(file) if capability_is_current(file.modified, starts) => {
            if file.capability.supports_version() {
                Status::Ready
            } else {
                Status::Unsupported
            }
        }
        _ => Status::Off,
    })
}

pub(crate) fn status() -> Option<Status> {
    provider_status(read_capability_raw(&root()), &omniwm_running())
}

/// Remove `OmniWM` claim files left behind by dead Agent Screen processes
/// (killed or crashed past the panic hook). At start.
pub(crate) fn sweep_dead() {
    let own = PUBLISHER.get().map_or_else(Vec::new, |publisher| {
        publisher.state.lock().producer_ids().to_vec()
    });
    let _ = sweep_dead_in(&root(), &own, producer_liveness);
}

pub(crate) fn start() {
    if WATCHER.set(()).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("omniwm-claims".into())
        .spawn(|| {
            while !publisher().is_closed() {
                // This thread has no run loop to drain what AppKit autoreleases.
                objc2::rc::autoreleasepool(|_| {
                    watch_tick(&root(), publisher(), || {
                        crate::mac::claims::with_desired(sync_from_claims)
                    });
                });
                std::thread::sleep(WATCH);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!("omniwm: could not start the capability watcher: {error}");
    }
}

fn watch_tick(root: &Path, publisher: &Publisher, sync: impl FnOnce() -> Result<(), String>) {
    if publisher.capability(root).is_some()
        && let Err(error) = sync()
    {
        tracing::warn!("omniwm: {error}");
    }
}

pub(crate) fn sync_from_claims(claims: &Claims) -> Result<(), String> {
    sync_from_claims_with(
        publisher(),
        claims,
        super::cg::recent_window_owners,
        super::cg::display_uuid,
    )
}

fn sync_from_claims_with(
    publisher: &Publisher,
    claims: &Claims,
    owners: impl FnOnce() -> Option<std::collections::HashMap<u32, i32>>,
    display_uuid: impl Fn(u32) -> Option<String>,
) -> Result<(), String> {
    if publisher.is_closed() {
        return Ok(());
    }
    {
        let mut client = publisher.state.lock();
        if publisher.capability(&client.root).is_none() {
            // A reservation can publish before the first watch tick after recovery.
            // The same session may return, so keep owner pins until withdrawal is acknowledged.
            let displays: BTreeSet<u32> = claims.displays().collect();
            let windows: BTreeSet<u32> = claims.windows().map(|(id, _)| id).collect();
            client.display_uuids.retain(|id, _| displays.contains(id));
            client.desired.displays.retain(|d| displays.contains(&d.id));
            client.desired.windows.retain(|w| windows.contains(&w.id));
            return Ok(());
        }
    }
    sync_with_inventory_and_uuids(publisher, claims, owners(), display_uuid)
}

#[cfg(test)]
fn sync_with_inventory(
    publisher: &Publisher,
    claims: &Claims,
    owners: Option<std::collections::HashMap<u32, i32>>,
) -> Result<(), String> {
    sync_with_inventory_and_uuids(publisher, claims, owners, super::cg::display_uuid)
}

fn sync_with_inventory_and_uuids(
    publisher: &Publisher,
    claims: &Claims,
    owners: Option<std::collections::HashMap<u32, i32>>,
    display_uuid: impl Fn(u32) -> Option<String>,
) -> Result<(), String> {
    let Some(owners) = owners else {
        return Ok(());
    };
    let mut client = publisher.state.lock();
    publisher.clear_acknowledged_withdrawals(&mut client);

    let ids: BTreeSet<u32> = claims.displays().collect();
    client.display_uuids.retain(|id, _| ids.contains(id));
    let mut displays = Vec::new();
    for id in claims.displays() {
        let uuid = if let Some(cached) = client.display_uuids.get(&id) {
            Some(cached.clone())
        } else if let Some(found) = display_uuid(id) {
            client.display_uuids.insert(id, found.clone());
            Some(found)
        } else {
            None
        };
        displays.push(DisplayClaim { id, uuid });
    }

    let claimed: BTreeSet<u32> = claims.windows().map(|(id, _)| id).collect();
    client.aside.retain(|id| claimed.contains(id));
    client.refused.retain(|id| claimed.contains(id));
    let mut windows = Vec::new();
    for id in &claimed {
        let Some(&owner_pid) = owners.get(id) else {
            if client.active_window_owners.contains_key(id) {
                client.retired_windows.insert(*id);
            }
            continue;
        };
        if client
            .active_window_owners
            .get(id)
            .is_some_and(|&pinned| pinned != owner_pid)
        {
            client.retired_windows.insert(*id);
            continue;
        }
        if !client.retired_windows.contains(id) {
            windows.push(WindowClaim { id: *id, owner_pid });
        }
    }

    let desired = Desired {
        reservations: client.desired.reservations.clone(),
        displays,
        windows,
        window_owner_reservations: client.desired.window_owner_reservations.clone(),
    };
    if desired != client.desired {
        client.desired = desired;
    }
    // Displays first: a window's display is claimed by the time the window is.
    let displays = publisher.write_locked(&mut client, Part::Displays);
    let windows = publisher.write_locked(&mut client, Part::Windows);
    publisher.clear_acknowledged_withdrawals(&mut client);
    displays.and(windows).map(|_| ())
}

pub(crate) fn reserve_display(name: &str, serial: u32) -> Result<Option<Reservation>, String> {
    publisher().reserve_display(name, serial)
}

pub(crate) fn reserve_window_owner(
    owner_pid: i32,
) -> Result<Option<WindowOwnerReservationGuard>, OwnerReservationError> {
    publisher().reserve_window_owner(owner_pid)
}

pub(crate) fn wait_window(window: u32) -> Result<(), String> {
    let started = Instant::now();
    let refresh = || {
        if let Err(error) = crate::mac::claims::with_desired(sync_from_claims) {
            tracing::warn!("omniwm: {error}");
        }
    };
    let result = publisher().wait_window(window, refresh);
    match &result {
        Ok(()) => tracing::debug!(
            "omniwm: window {window} claim applied after {} ms",
            started.elapsed().as_millis()
        ),
        Err(error) => tracing::warn!(
            "omniwm: window {window} claim not applied after {} ms: {error}",
            started.elapsed().as_millis()
        ),
    }
    result
}
