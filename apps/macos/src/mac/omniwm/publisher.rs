//! Stateful claim publication, acknowledgement waits, and display/window-owner
//! reservation guards for `OmniWM`'s `omniwm.external-claims` protocol.

use super::fs::{read_ack, read_capability, write_atomic};
use super::{new_id, omniwm_running, own_start_time};
use crate::mac::claims::OwnerReservationError;
use agent_screen_model::inventory::{AGENT_PRODUCT, AGENT_VENDOR};
use agent_screen_model::omniwm_claims::{
    Acknowledgement, Capability, ClaimDocument, DisplayClaim, DisplayReservation, PROTOCOL,
    ProducerIdentity, StartTime, VERSION, WindowClaim, WindowOwnerReservation,
};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
const ACK_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum WaitError {
    Refused(String),
    Unavailable(String),
}

impl WaitError {
    fn into_message(self) -> String {
        match self {
            Self::Refused(message) | Self::Unavailable(message) => message,
        }
    }

    fn into_owner_error(self) -> OwnerReservationError {
        match self {
            Self::Refused(message) => OwnerReservationError::Refused(message),
            Self::Unavailable(message) => OwnerReservationError::Unavailable(message),
        }
    }
}

pub(super) fn format_wait_budget(budget: Duration) -> String {
    if budget.is_zero() {
        "0 ms".into()
    } else if budget.subsec_millis() == 0 {
        format!("{} s", budget.as_secs())
    } else if budget < Duration::from_secs(1) {
        format!("{} ms", budget.as_millis())
    } else {
        format!("{:.1} s", budget.as_secs_f64())
    }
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
    pub(super) display_uuids: BTreeMap<u32, String>,
    pub(super) active_window_owners: BTreeMap<u32, i32>,
    pub(super) retired_windows: BTreeSet<u32>,
}

type RunningInstances = Arc<dyn Fn() -> Vec<Option<StartTime>> + Send + Sync>;

pub(super) struct Publisher {
    pub(super) state: Mutex<Client>,
    stopped: AtomicBool,
    running: RunningInstances,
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
            active_window_owners: BTreeMap::default(),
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

    fn clear_old_session_pins(&mut self, capability: &Capability) {
        if self
            .last
            .as_ref()
            .is_some_and(|last| last.session != capability.session)
        {
            self.active_window_owners.clear();
            self.retired_windows.clear();
        }
    }

    pub(super) fn write_if_changed(
        &mut self,
        capability: Capability,
    ) -> Result<Option<(String, u64)>, String> {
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
            &self.root,
            &capability.claims_directory,
            &self.id,
            document.json().as_bytes(),
        )?;
        self.generation = generation;
        // A reservation may be the first write in a new session, before inventory sync.
        self.clear_old_session_pins(&capability);
        for claim in &self.desired.windows {
            self.active_window_owners.insert(claim.id, claim.owner_pid);
        }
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
        let ack = read_ack(&self.root, &self.id)?;
        ack.is_applied(&capability.session, &self.id, last.generation)
            .then_some(ack)
    }
}

impl Publisher {
    pub(super) fn clear_acknowledged_withdrawals(&self, client: &mut Client) {
        let Some(capability) = self.capability(&client.root) else {
            return;
        };
        client.clear_old_session_pins(&capability);
        let Some(last) = client.last.as_ref() else {
            return;
        };
        if client.matching_ack(&capability).is_none() {
            return;
        }
        let published: BTreeSet<u32> = last.desired.windows.iter().map(|claim| claim.id).collect();
        client.retired_windows.retain(|id| published.contains(id));
        client
            .active_window_owners
            .retain(|id, _| published.contains(id));
    }

    pub(super) fn new(root: PathBuf) -> Self {
        Self::with_running(root, Arc::new(omniwm_running))
    }

    pub(super) fn with_running(root: PathBuf, running: RunningInstances) -> Self {
        Self {
            state: Mutex::new(Client::new(root)),
            stopped: AtomicBool::new(false),
            running,
        }
    }

    pub(super) fn capability(&self, root: &std::path::Path) -> Option<Capability> {
        read_capability(root)
            .filter(|file| super::provider_available_with(Some(file), self.running.as_ref()))
            .map(|file| file.capability)
    }

    pub(super) fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    pub(super) fn mark_stopped(&self) {
        self.stopped.store(true, Ordering::Release);
    }

    pub(super) fn write_locked(
        &self,
        client: &mut Client,
    ) -> Result<Option<(String, u64)>, String> {
        if self.is_stopped() {
            return Ok(None);
        }
        let Some(capability) = self.capability(&client.root) else {
            return Ok(None);
        };
        client.write_if_changed(capability)
    }

    #[cfg(test)]
    pub(super) fn publish(&self) -> Result<Option<(String, u64)>, String> {
        let mut client = self.state.lock();
        self.write_locked(&mut client)
    }

    fn ensure_omniwm_running(&self) -> Result<(), WaitError> {
        if (self.running)().is_empty() {
            return Err(WaitError::Unavailable(
                "OmniWM stopped running; the action needs its acknowledgement and did not run"
                    .into(),
            ));
        }
        Ok(())
    }

    fn wait_loop(
        &self,
        what: &str,
        refresh: impl Fn(),
        mut inspect: impl FnMut(&Client, &Capability) -> Result<Option<()>, WaitError>,
    ) -> Result<(), WaitError> {
        if objc2::MainThreadMarker::new().is_some() {
            return Err(WaitError::Unavailable(
                "OmniWM's acknowledgement wait would block the UI thread; retry from a background task"
                    .into(),
            ));
        }
        let started = Instant::now();
        let default_deadline = started + ACK_TIMEOUT;
        let deadline = crate::mac::claims::confirm_deadline()
            .map_or(default_deadline, |cap| cap.min(default_deadline));
        let budget = deadline.saturating_duration_since(started);
        loop {
            self.ensure_omniwm_running()?;
            refresh();
            let (outcome, session) = {
                let mut client = self.state.lock();
                self.write_locked(&mut client)
                    .map_err(WaitError::Unavailable)?;
                let Some(capability) = self.capability(&client.root) else {
                    // OmniWM may have exited during refresh or publication.
                    self.ensure_omniwm_running()?;
                    return Err(WaitError::Unavailable(
                        "OmniWM external claims became unavailable; the action needs its acknowledgement and did not run"
                            .into(),
                    ));
                };
                (inspect(&client, &capability), capability.session)
            };
            match outcome {
                Ok(Some(()))
                    if self
                        .capability(&self.state.lock().root)
                        .is_some_and(|current| current.session == session) =>
                {
                    return Ok(());
                }
                Ok(Some(()) | None) => {}
                Err(error) => return Err(error),
            }
            if Instant::now() >= deadline {
                return Err(WaitError::Unavailable(format!(
                    "OmniWM did not apply the claim for {what} within {}",
                    format_wait_budget(budget)
                )));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn wait_window(&self, window: u32, refresh: impl Fn()) -> Result<(), String> {
        self.wait_loop(
            &format!("window {window}"),
            refresh,
            |client, capability| {
                let Some(last) = client
                    .last
                    .as_ref()
                    .filter(|last| last.session == capability.session)
                else {
                    return Ok(None);
                };
                let Some(claim) = last.desired.windows.iter().find(|claim| claim.id == window)
                else {
                    return Ok(None);
                };
                let Some(ack) = client.matching_ack(capability) else {
                    return Ok(None);
                };
                match ack.window_skip(window, claim.owner_pid) {
                    Some(reason) => Err(WaitError::Refused(format!(
                        "OmniWM refused the claim for window {window}: {reason}"
                    ))),
                    None => Ok(Some(())),
                }
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_reservation(&self, token: &str) -> Result<(), String> {
        self.wait_loop(
            &format!("display reservation {token}"),
            || {},
            |client, capability| {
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
                let Some(ack) = client.matching_ack(capability) else {
                    return Ok(None);
                };
                match ack.reservation_skip(token) {
                    Some(reason) => Err(WaitError::Refused(format!(
                        "OmniWM refused the display reservation {token}: {reason}"
                    ))),
                    None => Ok(Some(())),
                }
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_display(&self, id: u32, token: &str) -> Result<(), String> {
        self.wait_loop(
            &format!("display {id}"),
            || {},
            |client, capability| {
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
                let Some(ack) = client.matching_ack(capability) else {
                    return Ok(None);
                };
                if let Some(reason) = ack.display_skip(id) {
                    return Err(WaitError::Refused(format!(
                        "OmniWM refused the claim for display {id}: {reason}"
                    )));
                }
                if let Some(reason) = ack.reservation_skip(token) {
                    return Err(WaitError::Refused(format!(
                        "OmniWM refused the display reservation {token}: {reason}"
                    )));
                }
                Ok(Some(()))
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_window_owner(&self, token: &str) -> Result<(), WaitError> {
        self.wait_loop(
            &format!("window owner reservation {token}"),
            || {},
            |client, capability| {
                if !capability.window_owner_reservations {
                    return Err(WaitError::Unavailable(
                        "OmniWM does not advertise window owner reservations; the launch was not started"
                            .into(),
                    ));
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
                let Some(ack) = client.matching_ack(capability) else {
                    return Ok(None);
                };
                if let Some(reason) = ack.reservation_skip(token) {
                    return Err(WaitError::Refused(format!(
                        "OmniWM refused the window owner reservation {token}: {reason}"
                    )));
                }
                Ok(Some(()))
            },
        )
    }

    pub(super) fn reserve_window_owner(
        self: &Arc<Self>,
        owner_pid: i32,
    ) -> Result<Option<WindowOwnerReservationGuard>, OwnerReservationError> {
        let supported = {
            let client = self.state.lock();
            self.capability(&client.root)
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
                    return Err(OwnerReservationError::Unavailable(error));
                }
            }
        }
        if let Err(error) = self.wait_window_owner(&token) {
            self.release_window_owner(&token);
            return Err(error.into_owner_error());
        }
        Ok(Some(WindowOwnerReservationGuard {
            publisher: Arc::clone(self),
            token,
            armed: true,
        }))
    }

    pub(super) fn release_window_owner(&self, token: &str) {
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

    pub(super) fn reserve_display(
        self: &Arc<Self>,
        name: &str,
        serial: u32,
    ) -> Result<Option<Reservation>, String> {
        if self.is_stopped() || self.capability(&self.state.lock().root).is_none() {
            return Ok(None);
        }
        let token = new_id();
        {
            let mut client = self.state.lock();
            client.desired.reservations.push(DisplayReservation {
                token: token.clone(),
                vendor_id: AGENT_VENDOR,
                product_id: AGENT_PRODUCT,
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

    pub(super) fn release_reservation(&self, token: &str) {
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
    pub(super) armed: bool,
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
    #[cfg(test)]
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
        self.publisher.wait_display(display, &self.token)?;
        self.release();
        Ok(())
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.release();
    }
}
