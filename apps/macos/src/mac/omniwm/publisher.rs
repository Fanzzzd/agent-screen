//! Stateful claim publication, acknowledgement waits, and display/window-owner
//! reservation guards for `OmniWM`'s `omniwm.external-claims` protocol.
//!
//! `OmniWM` acknowledges a producer's file as a whole, so displays and windows
//! are separate producers: a window it cannot settle holds up no display.

use super::fs::{read_ack, read_capability, remove_claim_file, write_atomic};
use super::{new_id, omniwm_running, own_start_time};
use crate::mac::claims::OwnerReservationError;
use crate::mac::claims::gate::Gate;
use agent_screen_model::inventory::{AGENT_PRODUCT, AGENT_VENDOR};
use agent_screen_model::omniwm_claims::{
    Acknowledgement, Capability, ClaimDocument, DisplayClaim, DisplayReservation, PROTOCOL,
    ProducerIdentity, StartTime, VERSION, WINDOW_NOT_SETTLED, WindowClaim, WindowOwnerReservation,
};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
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

/// Where a wait stands after one look at the acknowledgement.
enum Progress {
    Applied,
    Pending,
    /// `OmniWM` holds the window back for now and retries it by itself.
    NotSettled,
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

/// One claim file, with its own producer id and generations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Part {
    /// Displays and the reservations made before they exist.
    Displays,
    /// Windows and the owner reservations they replace. These two stay in one
    /// file, so no acknowledgement falls between dropping one and adding the other.
    Windows,
}

impl Desired {
    fn part(&self, part: Part) -> Self {
        match part {
            Part::Displays => Self {
                reservations: self.reservations.clone(),
                displays: self.displays.clone(),
                ..Self::default()
            },
            Part::Windows => Self {
                windows: self.windows.clone(),
                window_owner_reservations: self.window_owner_reservations.clone(),
                ..Self::default()
            },
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Published {
    pub(super) session: String,
    pub(super) generation: u64,
    pub(super) desired: Desired,
}

pub(super) struct Producer {
    pub(super) id: String,
    pub(super) generation: u64,
    pub(super) last: Option<Published>,
}

impl Producer {
    fn new() -> Self {
        Self {
            id: new_id(),
            generation: 0,
            last: None,
        }
    }
}

pub(super) struct Client {
    pub(super) root: PathBuf,
    pub(super) pid: i32,
    pub(super) start_time: StartTime,
    pub(super) displays: Producer,
    pub(super) windows: Producer,
    pub(super) desired: Desired,
    pub(super) display_uuids: BTreeMap<u32, String>,
    pub(super) active_window_owners: BTreeMap<u32, i32>,
    pub(super) retired_windows: BTreeSet<u32>,
}

type RunningInstances = Arc<dyn Fn() -> Vec<Option<StartTime>> + Send + Sync>;

pub(super) struct Publisher {
    pub(super) state: Mutex<Client>,
    pub(super) gate: Gate,
    /// The folder and producer ids of the claim files, which `close` reads
    /// without `state`: a write holds that for as long as the disk takes.
    root: PathBuf,
    producers: [String; 2],
    running: RunningInstances,
}

impl Client {
    pub(super) fn new(root: PathBuf) -> Self {
        let pid = i32::try_from(std::process::id()).expect("pid fits i32");
        Self {
            root,
            pid,
            start_time: own_start_time(),
            displays: Producer::new(),
            windows: Producer::new(),
            desired: Desired::default(),
            display_uuids: BTreeMap::default(),
            active_window_owners: BTreeMap::default(),
            retired_windows: BTreeSet::new(),
        }
    }

    pub(super) fn producer(&self, part: Part) -> &Producer {
        match part {
            Part::Displays => &self.displays,
            Part::Windows => &self.windows,
        }
    }

    fn producer_mut(&mut self, part: Part) -> &mut Producer {
        match part {
            Part::Displays => &mut self.displays,
            Part::Windows => &mut self.windows,
        }
    }

    fn clear_old_session_pins(&mut self, capability: &Capability) {
        if self
            .windows
            .last
            .as_ref()
            .is_some_and(|last| last.session != capability.session)
        {
            self.active_window_owners.clear();
            self.retired_windows.clear();
        }
    }

    /// What `part` published in this session, if anything.
    fn published(&self, part: Part, session: &str) -> Option<&Published> {
        self.producer(part)
            .last
            .as_ref()
            .filter(|last| last.session == session)
    }

    pub(super) fn write_if_changed(
        &mut self,
        part: Part,
        capability: Capability,
        gate: &Gate,
    ) -> Result<Option<(String, u64)>, String> {
        let desired = self.desired.part(part);
        match self.published(part, &capability.session) {
            Some(last) if last.desired == desired => {
                return Ok(Some((last.session.clone(), last.generation)));
            }
            // Nothing to withdraw in this session. An empty file would still cost
            // OmniWM a full pass, which the next reservation would wait behind.
            None if desired == Desired::default() => {
                self.clear_old_session_pins(&capability);
                if self.producer_mut(part).last.take().is_some() {
                    remove_claim_file(&self.root, &self.producer(part).id);
                }
                return Ok(None);
            }
            _ => {}
        }
        let producer = self.producer(part);
        let generation = producer.generation + 1;
        let document = ClaimDocument {
            protocol: PROTOCOL.into(),
            version: VERSION,
            session: capability.session.clone(),
            producer: ProducerIdentity {
                id: producer.id.clone(),
                pid: self.pid,
                start_time: self.start_time,
                name: Some("Agent Screen".into()),
            },
            generation,
            display_reservations: desired.reservations.clone(),
            displays: desired.displays.clone(),
            windows: desired.windows.clone(),
            window_owner_reservations: desired.window_owner_reservations.clone(),
        };
        write_atomic(
            &self.root,
            &capability.claims_directory,
            &producer.id,
            document.json().as_bytes(),
            gate,
        )?;
        // A reservation may be the first write in a new session, before inventory sync.
        self.clear_old_session_pins(&capability);
        for claim in &desired.windows {
            self.active_window_owners.insert(claim.id, claim.owner_pid);
        }
        let producer = self.producer_mut(part);
        producer.generation = generation;
        producer.last = Some(Published {
            session: capability.session.clone(),
            generation,
            desired,
        });
        Ok(Some((capability.session, generation)))
    }

    /// The newest acknowledgement of `part` in this session, for any generation.
    fn session_ack(&self, part: Part, session: &str) -> Option<Acknowledgement> {
        let id = &self.producer(part).id;
        read_ack(&self.root, id).filter(|ack| ack.is_applied(session, id, ack.generation))
    }

    pub(super) fn matching_ack(
        &self,
        part: Part,
        capability: &Capability,
    ) -> Option<Acknowledgement> {
        let last = self.published(part, &capability.session)?;
        self.session_ack(part, &capability.session)
            .filter(|ack| ack.generation == last.generation)
    }

    /// The generations a timed-out wait stopped between.
    fn generations(&self, part: Part, session: &str) -> String {
        let number = |generation: Option<u64>| {
            generation.map_or_else(|| "none".into(), |generation| generation.to_string())
        };
        format!(
            "required generation {}, last acknowledged {}",
            number(self.published(part, session).map(|last| last.generation)),
            number(self.session_ack(part, session).map(|ack| ack.generation)),
        )
    }
}

impl Publisher {
    pub(super) fn clear_acknowledged_withdrawals(&self, client: &mut Client) {
        let Some(capability) = self.capability(&client.root) else {
            return;
        };
        client.clear_old_session_pins(&capability);
        let Some(last) = client.windows.last.as_ref() else {
            return;
        };
        if client.matching_ack(Part::Windows, &capability).is_none() {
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
        let client = Client::new(root.clone());
        Self {
            root,
            producers: [client.displays.id.clone(), client.windows.id.clone()],
            state: Mutex::new(client),
            gate: Gate::new(),
            running,
        }
    }

    pub(super) fn capability(&self, root: &std::path::Path) -> Option<Capability> {
        read_capability(root)
            .filter(|file| super::provider_available_with(Some(file), self.running.as_ref()))
            .map(|file| file.capability)
    }

    pub(super) fn is_closed(&self) -> bool {
        self.gate.is_closed()
    }

    /// Remove both claim files for good. Waits at most until `deadline`, for
    /// a file being renamed into place, and never for `state`.
    pub(super) fn close(&self, deadline: Instant) {
        if !self.gate.close(deadline) {
            tracing::warn!("omniwm: a claim file is still being written at quit");
        }
        for producer in &self.producers {
            remove_claim_file(&self.root, producer);
        }
    }

    /// Claim the same as process `holder` too, under producer ids of its own,
    /// which `close` leaves in place. Both ids come back, as a later change
    /// still writes under either.
    pub(super) fn hand_over(&self, holder: u32) -> Vec<String> {
        let holder = i32::try_from(holder).unwrap_or(0);
        let Some(start_time) = super::process_start(holder) else {
            return Vec::new();
        };
        let mut client = self.state.lock();
        client.pid = holder;
        client.start_time = start_time;
        client.displays = Producer::new();
        client.windows = Producer::new();
        [Part::Displays, Part::Windows]
            .into_iter()
            .map(|part| {
                if let Err(error) = self.write_locked(&mut client, part) {
                    tracing::warn!("omniwm: could not hand over: {error}");
                }
                client.producer(part).id.clone()
            })
            .collect()
    }

    /// Remove both claim files, which gives up everything they claim.
    pub(super) fn withdraw(&self) {
        let mut client = self.state.lock();
        for part in [Part::Displays, Part::Windows] {
            remove_claim_file(&client.root, &client.producer(part).id);
            client.producer_mut(part).last = None;
        }
        client.active_window_owners.clear();
        client.retired_windows.clear();
    }

    pub(super) fn write_locked(
        &self,
        client: &mut Client,
        part: Part,
    ) -> Result<Option<(String, u64)>, String> {
        if self.is_closed() {
            return Ok(None);
        }
        let Some(capability) = self.capability(&client.root) else {
            return Ok(None);
        };
        client.write_if_changed(part, capability, &self.gate)
    }

    #[cfg(test)]
    pub(super) fn publish(&self, part: Part) -> Result<Option<(String, u64)>, String> {
        let mut client = self.state.lock();
        self.write_locked(&mut client, part)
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
        part: Part,
        what: &str,
        refresh: impl Fn(),
        inspect: impl Fn(&Client, &Capability) -> Result<Progress, WaitError>,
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
                self.write_locked(&mut client, part)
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
            let progress = outcome?;
            match progress {
                Progress::Applied
                    if self
                        .capability(&self.state.lock().root)
                        .is_some_and(|current| current.session == session) =>
                {
                    return Ok(());
                }
                Progress::Applied | Progress::Pending | Progress::NotSettled => {}
            }
            if Instant::now() >= deadline {
                let settling = if matches!(progress, Progress::NotSettled) {
                    format!("; OmniWM is still retrying it: {WINDOW_NOT_SETTLED}")
                } else {
                    String::new()
                };
                return Err(WaitError::Unavailable(format!(
                    "OmniWM did not apply the claim for {what} within {}{settling} ({})",
                    format_wait_budget(budget),
                    self.state.lock().generations(part, &session),
                )));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn wait_window(&self, window: u32, refresh: impl Fn()) -> Result<(), String> {
        self.wait_loop(
            Part::Windows,
            &format!("window {window}"),
            refresh,
            |client, capability| {
                let Some(last) = client.published(Part::Windows, &capability.session) else {
                    return Ok(Progress::Pending);
                };
                let Some(claim) = last.desired.windows.iter().find(|claim| claim.id == window)
                else {
                    return Ok(Progress::Pending);
                };
                let Some(ack) = client.matching_ack(Part::Windows, capability) else {
                    return Ok(Progress::Pending);
                };
                match ack.window_skip(window, claim.owner_pid) {
                    Some(WINDOW_NOT_SETTLED) => Ok(Progress::NotSettled),
                    Some(reason) => Err(WaitError::Refused(format!(
                        "OmniWM refused the claim for window {window}: {reason}"
                    ))),
                    None => Ok(Progress::Applied),
                }
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_reservation(&self, token: &str) -> Result<(), String> {
        self.wait_loop(
            Part::Displays,
            &format!("display reservation {token}"),
            || {},
            |client, capability| {
                let Some(last) = client.published(Part::Displays, &capability.session) else {
                    return Ok(Progress::Pending);
                };
                if !last.desired.reservations.iter().any(|r| r.token == token) {
                    return Ok(Progress::Pending);
                }
                let Some(ack) = client.matching_ack(Part::Displays, capability) else {
                    return Ok(Progress::Pending);
                };
                match ack.reservation_skip(token) {
                    Some(reason) => Err(WaitError::Refused(format!(
                        "OmniWM refused the display reservation {token}: {reason}"
                    ))),
                    None => Ok(Progress::Applied),
                }
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_display(&self, id: u32, token: &str) -> Result<(), String> {
        self.wait_loop(
            Part::Displays,
            &format!("display {id}"),
            || {},
            |client, capability| {
                let Some(last) = client.published(Part::Displays, &capability.session) else {
                    return Ok(Progress::Pending);
                };
                if !last.desired.displays.iter().any(|display| display.id == id)
                    || !last.desired.reservations.iter().any(|r| r.token == token)
                {
                    return Ok(Progress::Pending);
                }
                let Some(ack) = client.matching_ack(Part::Displays, capability) else {
                    return Ok(Progress::Pending);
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
                Ok(Progress::Applied)
            },
        )
        .map_err(WaitError::into_message)
    }

    pub(super) fn wait_window_owner(&self, token: &str) -> Result<(), WaitError> {
        self.wait_loop(
            Part::Windows,
            &format!("window owner reservation {token}"),
            || {},
            |client, capability| {
                if !capability.window_owner_reservations {
                    return Err(WaitError::Unavailable(
                        "OmniWM does not advertise window owner reservations; the launch was not started"
                            .into(),
                    ));
                }
                let Some(last) = client.published(Part::Windows, &capability.session) else {
                    return Ok(Progress::Pending);
                };
                if !last
                    .desired
                    .window_owner_reservations
                    .iter()
                    .any(|r| r.token == token)
                {
                    return Ok(Progress::Pending);
                }
                let Some(ack) = client.matching_ack(Part::Windows, capability) else {
                    return Ok(Progress::Pending);
                };
                if let Some(reason) = ack.reservation_skip(token) {
                    return Err(WaitError::Refused(format!(
                        "OmniWM refused the window owner reservation {token}: {reason}"
                    )));
                }
                Ok(Progress::Applied)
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
        if self.is_closed() || !supported {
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
            match self.write_locked(&mut client, Part::Windows) {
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
            && let Err(error) = self.write_locked(&mut client, Part::Windows)
        {
            tracing::warn!("omniwm: {error}");
        }
    }

    pub(super) fn reserve_display(
        self: &Arc<Self>,
        name: &str,
        serial: u32,
    ) -> Result<Option<Reservation>, String> {
        if self.is_closed() || self.capability(&self.state.lock().root).is_none() {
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
            match self.write_locked(&mut client, Part::Displays) {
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
            && let Err(error) = self.write_locked(&mut client, Part::Displays)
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
