//! Limits on adding virtual displays. Each display added is a
//! reconfiguration every app on the Mac handles, and while it is connected
//! `ColorSync` answers more requests (ADR 0009). Two rules keep that in
//! bounds: agents get `limit` new displays per `window`, and no display is
//! added once `WindowServer`'s color request would take longer than
//! `BUDGET_MS`.

use crate::arrangement::OldSide;
use crate::host::Instant;
use crate::host::Mutex;
#[cfg(not(test))]
use crate::prelude::*;
use crate::sync::LockExt as _;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use core::time::Duration;

/// The longest an answer to `WindowServer`'s color request may take, against
/// its 50 ms limit (ADR 0009).
pub const BUDGET_MS: f64 = 40.0;

/// A sliding count of displays made new.
#[derive(Debug)]
pub struct MadeLimit {
    made: VecDeque<Instant>,
    limit: usize,
    window: Duration,
}

impl MadeLimit {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            made: VecDeque::new(),
            limit,
            window,
        }
    }

    /// Whether one more display may be made at `now`; otherwise how long
    /// until one may. `limit` overrides the limit given at `new`.
    pub fn allows(&mut self, now: Instant, limit: Option<usize>) -> Result<(), Duration> {
        while self
            .made
            .front()
            .is_some_and(|t| now.saturating_duration_since(*t) > self.window)
        {
            self.made.pop_front();
        }
        if self.made.len() < limit.unwrap_or(self.limit) {
            return Ok(());
        }
        let oldest = self.made.front().copied().unwrap_or(now);
        Err(self
            .window
            .saturating_sub(now.saturating_duration_since(oldest)))
    }

    /// A display was made new at `now`.
    pub fn record(&mut self, now: Instant) {
        self.made.push_back(now);
    }
}

/// What `ColorSync` keeps, as the last helper run or count found it.
#[derive(Clone, Copy, Debug)]
pub struct ColorState {
    /// Display records `ColorSync` keeps; `None` till first counted.
    pub records: Option<usize>,
    /// The helper is set up, which makes each record cheaper to look up.
    pub helper_ready: bool,
}

impl ColorState {
    /// How long `WindowServer`'s color request takes with `online` displays,
    /// in ms.
    pub fn request_ms(&self, online: usize) -> f64 {
        let per_record = if self.helper_ready { 0.05 } else { 0.2 };
        let count = |n: usize| f64::from(u32::try_from(n).unwrap_or(u32::MAX));
        let records = count(self.records.unwrap_or(0));
        count(online) * (1.0 + records * per_record)
    }

    /// The most displays online this state allows, or None till counted.
    pub fn most_online(&self) -> Option<usize> {
        // Each display costs at least 1 ms, so no more than 40 fit.
        self.records.map(|_| {
            (1..=64)
                .take_while(|&n| self.request_ms(n) <= BUDGET_MS)
                .last()
                .unwrap_or(0)
        })
    }

    /// The most displays online with the helper set up, when that is more
    /// than now: what the user would gain by setting it up.
    pub fn more_with_helper(&self) -> Option<usize> {
        let now = self.most_online()?;
        let with = Self {
            helper_ready: true,
            ..*self
        }
        .most_online()?;
        (with > now).then_some(with)
    }

    /// Whether a display may be added to `online` displays, of which
    /// `retiring` ended displays waiting to go and `spares` spares can be
    /// released. Retiring ones go first: no agent waits for them.
    pub fn allows(&self, online: usize, retiring: usize, spares: usize) -> Budget {
        // Till counted, no guess refuses a display.
        if self.records.is_none() {
            return Budget::Allow;
        }
        let with_one_more = online + 1;
        if self.request_ms(with_one_more) <= BUDGET_MS {
            return Budget::Allow;
        }
        let fits = |released: usize| {
            released > 0 && self.request_ms(with_one_more.saturating_sub(released)) <= BUDGET_MS
        };
        if fits(retiring) {
            return Budget::Release { spares: false };
        }
        if fits(retiring + spares) {
            return Budget::Release { spares: true };
        }
        Budget::Refuse
    }

    /// The displays to release for one display more with `online`
    /// online, among the ended ones in `retiring` and the `spares`. A
    /// display `old` keeps frozen on the old side is never released and
    /// frees nothing (ADR 0026); a refusal says which of them would have
    /// made room.
    pub fn release_for_one_more(
        &self,
        online: usize,
        retiring: &[u32],
        spares: &[u32],
        old: &OldSide,
    ) -> Result<Vec<u32>, Refused> {
        let split = |ids: &[u32]| -> (Vec<u32>, Vec<u32>) {
            ids.iter().copied().partition(|&id| !old.frozen(id))
        };
        let ((free_retiring, held_retiring), (free_spares, held_spares)) =
            (split(retiring), split(spares));
        match self.allows(online, free_retiring.len(), free_spares.len()) {
            Budget::Allow => Ok(Vec::new()),
            Budget::Release { spares: false } => Ok(free_retiring),
            Budget::Release { spares: true } => Ok([free_retiring, free_spares].concat()),
            Budget::Refuse => {
                let would_fit = self.allows(online, retiring.len(), spares.len()) != Budget::Refuse;
                Err(Refused {
                    held: if would_fit {
                        [held_retiring, held_spares].concat()
                    } else {
                        Vec::new()
                    },
                })
            }
        }
    }
}

/// One display more was refused (`ColorState::release_for_one_more`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Refused {
    /// The ended displays and spares frozen on the old side whose release
    /// would have made room. Empty when even they would not.
    pub held: Vec<u32>,
}

/// Why a display keeps the old side frozen, as a refusal tells an agent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keeps {
    /// A session uses it: that session can end it.
    Session,
    /// A Review Display: only the user decides where its windows go.
    Review,
}

/// A display that keeps the old side frozen, with the label the user knows
/// it by.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keeper {
    pub id: u32,
    pub label: String,
    pub keeps: Keeps,
}

/// What holds the displays online when the color budget refuses one more,
/// and what would let more fit.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Room {
    /// Agent Displays that agent sessions are using.
    pub working: usize,
    /// Review Displays: ended, with windows the user hasn't reviewed.
    pub review: Vec<Keeper>,
    /// The displays that would fit online with the `ColorSync` helper set
    /// up, when it isn't and that is more (`ColorState::more_with_helper`).
    pub with_helper: Option<usize>,
    /// Displays being made, for an agent, Peek or a spare, that no
    /// session holds yet (`Making::pending`).
    pub making: usize,
    /// Agent Displays are frozen on the side they parked on before the
    /// user changed it (ADR 0026): those there go only together.
    pub frozen: bool,
}

/// What an Agent Display online holds the room for, as `Room` counts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Holds {
    /// A live display an agent session owns.
    Session,
    /// An ended display: it goes once no window is left on it, or once
    /// the user finishes reviewing it.
    Review,
}

impl Holds {
    /// What a display that is `ended`, `live` and `owned` by a session
    /// holds the room for. None for one no session owns, such as Peek's
    /// or the Transit Display: no session's end frees it.
    pub fn of(ended: bool, live: bool, owned: bool) -> Option<Self> {
        if ended {
            Some(Self::Review)
        } else if live && owned {
            Some(Self::Session)
        } else {
            None
        }
    }
}

impl Room {
    /// Count display `id`, known to the user as `label`.
    pub fn count(&mut self, id: u32, label: String, holds: Holds) {
        match holds {
            Holds::Session => self.working += 1,
            Holds::Review => self.review.push(Keeper {
                id,
                label,
                keeps: Keeps::Review,
            }),
        }
    }
}

fn reviewing(keeper: &Keeper) -> String {
    format!(
        "ask the user to finish reviewing display {} (\"{}\") in Agent Screen",
        keeper.id, keeper.label
    )
}

/// What an agent reads when the color budget refuses its display, with
/// `online` displays online. When frozen displays would have made room
/// (`refused.held`), it names each of the `keepers` that hold them there and
/// what ends that: a Review Display nobody finishes would otherwise refuse
/// displays for good with nothing an agent could do about it. Otherwise it
/// says what `room` holds and when to try again: ten agents started at
/// once on a Mac that fit eight Agent Displays, and the two refused gave
/// up after one retry, telling the user to turn on access to their own
/// screens. When the `ColorSync` helper would let more fit, it says so: that
/// is the one step that raises the limit. English only: agents read it.
pub fn refusal(online: usize, refused: &Refused, keepers: &[Keeper], room: &Room) -> String {
    let counted = if room.making > 0 {
        "displays online or being made"
    } else {
        "displays online"
    };
    let why = format!(
        "This Mac has {online} {counted}, and with another, macOS would take longer than it allows to look up their color profiles on every display change, so every app would stutter."
    );
    let own = "Keep working on a display you have, or end one you no longer need with end_display.";
    let helper = room.with_helper.map(|more| {
        format!(
            " Agent Screen's ColorSync helper is not set up or needs an update; with it, {more} displays fit online. Tell the user they can set up Smooth Display Changes in Agent Screen Settings, under Agent Displays."
        )
    });
    let helper = helper.as_deref().unwrap_or_default();
    if refused.held.is_empty() {
        let working = match room.working {
            0 => String::new(),
            1 => " 1 of them is an Agent Display an agent session is using.".to_string(),
            n => format!(" {n} of them are Agent Displays agent sessions are using."),
        };
        let making = match room.making {
            0 => String::new(),
            1 => " 1 of them is still being made.".to_string(),
            n => format!(" {n} of them are still being made."),
        };
        let frees = if room.working + room.making > 0 {
            " A session's display makes room once the session ends it with end_display or disconnects with no window left on it; one with windows left waits for the user's review."
        } else {
            ""
        };
        let frozen = if room.frozen {
            " Displays on the side of the user's screens that Agent Displays parked on before the user changed it go only together, once none there is in use."
        } else {
            ""
        };
        let review = if room.review.is_empty() {
            String::new()
        } else {
            let steps: Vec<String> = room.review.iter().map(reviewing).collect();
            let n = room.review.len();
            let ended = if n == 1 {
                "1 has ended and goes once no window is left on it".to_string()
            } else {
                format!("{n} have ended and go once no window is left on them")
            };
            format!(" {ended}; to make room sooner, {}.", steps.join(", and "))
        };
        let again = if room.working + room.making + room.review.len() > 0 {
            " If you have none, call create_display again in a few minutes, once a display has gone."
        } else {
            ""
        };
        return format!("{why}{working}{making}{frees}{frozen}{review}{helper} {own}{again}");
    }
    let held = match refused.held.len() {
        1 => "1 unused Agent Display would make room, but it waits".to_string(),
        n => format!("{n} unused Agent Displays would make room, but they wait"),
    };
    let steps: Vec<String> = keepers
        .iter()
        .map(|k| match k.keeps {
            Keeps::Session => format!(
                "end display {} (\"{}\") with end_display if it is yours",
                k.id, k.label
            ),
            Keeps::Review => reviewing(k),
        })
        .collect();
    let free = if steps.is_empty() {
        "Agent Screen makes that room itself once the user is idle: call create_display again in a minute."
            .to_string()
    } else {
        format!("To make that room, {}.", steps.join(", and "))
    };
    format!(
        "{why} {held} on the side of the user's screens that Agent Displays parked on before the user changed it, until no display there is in use. {free}{helper} {own}"
    )
}

/// The displays being made. A new display passes the budget well before
/// macOS has it online: macOS takes 300 to 500 ms to make one, and the
/// displays asked for meanwhile wait their turn. Counting only displays
/// online let parallel `create_display` calls each find room for one more,
/// and pass the budget together (#477). Each display being made holds a
/// `Slot`, keyed by its serial, until its creation returns, made or not.
#[derive(Clone, Debug, Default)]
pub struct Making(Arc<Mutex<Vec<u32>>>);

impl Making {
    /// Hold a place for the display with `serial` till the slot drops.
    pub fn reserve(&self, serial: u32) -> Slot {
        self.held().push(serial);
        Slot {
            making: self.clone(),
            serial,
        }
    }

    /// The displays a new one is added to: the `online` ones, of which
    /// Agent Screen's have `online_serials`, and each display being made
    /// that isn't online yet. One already online counts once.
    pub fn counted(&self, online: usize, online_serials: &[u32]) -> usize {
        let pending = self
            .held()
            .iter()
            .filter(|serial| !online_serials.contains(serial))
            .count();
        online + pending
    }

    /// The displays being made now, online yet or not: each joins a
    /// session, Peek or the spares only once its creation returns.
    pub fn pending(&self) -> usize {
        self.held().len()
    }

    fn held(&self) -> crate::host::MutexGuard<'_, Vec<u32>> {
        self.0.locked()
    }
}

/// A display's place among those being made (`Making::reserve`). It goes
/// when dropped: once the display is online, or its creation failed.
#[derive(Debug)]
pub struct Slot {
    making: Making,
    serial: u32,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut held = self.making.held();
        if let Some(at) = held.iter().position(|&s| s == self.serial) {
            held.swap_remove(at);
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Budget {
    Allow,
    /// Allowed once every retiring display is released, and every spare
    /// too when `spares`.
    Release {
        spares: bool,
    },
    Refuse,
}

#[cfg(test)]
#[expect(clippy::float_cmp, reason = "exact float equality in budget tests")]
mod tests;
