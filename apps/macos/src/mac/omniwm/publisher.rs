//! Stateful claim publication, acknowledgement waits, and display/window-owner
//! reservation guards for `OmniWM`'s `omniwm.external-claims` protocol.
//!
//! `OmniWM` acknowledges a producer's file as a whole, so displays and windows
//! are separate producers: a window it cannot settle holds up no display.
//! It never settles a pop-up its app hid, so the window file leaves out the
//! windows a wait has no use for when the acknowledgement is late. A third file
//! names every window throughout.

use super::desired::{Claim, Desired, Part};
use super::fs::{read_ack, read_capability, remove_claim_file, write_atomic};
use super::{new_id, omniwm_running, own_start_time};
use crate::mac::claims::OwnerReservationError;
use crate::mac::claims::gate::Gate;
use agent_screen_model::inventory::{AGENT_PRODUCT, AGENT_VENDOR};
use agent_screen_model::omniwm_claims::{
    Acknowledgement, Capability, ClaimDocument, DisplayReservation, PROTOCOL, ProducerIdentity,
    StartTime, VERSION, WINDOW_NOT_SETTLED, WindowOwnerReservation,
};
use parking_lot::Mutex;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
const ACK_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a wait has the window file to itself. `OmniWM` usually takes 50 ms,
/// and 500 ms on a very busy Mac. A turn that comes sooner rewrites a file
/// `OmniWM` is about to acknowledge, which starts it over.
pub(super) const TURN: Duration = Duration::from_millis(500);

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Published {
    pub(super) session: String,
    pub(super) generation: u64,
    pub(super) desired: Desired,
    /// When the first generation still without an acknowledgement was written,
    /// or the latest wait took its turn with the file.
    waiting_since: Instant,
    /// `OmniWM` left it unacknowledged for a whole turn. It looks at a window
    /// that wasn't ready again only as it reads a new generation.
    ask_again: bool,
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

    /// The producers of the window file and of the held one. `OmniWM` reads the
    /// files in the order of their ids. Once a window closes and opens again
    /// under its number, `OmniWM` gives up its hold at the first file that names
    /// it, which gets no acknowledgement, and refuses it in the next. A wait
    /// hears the refusal at once if the window file comes second.
    fn for_windows() -> (Self, Self) {
        let (a, b) = (Self::new(), Self::new());
        if a.id > b.id { (a, b) } else { (b, a) }
    }
}

pub(super) struct Client {
    pub(super) root: PathBuf,
    pub(super) pid: i32,
    pub(super) start_time: StartTime,
    pub(super) displays: Producer,
    pub(super) windows: Producer,
    pub(super) held: Producer,
    /// Claimed windows that `Part::Windows` leaves out.
    pub(super) aside: BTreeSet<u32>,
    /// Those of them `OmniWM` refused, which `Part::Held` leaves out too. They
    /// come back once it has acknowledged a file without them.
    pub(super) refused: BTreeSet<u32>,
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
    producers: [String; 3],
    running: RunningInstances,
}

impl Client {
    pub(super) fn new(root: PathBuf) -> Self {
        let pid = i32::try_from(std::process::id()).expect("pid fits i32");
        let (windows, held) = Producer::for_windows();
        Self {
            root,
            pid,
            start_time: own_start_time(),
            displays: Producer::new(),
            windows,
            held,
            aside: BTreeSet::new(),
            refused: BTreeSet::new(),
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
            Part::Held => &self.held,
        }
    }

    fn producer_mut(&mut self, part: Part) -> &mut Producer {
        match part {
            Part::Displays => &mut self.displays,
            Part::Windows => &mut self.windows,
            Part::Held => &mut self.held,
        }
    }

    fn clear_old_session_pins(&mut self, capability: &Capability) {
        if self
            .windows
            .last
            .as_ref()
            .is_some_and(|last| last.session != capability.session)
        {
            self.forget_windows();
        }
    }

    /// Forget what only the windows published until now need.
    fn forget_windows(&mut self) {
        self.active_window_owners.clear();
        self.retired_windows.clear();
        self.aside.clear();
        self.refused.clear();
    }

    pub(super) fn producer_ids(&self) -> [String; 3] {
        [&self.displays, &self.windows, &self.held].map(|producer| producer.id.clone())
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
        let desired = self.desired.part(part, &self.aside, &self.refused);
        match self.published(part, &capability.session) {
            Some(last) if last.desired == desired && !last.ask_again => {
                return Ok(Some((last.session.clone(), last.generation)));
            }
            // Nothing to withdraw in this session. An empty file would still cost
            // OmniWM a full pass, which the next reservation would wait behind.
            None if desired == Desired::default() => {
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
        for claim in &desired.windows {
            self.active_window_owners.insert(claim.id, claim.owner_pid);
        }
        let waiting_since = match self.published(part, &capability.session) {
            Some(last) if self.matching_ack(part, &capability).is_none() => last.waiting_since,
            _ => Instant::now(),
        };
        let producer = self.producer_mut(part);
        producer.generation = generation;
        producer.last = Some(Published {
            session: capability.session.clone(),
            generation,
            desired,
            waiting_since,
            ask_again: false,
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

    /// Take a turn with the window file for `claim`. A file `OmniWM` is late to
    /// acknowledge keeps no other window, and an acknowledged one gains this
    /// window. The wait with the fewest `turns` goes first, so one for a window
    /// that never settles doesn't keep the others out.
    fn take_turn(&mut self, claim: Claim<'_>, capability: &Capability, turns: &mut u32) {
        let late = self.matching_ack(Part::Windows, capability).is_none();
        let Some(last) = self.windows.last.as_mut() else {
            return;
        };
        // An acknowledged file stays for its own turn, so that the wait it is
        // for gets to read it.
        let after = if late { *turns + 1 } else { (*turns).max(1) };
        if last.waiting_since.elapsed() < TURN * after {
            return;
        }
        *turns += 1;
        if late {
            last.waiting_since = Instant::now();
            last.ask_again = true;
            self.aside = self.desired.windows.iter().map(|w| w.id).collect();
        }
        if let Claim::Window(id) = claim
            && !(late && self.refused.contains(&id))
        {
            self.refused.remove(&id);
            self.aside.remove(&id);
        }
    }

    /// Where `OmniWM`'s acknowledgement puts `claim`.
    fn progress(&self, claim: Claim<'_>, capability: &Capability) -> Result<Progress, WaitError> {
        let part = claim.part();
        let Some(ack) = self
            .published(part, &capability.session)
            .filter(|last| last.desired.holds(claim))
            .and_then(|_| self.matching_ack(part, capability))
        else {
            return Ok(Progress::Pending);
        };
        match claim.skip(&ack) {
            None => Ok(Progress::Applied),
            Some(WINDOW_NOT_SETTLED) => Ok(Progress::NotSettled),
            Some(reason) => Err(WaitError::Refused(format!(
                "OmniWM refused the {claim}: {reason}"
            ))),
        }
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
        let held = client.held.last.as_ref();
        let published: BTreeSet<u32> = std::iter::once(last)
            .chain(held)
            .flat_map(|last| &last.desired.windows)
            .map(|claim| claim.id)
            .collect();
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
            producers: client.producer_ids(),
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

    /// Remove the claim files for good. Waits at most until `deadline`, for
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
    /// which `close` leaves in place. Their ids come back, as a later change
    /// still writes under them.
    pub(super) fn hand_over(&self, holder: u32) -> Vec<String> {
        let holder = i32::try_from(holder).unwrap_or(0);
        let Some(start_time) = super::process_start(holder) else {
            return Vec::new();
        };
        let mut client = self.state.lock();
        client.pid = holder;
        client.start_time = start_time;
        client.displays = Producer::new();
        (client.windows, client.held) = Producer::for_windows();
        for part in [Part::Displays, Part::Windows] {
            if let Err(error) = self.write_locked(&mut client, part) {
                tracing::warn!("omniwm: could not hand over: {error}");
            }
        }
        client.producer_ids().to_vec()
    }

    /// Remove the claim files, which gives up everything they claim.
    pub(super) fn withdraw(&self) {
        let mut client = self.state.lock();
        for part in [Part::Displays, Part::Windows, Part::Held] {
            remove_claim_file(&client.root, &client.producer(part).id);
            client.producer_mut(part).last = None;
        }
        client.forget_windows();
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
        // A reservation may be the first write in a new session, before inventory sync.
        client.clear_old_session_pins(&capability);
        // The window file goes first: `OmniWM` may read one before the other
        // is there, and refuses a reopened window in the file it read then. A
        // wait watches the window file.
        let written = client.write_if_changed(part, capability.clone(), &self.gate)?;
        if part == Part::Windows {
            client.write_if_changed(Part::Held, capability, &self.gate)?;
        }
        Ok(written)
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

    /// Wait until `OmniWM` acknowledges `claim`.
    fn wait(&self, claim: Claim<'_>, refresh: impl Fn()) -> Result<(), WaitError> {
        if objc2::MainThreadMarker::new().is_some() {
            return Err(WaitError::Unavailable(
                "OmniWM's acknowledgement wait would block the UI thread; retry from a background task"
                    .into(),
            ));
        }
        let part = claim.part();
        let started = Instant::now();
        let default_deadline = started + ACK_TIMEOUT;
        let deadline = crate::mac::claims::confirm_deadline()
            .map_or(default_deadline, |cap| cap.min(default_deadline));
        let budget = deadline.saturating_duration_since(started);
        let mut turns = 0;
        let mut asked_anew = false;
        loop {
            self.ensure_omniwm_running()?;
            refresh();
            let (progress, session) = {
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
                if matches!(claim, Claim::WindowOwner(_)) && !capability.window_owner_reservations {
                    return Err(WaitError::Unavailable(
                        "OmniWM does not advertise window owner reservations; the launch was not started"
                            .into(),
                    ));
                }
                let progress = match (client.progress(claim, &capability), claim) {
                    // OmniWM refuses a window that closed and opened again until
                    // a generation of the file leaves it out.
                    (Err(WaitError::Refused(_)), Claim::Window(id)) if !asked_anew => {
                        asked_anew = true;
                        client.aside.insert(id);
                        client.refused.insert(id);
                        self.write_locked(&mut client, part)
                            .map_err(WaitError::Unavailable)?;
                        Progress::Pending
                    }
                    (progress, _) => progress?,
                };
                if matches!(progress, Progress::Pending) && part == Part::Windows {
                    client.take_turn(claim, &capability, &mut turns);
                }
                (progress, capability.session)
            };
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
                    "OmniWM did not apply the {claim} within {}{settling} ({})",
                    format_wait_budget(budget),
                    self.state.lock().generations(part, &session),
                )));
            }
            std::thread::sleep(POLL);
        }
    }

    pub(super) fn wait_window(&self, window: u32, refresh: impl Fn()) -> Result<(), String> {
        self.wait(Claim::Window(window), refresh)
            .map_err(WaitError::into_message)
    }

    pub(super) fn wait_reservation(&self, token: &str) -> Result<(), String> {
        self.wait(Claim::Reservation(token), || {})
            .map_err(WaitError::into_message)
    }

    pub(super) fn wait_display(&self, id: u32, token: &str) -> Result<(), String> {
        self.wait(Claim::Display(id, token), || {})
            .map_err(WaitError::into_message)
    }

    pub(super) fn wait_window_owner(&self, token: &str) -> Result<(), WaitError> {
        self.wait(Claim::WindowOwner(token), || {})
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
