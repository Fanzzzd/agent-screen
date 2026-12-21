//! Agent Screen's producer for `OmniWM`'s `omniwm.external-claims` protocol.
//! The file is published before a display or window move; an acknowledgement
//! for the exact generation gates the operation.

mod fs;
#[cfg(test)]
mod fs_tests;
mod provider;
mod publisher;
#[cfg(test)]
mod tests;

pub(crate) use provider::PROVIDER;
pub(crate) use publisher::{Reservation, WindowOwnerReservationGuard};

use self::fs::{
    ProducerLiveness, read_capability, read_capability_raw, remove_claim_file, sweep_dead_in,
};
use self::publisher::{Desired, Publisher};
use crate::mac::claims::OwnerReservationError;
use agent_screen_model::claims::Claims;
use agent_screen_model::omniwm_claims::{Capability, DisplayClaim, StartTime, WindowClaim};
use std::collections::BTreeSet;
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

fn producer_liveness(pid: i32, start_time: StartTime) -> ProducerLiveness {
    if pid <= 0 {
        return ProducerLiveness::Unknown;
    }
    let observed = agent_screen_mcp::process::identity(i64::from(pid)).map(|identity| StartTime {
        seconds: identity.start_us / 1_000_000,
        microseconds: identity.start_us % 1_000_000,
    });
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

pub(super) fn omniwm_running() -> bool {
    super::app::is_running("com.barut.OmniWM") || super::app::is_running("com.barut.OmniWM.dev")
}

fn provider_available_with(
    capability: Option<&Capability>,
    running: impl FnOnce() -> bool,
) -> bool {
    capability.is_some() && running()
}

fn provider_status(capability: Option<Capability>, running: bool) -> Option<Status> {
    if !running {
        return None;
    }
    if let Some(capability) = capability {
        return Some(if capability.supports_version() {
            Status::Ready
        } else {
            Status::Unsupported
        });
    }
    Some(Status::Off)
}

pub(crate) fn status() -> Option<Status> {
    provider_status(read_capability_raw(&root()), omniwm_running())
}

/// Remove `OmniWM` claim files left behind by dead Agent Screen processes
/// (killed or crashed past the panic hook). At start.
pub(crate) fn sweep_dead() {
    let own_id = PUBLISHER.get().map(|p| p.state.lock().id.clone());
    let _ = sweep_dead_in(&root(), own_id.as_deref(), producer_liveness);
}

pub(crate) fn start() {
    if WATCHER.set(()).is_err() {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("omniwm-claims".into())
        .spawn(|| {
            while !publisher().is_stopped() {
                watch_tick(&root(), publisher(), || {
                    crate::mac::claims::with_desired(sync_from_claims)
                });
                std::thread::sleep(WATCH);
            }
        });
    if let Err(error) = spawned {
        tracing::warn!("omniwm: could not start the capability watcher: {error}");
    }
}

fn watch_tick(root: &Path, publisher: &Publisher, sync: impl FnOnce() -> Result<(), String>) {
    if read_capability(root).is_some()
        && publisher.still_running()
        && let Err(error) = sync()
    {
        tracing::warn!("omniwm: {error}");
    }
}

pub(crate) fn sync_from_claims(claims: &Claims) -> Result<(), String> {
    sync_from_claims_with(
        publisher(),
        claims,
        super::cg::window_owners,
        super::cg::display_uuid,
    )
}

fn sync_from_claims_with(
    publisher: &Publisher,
    claims: &Claims,
    owners: impl FnOnce() -> Option<std::collections::HashMap<u32, i32>>,
    display_uuid: impl Fn(u32) -> Option<String>,
) -> Result<(), String> {
    if publisher.is_stopped() {
        return Ok(());
    }
    let has_capability = {
        let client = publisher.state.lock();
        read_capability(&client.root).is_some()
    };
    if !has_capability {
        return Ok(());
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
    client.clear_acknowledged_withdrawals();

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
    let written = publisher.write_locked(&mut client).map(|_| ());
    client.clear_acknowledged_withdrawals();
    written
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

pub(crate) fn delete() {
    let publisher = publisher();
    let mut client = publisher.state.lock();
    remove_claim_file(&client.root, &client.id);
    client.last = None;
    client.active_window_owners.clear();
    client.retired_windows.clear();
}

pub(crate) fn shutdown() {
    let publisher = publisher();
    publisher.mark_stopped();
    delete();
}
