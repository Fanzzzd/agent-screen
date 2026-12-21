//! Agent Screen's producer for `OmniWM`'s `omniwm.external-claims` protocol.
//! The file is published before a display or window move; an acknowledgement
//! for the exact generation gates the operation.

#[cfg(test)]
mod tests;

mod provider;
pub(crate) use provider::PROVIDER;

use agent_screen_model::claims::Claims;
use agent_screen_model::omniwm_claims::{
    Acknowledgement, Capability, ClaimDocument, DisplayClaim, DisplayReservation, PROTOCOL,
    ProducerIdentity, StartTime, VERSION, WindowClaim, WindowOwnerReservation,
};
use fs_err::os::unix::fs::OpenOptionsExt;
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

const ROOT: &str = "com.barut.OmniWM/external-claims";
const VENDOR_ID: u32 = 0x5353;
const PRODUCT_ID: u32 = 1;
const POLL: Duration = Duration::from_millis(20);
const ACK_TIMEOUT: Duration = Duration::from_secs(5);
const WATCH: Duration = Duration::from_millis(200);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Status {
    Ready,
    Off,
    Unsupported,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Desired {
    pub(super) reservations: Vec<DisplayReservation>,
    pub(super) displays: Vec<DisplayClaim>,
    pub(super) windows: Vec<WindowClaim>,
    pub(super) window_owner_reservations: Vec<WindowOwnerReservation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Published {
    pub(super) session: String,
    pub(super) generation: u64,
    pub(super) desired: Desired,
}

pub(super) struct Client {
    pub(super) root: PathBuf,
    pub(super) id: String,
    pub(super) pid: i32,
    pub(super) start_time: StartTime,
    pub(super) generation: u64,
    pub(super) desired: Desired,
    pub(super) last: Option<Published>,
    pub(super) display_uuids: BTreeMap<u32, Option<String>>,
    pub(super) retired_windows: BTreeSet<u32>,
}

pub(super) struct Publisher {
    pub(super) state: Mutex<Client>,
    stopped: AtomicBool,
    running: Arc<dyn Fn() -> bool + Send + Sync>,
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

fn own_start_time() -> StartTime {
    let pid = std::process::id();
    let identity = agent_screen_mcp::process::identity(i64::from(pid)).expect("own process start");
    StartTime {
        seconds: identity.start_us / 1_000_000,
        microseconds: identity.start_us % 1_000_000,
    }
}

fn capability_path(root: &Path) -> PathBuf {
    root.join("capability.json")
}

pub(super) fn read_capability_raw(root: &Path) -> Option<Capability> {
    let bytes = fs_err::read(capability_path(root)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub(super) fn read_capability(root: &Path) -> Option<Capability> {
    read_capability_raw(root).filter(Capability::supports_version)
}

pub(crate) fn available() -> bool {
    provider_available(read_capability(&root()).as_ref(), omniwm_running())
}

fn omniwm_running() -> bool {
    super::app::is_running("com.barut.OmniWM") || super::app::is_running("com.barut.OmniWM.dev")
}

fn provider_available(capability: Option<&Capability>, running: bool) -> bool {
    running && capability.is_some()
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

pub(super) fn ack_path(root: &Path, producer: &str) -> PathBuf {
    root.join("v1/acks").join(format!("{producer}.json"))
}

pub(super) fn claim_path(root: &Path, claims_directory: &str, producer: &str) -> PathBuf {
    root.join(claims_directory).join(format!("{producer}.json"))
}

impl Client {
    pub(super) fn new(root: PathBuf) -> Self {
        let pid = i32::try_from(std::process::id()).expect("pid fits i32");
        Self {
            root,
            id: new_id(),
            pid,
            start_time: own_start_time(),
            generation: 0,
            desired: Desired::default(),
            last: None,
            display_uuids: BTreeMap::default(),
            retired_windows: BTreeSet::new(),
        }
    }

    fn producer(&self) -> ProducerIdentity {
        ProducerIdentity {
            id: self.id.clone(),
            pid: self.pid,
            start_time: self.start_time,
            name: Some("Agent Screen".into()),
        }
    }

    pub(super) fn write_if_changed(&mut self) -> Result<Option<(String, u64)>, String> {
        let Some(capability) = read_capability(&self.root) else {
            return Ok(None);
        };
        if let Some(last) = &self.last
            && last.session == capability.session
            && last.desired == self.desired
        {
            return Ok(Some((last.session.clone(), last.generation)));
        }
        let generation = self.generation + 1;
        let document = ClaimDocument {
            protocol: PROTOCOL.into(),
            version: VERSION,
            session: capability.session.clone(),
            producer: self.producer(),
            generation,
            display_reservations: self.desired.reservations.clone(),
            displays: self.desired.displays.clone(),
            windows: self.desired.windows.clone(),
            window_owner_reservations: self.desired.window_owner_reservations.clone(),
        };
        write_atomic(
            &self.root.join(&capability.claims_directory),
            &self.id,
            document.json().as_bytes(),
        )?;
        self.generation = generation;
        self.last = Some(Published {
            session: capability.session.clone(),
            generation,
            desired: self.desired.clone(),
        });
        Ok(Some((capability.session, generation)))
    }

    pub(super) fn matching_ack(&self, capability: &Capability) -> Option<Acknowledgement> {
        let last = self.last.as_ref()?;
        if last.session != capability.session {
            return None;
        }
        let bytes = fs_err::read(ack_path(&self.root, &self.id)).ok()?;
        let ack: Acknowledgement = serde_json::from_slice(&bytes).ok()?;
        ack.is_applied(&capability.session, &self.id, last.generation)
            .then_some(ack)
    }
}

fn write_atomic(directory: &Path, producer: &str, contents: &[u8]) -> Result<(), String> {
    let final_path = directory.join(format!("{producer}.json"));
    let temporary = directory.join(format!(".{producer}.tmp"));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs_err::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&temporary)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        std::io::Write::write_all(&mut file, contents)?;
        file.sync_all()?;
        drop(file);
        fs_err::rename(&temporary, &final_path)
    })();
    if result.is_err()
        && let Err(error) = fs_err::remove_file(&temporary)
    {
        tracing::debug!("omniwm: could not remove {}: {error}", temporary.display());
    }
    result.map_err(|error| format!("could not write {}: {error}", final_path.display()))
}

impl Publisher {
    fn new(root: PathBuf) -> Self {
        Self::with_running(root, Arc::new(omniwm_running))
    }

    fn with_running(root: PathBuf, running: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        Self {
            state: Mutex::new(Client::new(root)),
            stopped: AtomicBool::new(false),
            running,
        }
    }

    fn still_running(&self) -> bool {
        (self.running)()
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn write_locked(&self, client: &mut Client) -> Result<Option<(String, u64)>, String> {
        if self.is_stopped() {
            return Ok(None);
        }
        client.write_if_changed()
    }

    #[cfg(test)]
    fn publish(&self) -> Result<Option<(String, u64)>, String> {
        let mut client = self.state.lock();
        self.write_locked(&mut client)
    }

    fn wait_loop(
        &self,
        what: &str,
        refresh: impl Fn(),
        mut inspect: impl FnMut(&mut Client) -> Result<Option<()>, String>,
    ) -> Result<(), String> {
        if objc2::MainThreadMarker::new().is_some() {
            return Err(
                "OmniWM's acknowledgement wait would block the UI thread; retry from a background task"
                    .into(),
            );
        }
        let deadline = Instant::now() + ACK_TIMEOUT;
        loop {
            if !self.still_running() {
                return Err(
                    "OmniWM stopped running; the action needs its acknowledgement and did not run"
                        .into(),
                );
            }
            refresh();
            let outcome = {
                let mut client = self.state.lock();
                self.write_locked(&mut client)?;
                if read_capability(&client.root).is_none() {
                    return Err(
                        "OmniWM external claims became unavailable; the action needs its acknowledgement and did not run"
                            .into(),
                    );
                }
                inspect(&mut client)
            };
            match outcome {
                Ok(Some(())) if self.still_running() => return Ok(()),
                Ok(Some(()) | None) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "OmniWM did not apply the claim for {what} within {} s",
                    ACK_TIMEOUT.as_secs()
                ));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn wait_window(&self, window: u32, refresh: impl Fn()) -> Result<(), String> {
        self.wait_loop(&format!("window {window}"), refresh, |client| {
            let Some(capability) = read_capability(&client.root) else {
                return Ok(None);
            };
            let Some(last) = client
                .last
                .as_ref()
                .filter(|last| last.session == capability.session)
            else {
                return Ok(None);
            };
            let Some(claim) = last.desired.windows.iter().find(|claim| claim.id == window) else {
                return Ok(None);
            };
            let Some(ack) = client.matching_ack(&capability) else {
                return Ok(None);
            };
            match ack.window_skip(window, claim.owner_pid) {
                Some(reason) => Err(format!(
                    "OmniWM refused the claim for window {window}: {reason}"
                )),
                None => Ok(Some(())),
            }
        })
    }

    fn wait_reservation(&self, token: &str) -> Result<(), String> {
        self.wait_loop(
            &format!("display reservation {token}"),
            || {},
            |client| {
                let Some(capability) = read_capability(&client.root) else {
                    return Ok(None);
                };
                let Some(last) = client
                    .last
                    .as_ref()
                    .filter(|last| last.session == capability.session)
                else {
                    return Ok(None);
                };
                if !last.desired.reservations.iter().any(|r| r.token == token) {
                    return Ok(None);
                }
                let Some(ack) = client.matching_ack(&capability) else {
                    return Ok(None);
                };
                match ack.reservation_skip(token) {
                    Some(reason) => Err(format!(
                        "OmniWM refused the display reservation {token}: {reason}"
                    )),
                    None => Ok(Some(())),
                }
            },
        )
    }

    fn wait_display(&self, id: u32, token: &str) -> Result<(), String> {
        self.wait_loop(
            &format!("display {id}"),
            || {},
            |client| {
                let Some(capability) = read_capability(&client.root) else {
                    return Ok(None);
                };
                let Some(last) = client
                    .last
                    .as_ref()
                    .filter(|last| last.session == capability.session)
                else {
                    return Ok(None);
                };
                if !last.desired.displays.iter().any(|display| display.id == id)
                    || !last.desired.reservations.iter().any(|r| r.token == token)
                {
                    return Ok(None);
                }
                let Some(ack) = client.matching_ack(&capability) else {
                    return Ok(None);
                };
                if let Some(reason) = ack.display_skip(id) {
                    return Err(format!(
                        "OmniWM refused the claim for display {id}: {reason}"
                    ));
                }
                if let Some(reason) = ack.reservation_skip(token) {
                    return Err(format!(
                        "OmniWM refused the display reservation {token}: {reason}"
                    ));
                }
                Ok(Some(()))
            },
        )
    }

    fn wait_window_owner(&self, token: &str) -> Result<(), String> {
        self.wait_loop(
            &format!("window owner reservation {token}"),
            || {},
            |client| {
                let Some(capability) = read_capability(&client.root) else {
                    return Ok(None);
                };
                if !capability.window_owner_reservations {
                    return Err(
                        "OmniWM does not advertise window owner reservations; the launch was not started"
                            .into(),
                    );
                }
                let Some(last) = client
                    .last
                    .as_ref()
                    .filter(|last| last.session == capability.session)
                else {
                    return Ok(None);
                };
                if !last
                    .desired
                    .window_owner_reservations
                    .iter()
                    .any(|r| r.token == token)
                {
                    return Ok(None);
                }
                let Some(ack) = client.matching_ack(&capability) else {
                    return Ok(None);
                };
                if let Some(reason) = ack.reservation_skip(token) {
                    return Err(format!(
                        "OmniWM refused the window owner reservation {token}: {reason}"
                    ));
                }
                Ok(Some(()))
            },
        )
    }

    fn reserve_window_owner(
        self: &Arc<Self>,
        owner_pid: i32,
    ) -> Result<Option<WindowOwnerReservationGuard>, String> {
        let supported = {
            let client = self.state.lock();
            read_capability(&client.root)
                .is_some_and(|capability| capability.window_owner_reservations)
        };
        if self.is_stopped() || !supported {
            return Ok(None);
        }
        let token = new_id();
        {
            let mut client = self.state.lock();
            client
                .desired
                .window_owner_reservations
                .push(WindowOwnerReservation {
                    token: token.clone(),
                    owner_pid,
                });
            match self.write_locked(&mut client) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    client
                        .desired
                        .window_owner_reservations
                        .retain(|r| r.token != token);
                    return Ok(None);
                }
                Err(error) => {
                    client
                        .desired
                        .window_owner_reservations
                        .retain(|r| r.token != token);
                    return Err(error);
                }
            }
        }
        if let Err(error) = self.wait_window_owner(&token) {
            self.release_window_owner(&token);
            return Err(error);
        }
        Ok(Some(WindowOwnerReservationGuard {
            publisher: Arc::clone(self),
            token,
            armed: true,
        }))
    }

    fn release_window_owner(&self, token: &str) {
        let mut client = self.state.lock();
        let before = client.desired.window_owner_reservations.len();
        client
            .desired
            .window_owner_reservations
            .retain(|r| r.token != token);
        if client.desired.window_owner_reservations.len() != before
            && let Err(error) = self.write_locked(&mut client)
        {
            tracing::warn!("omniwm: {error}");
        }
    }

    fn reserve_display(
        self: &Arc<Self>,
        name: &str,
        serial: u32,
    ) -> Result<Option<Reservation>, String> {
        if self.is_stopped() || read_capability(&self.state.lock().root).is_none() {
            return Ok(None);
        }
        let token = new_id();
        {
            let mut client = self.state.lock();
            client.desired.reservations.push(DisplayReservation {
                token: token.clone(),
                vendor_id: VENDOR_ID,
                product_id: PRODUCT_ID,
                serial_number: serial,
                name: name.to_string(),
            });
            match self.write_locked(&mut client) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    client.desired.reservations.retain(|r| r.token != token);
                    return Ok(None);
                }
                Err(error) => {
                    client.desired.reservations.retain(|r| r.token != token);
                    return Err(error);
                }
            }
        }
        if let Err(error) = self.wait_reservation(&token) {
            self.release_reservation(&token);
            return Err(error);
        }
        Ok(Some(Reservation {
            publisher: Arc::clone(self),
            token,
            serial_number: serial,
            armed: true,
        }))
    }

    fn release_reservation(&self, token: &str) {
        let mut client = self.state.lock();
        let before = client.desired.reservations.len();
        client.desired.reservations.retain(|r| r.token != token);
        if client.desired.reservations.len() != before
            && let Err(error) = self.write_locked(&mut client)
        {
            tracing::warn!("omniwm: {error}");
        }
    }
}

pub(crate) struct Reservation {
    publisher: Arc<Publisher>,
    token: String,
    serial_number: u32,
    armed: bool,
}

pub(crate) struct WindowOwnerReservationGuard {
    publisher: Arc<Publisher>,
    token: String,
    armed: bool,
}

impl Drop for WindowOwnerReservationGuard {
    fn drop(&mut self) {
        if self.armed {
            self.armed = false;
            self.publisher.release_window_owner(&self.token);
        }
    }
}

impl Reservation {
    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    pub(crate) fn serial_number(&self) -> u32 {
        self.serial_number
    }

    fn release(&mut self) {
        if self.armed {
            self.armed = false;
            self.publisher.release_reservation(&self.token);
        }
    }

    pub(crate) fn confirm(mut self, display: u32) -> Result<(), String> {
        self.publisher.wait_display(display, self.token())?;
        self.release();
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.release();
    }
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
    let publisher = publisher();
    if publisher.is_stopped() {
        return Ok(());
    }
    sync_with_inventory(publisher, claims, super::cg::window_owners())
}

fn sync_with_inventory(
    publisher: &Publisher,
    claims: &Claims,
    owners: Option<std::collections::HashMap<u32, i32>>,
) -> Result<(), String> {
    let Some(owners) = owners else {
        return Ok(());
    };
    let mut client = publisher.state.lock();
    let ids: BTreeSet<u32> = claims.displays().collect();
    client.display_uuids.retain(|id, _| ids.contains(id));
    let mut displays = Vec::new();
    for id in claims.displays() {
        let uuid = client
            .display_uuids
            .entry(id)
            .or_insert_with(|| super::cg::display_uuid(id))
            .clone();
        displays.push(DisplayClaim { id, uuid });
    }
    let claimed: BTreeSet<u32> = claims.windows().map(|(id, _)| id).collect();
    let mut windows = Vec::new();
    for id in &claimed {
        let Some(&owner_pid) = owners.get(id) else {
            client.retired_windows.insert(*id);
            continue;
        };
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
    for id in client.retired_windows.clone() {
        let Some(capability) = read_capability(&client.root) else {
            return written;
        };
        let Some(last) = client
            .last
            .as_ref()
            .filter(|last| last.session == capability.session)
        else {
            continue;
        };
        if last.generation > 0
            && last.desired.windows.iter().all(|claim| claim.id != id)
            && client.matching_ack(&capability).is_some()
        {
            client.retired_windows.remove(&id);
        }
    }
    written
}

pub(crate) fn reserve_display(name: &str, serial: u32) -> Result<Option<Reservation>, String> {
    publisher().reserve_display(name, serial)
}

pub(crate) fn reserve_window_owner(
    owner_pid: i32,
) -> Result<Option<WindowOwnerReservationGuard>, String> {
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
    let path = claim_path(&client.root, "v1/claims", &client.id);
    if let Err(error) = fs_err::remove_file(&path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!("omniwm: removing {} failed: {error}", path.display());
    }
    client.last = None;
}

pub(crate) fn shutdown() {
    let publisher = publisher();
    publisher.stopped.store(true, Ordering::Release);
    delete();
}
