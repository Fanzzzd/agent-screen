//! Where a new Agent Display lands, and whether Agent Screen may make
//! another (#220).
//!
//! macOS can put a new display in a mirror set with the main display: it
//! lands at the main display's origin, and the main display switches to
//! the new display's size until the new display goes. On 2026-11-18 every
//! display that got unit 9 did, in both instances and across a restart.
//! `WindowServer` does that when it has no stored arrangement that fits the
//! new set of displays, and only then (`StoredSets`). So a new display that
//! lands over a user display, or whose arrival changed a user display's
//! size to its own, has its mirror turned off, is parked, and that
//! arrangement is stored for the set: the user's screen flashes once per
//! set and size, and the display stays (`OnLanding::Unmirror`).
//!
//! `WindowServer` keeps one arrangement per set of displays, whatever their
//! sizes: a set stored at another size since mirrors again, and is
//! unmirrored and stored again like a new one. When unmirroring fails, or
//! the same set at the same sizes mirrors again soon after Agent Screen
//! stored it, the display is released at once, as in 0.1.39. That
//! instance then makes no display while the same number of displays is
//! online, or that would get the same unit number, in that login session,
//! for 30 minutes or until the user allows it (`BadUnits`): every retry
//! would resize the user's screen again.

use crate::arrangement::{Role, Screen};
#[cfg(not(test))]
use crate::prelude::*;

/// What a new display's arrival did to the user's displays.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Landing {
    /// It sits apart from the user's displays, which kept their sizes.
    Clear,
    /// It overlaps user display `user` or shares its origin: macOS put the
    /// two in a mirror set.
    OnUser { user: u32 },
    /// User display `user` changed size, `from` → `to` in points, as a
    /// display mirroring a new one takes the new one's size.
    UserResized {
        user: u32,
        from: (f64, f64),
        to: (f64, f64),
    },
}

impl Landing {
    /// Whether the new display has to go at once.
    pub fn takes_user_display(&self) -> bool {
        !matches!(self, Self::Clear)
    }
}

/// Where display `new` landed, from the displays `before` it was made and
/// `after`, and the displays now in a mirror set, `mirrored`. Clear when
/// `new` isn't among `after`: parking checks that.
///
/// A user display that changed size counts only when it took the new
/// display's size or is in a mirror set: the user may change resolution,
/// close the lid or connect Sidecar meanwhile.
pub fn landing(new: u32, before: &[Screen], after: &[Screen], mirrored: &[u32]) -> Landing {
    let Some(made) = after.iter().find(|s| s.id == new) else {
        return Landing::Clear;
    };
    let users = || after.iter().filter(|s| s.id != new && s.role == Role::User);
    if let Some(user) = users().find(|u| {
        made.rect.intersects(&u.rect) || (made.rect.x, made.rect.y) == (u.rect.x, u.rect.y)
    }) {
        return Landing::OnUser { user: user.id };
    }
    if mirrored.contains(&new) {
        let user = users()
            .find(|u| mirrored.contains(&u.id))
            .or_else(|| users().next())
            .map_or(0, |u| u.id);
        return Landing::OnUser { user };
    }
    for user in users() {
        let Some(was) = before.iter().find(|b| b.id == user.id) else {
            continue;
        };
        let from = (was.rect.width, was.rect.height);
        let to = (user.rect.width, user.rect.height);
        let took_its_size = to == (made.rect.width, made.rect.height);
        if from != to && (took_its_size || mirrored.contains(&user.id)) {
            return Landing::UserResized {
                user: user.id,
                from,
                to,
            };
        }
    }
    Landing::Clear
}

/// The unit number `WindowServer` gives the next virtual display: 5 plus
/// the virtual displays online, the ones numbered 5 or more. Every display
/// in the #220 logs got that number, the closet's 5 included. Other apps'
/// virtual displays may shift it, so a mirror also refuses by the number
/// of displays online (`BadUnits::counts`).
pub fn next_unit(units_online: &[u32]) -> u32 {
    5 + u32::try_from(units_online.iter().filter(|&&u| u >= 5).count()).unwrap_or(u32::MAX - 5)
}

/// What a decision to make a display reads from the Mac.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Now<'a> {
    /// The unit the next display would get (`next_unit`).
    pub next_unit: u32,
    /// Displays online, the closet included.
    pub online: usize,
    /// The login session (CoreGraphics' unique session UUID); empty when
    /// unknown, which matches no record.
    pub session: &'a str,
    /// Seconds on a clock that only goes forward, for this process.
    pub secs: u64,
    /// Seconds since 1970, which the shared record's times use.
    pub wall: u64,
}

/// How long a display landing on the user's screen refuses new displays:
/// macOS kept mirroring unit 9 for hours on 2026-11-18, but a record
/// without end would refuse every agent until the displays changed.
pub const BAD_UNIT_SECS: u64 = 1800;

/// Where displays landed on the user's screen in login session `session`:
/// their unit numbers, and how many displays were online when each was
/// made, each with the time it last happened. It outlived Agent Screen's
/// restart on 2026-11-18, so the app keeps it in a file, one per instance:
/// another instance's landing is unmirrored there before it could refuse
/// anything, so a test instance's refusal doesn't refuse the user's agents.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct BadUnits {
    pub session: String,
    pub units: alloc::collections::BTreeMap<u32, u64>,
    pub counts: alloc::collections::BTreeMap<usize, u64>,
}

impl BadUnits {
    pub const fn new() -> Self {
        Self {
            session: String::new(),
            units: alloc::collections::BTreeMap::new(),
            counts: alloc::collections::BTreeMap::new(),
        }
    }

    /// A display with unit `unit`, made while `online` displays were
    /// online, landed on the user's screen in session `session` at `at`.
    /// Records of another session go.
    pub fn add(&mut self, session: &str, unit: u32, online: usize, at: u64) {
        if self.session != session {
            *self = Self::new();
            self.session = session.to_string();
        }
        self.units.insert(unit, at);
        self.counts.insert(online, at);
    }

    /// Both records' entries for session `session`, the later time of each.
    #[must_use]
    pub fn merged(&self, other: &Self, session: &str) -> Self {
        let mut out = Self {
            session: session.to_string(),
            ..Self::new()
        };
        for record in [self, other] {
            if !session.is_empty() && record.session == session {
                for (&unit, &at) in &record.units {
                    let t = out.units.entry(unit).or_insert(at);
                    *t = (*t).max(at);
                }
                for (&count, &at) in &record.counts {
                    let t = out.counts.entry(count).or_insert(at);
                    *t = (*t).max(at);
                }
            }
        }
        out
    }

    /// For how many more seconds the next display would be refused: its
    /// unit landed on the user's screen, or a display did with as many
    /// displays online, less than `BAD_UNIT_SECS` ago. None when it may be
    /// made.
    pub fn refuses_for(&self, now: &Now) -> Option<u64> {
        if now.session.is_empty() || self.session != now.session {
            return None;
        }
        let left = |at: u64| {
            (at + BAD_UNIT_SECS)
                .checked_sub(now.wall)
                .filter(|&l| l > 0)
        };
        let unit = self.units.get(&now.next_unit).copied().and_then(left);
        let count = self.counts.get(&now.online).copied().and_then(left);
        unit.max(count)
    }

    pub fn to_json(&self) -> serde_json::Value {
        let pairs = |m: Vec<(u64, u64)>| m.into_iter().map(|(k, t)| [k, t]).collect::<Vec<_>>();
        serde_json::json!({
            "session": self.session,
            "units": pairs(self.units.iter().map(|(&u, &t)| (u64::from(u), t)).collect()),
            "counts": pairs(self.counts.iter().map(|(&c, &t)| (c as u64, t)).collect()),
        })
    }

    /// None for anything but what `to_json` writes.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let session = value.get("session")?.as_str()?.to_string();
        let pairs = |key: &str| -> Option<Vec<(u64, u64)>> {
            value
                .get(key)?
                .as_array()?
                .iter()
                .map(|pair| {
                    let pair = pair.as_array()?;
                    match pair.as_slice() {
                        [k, t] => Some((k.as_u64()?, t.as_u64()?)),
                        _ => None,
                    }
                })
                .collect()
        };
        let units = pairs("units")?
            .into_iter()
            .map(|(u, t)| u32::try_from(u).ok().map(|u| (u, t)))
            .collect::<Option<_>>()?;
        let counts = pairs("counts")?
            .into_iter()
            .map(|(c, t)| usize::try_from(c).ok().map(|c| (c, t)))
            .collect::<Option<_>>()?;
        Some(Self {
            session,
            units,
            counts,
        })
    }
}

/// How a creation, or a spare's reuse, ended.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Outcome {
    /// A new display is parked out of the cursor's way.
    Parked,
    /// A spare went to a session.
    Reused,
    /// A display with unit `unit`, made while `online` displays were
    /// online, landed on a user display at `at` (seconds since 1970) and
    /// was released (`Landing`), its mirror not kept off
    /// (`OnLanding::Release`).
    Mirrored { unit: u32, online: usize, at: u64 },
    /// Parking never verified a safe position with `online` displays
    /// online, at `secs`, and the display was released. A display
    /// `WindowServer` refused to make changed nothing and isn't one.
    Failed { online: usize, secs: u64 },
    /// Parking failed while none of the user's displays was awake, so no
    /// spot could be checked against them. Display sleep says nothing of
    /// the next try, so it neither counts nor clears a failure (#286).
    Unverifiable,
}

/// Parking failures in a row, with the same displays online, after which
/// Agent Screen stops making displays for `FAILURE_PAUSE_SECS`. Each
/// failed attempt moved the other displays.
pub const FAILURES_BEFORE_REFUSAL: u32 = 2;
pub const FAILURE_PAUSE_SECS: u64 = 600;

/// Whether Agent Screen may make another display, from how the last ones
/// ended in this process. Mirrors this instance recorded before a restart
/// come in as its file's `BadUnits` at each decision.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct CreationGuard {
    bad: BadUnits,
    failures_in_a_row: u32,
    failed_online: usize,
    failed_at: u64,
}

impl CreationGuard {
    pub const fn new() -> Self {
        Self {
            bad: BadUnits::new(),
            failures_in_a_row: 0,
            failed_online: 0,
            failed_at: 0,
        }
    }

    /// The user allowed new displays again.
    pub fn clear_bad_units(&mut self) {
        self.bad = BadUnits::new();
    }

    /// Whether a display landing on the user's screen is what refuses new
    /// displays `now`, rather than parking failures.
    pub fn paused_by_mirror(&self, file: &BadUnits, now: &Now) -> bool {
        self.bad
            .merged(file, now.session)
            .refuses_for(now)
            .is_some()
    }

    pub fn record(&mut self, outcome: Outcome, session: &str) {
        match outcome {
            Outcome::Parked | Outcome::Reused => self.failures_in_a_row = 0,
            Outcome::Unverifiable => {}
            Outcome::Mirrored { unit, online, at } => self.bad.add(session, unit, online, at),
            Outcome::Failed { online, secs } => {
                if online != self.failed_online {
                    self.failures_in_a_row = 0;
                }
                self.failures_in_a_row += 1;
                self.failed_online = online;
                self.failed_at = secs;
            }
        }
    }

    /// Why no new display may be made `now`, for the agent, with `file`
    /// the mirrors every instance recorded; None while one may.
    pub fn refusal(&self, file: &BadUnits, now: &Now) -> Option<String> {
        if let Some(left) = self.bad.merged(file, now.session).refuses_for(now) {
            Some(format!(
                "Agent Screen made no display: macOS put the last new display on top of the user's screen and changed the screen's resolution, Agent Screen could not keep that mirror off, and the next display would get the same unit number or the same number of displays online. Do not retry create_display. Keep working on a display you already have, or tell the user, who can choose Allow New Displays in Agent Screen's menu. Otherwise new displays are allowed again in {} min, or sooner once the displays online change so that both the unit number and the count differ.",
                left.div_ceil(60)
            ))
        } else if self.failures_in_a_row >= FAILURES_BEFORE_REFUSAL
            && self.failed_online == now.online
            && now.secs < self.failed_at + FAILURE_PAUSE_SECS
        {
            Some(format!(
                "Agent Screen made no display: macOS failed twice in a row to place a new display out of the user's way, and each attempt moved the user's displays. Do not retry create_display now. Keep working on a display you already have. Agent Screen makes displays again in {} min or once the number of displays online changes.",
                (self.failed_at + FAILURE_PAUSE_SECS - now.secs).div_ceil(60)
            ))
        } else {
            None
        }
    }
}

/// An arrangement as `WindowServer` stores it: each online display's
/// identity (its UUID) with its size in points, sorted. `WindowServer` keeps
/// one arrangement per set of identities (`display_set`), the last one
/// stored, and applies it only while every display can run at its stored
/// size ("validation: no available match for persisted mode" otherwise).
pub fn arrangement_key(displays: &[(String, (u32, u32))]) -> String {
    let mut words: Vec<String> = displays
        .iter()
        .map(|(uuid, (w, h))| format!("{uuid}@{w}x{h}"))
        .collect();
    words.sort();
    words.join(" ")
}

/// The identities in `arrangement_key` `key`, without sizes: what
/// `WindowServer` keys its stored arrangements by. On 2026-11-18 its 851
/// stored arrangements had 851 different sets.
pub fn display_set(key: &str) -> String {
    let mut words: Vec<&str> = key
        .split(' ')
        .map(|w| w.rsplit_once('@').map_or(w, |(uuid, _)| uuid))
        .collect();
    words.sort_unstable();
    words.join(" ")
}

/// `arrangement_key` of the displays online `now` (id, UUID, size), each
/// display that was online `before` (id, size) at its size then. A user
/// display mirroring a new one runs at the new one's size meanwhile: this
/// is the key of the set as it is once the mirror is off.
pub fn arrangement_key_before(
    now: &[(u32, String, (u32, u32))],
    before: &[(u32, (u32, u32))],
) -> String {
    let displays: Vec<(String, (u32, u32))> = now
        .iter()
        .map(|(id, uuid, size)| {
            let size = before
                .iter()
                .find(|(b, _)| b == id)
                .map_or(*size, |&(_, s)| s);
            (uuid.clone(), size)
        })
        .collect();
    arrangement_key(&displays)
}

/// A user display as it was before Agent Screen made a display.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct UserBefore {
    pub id: u32,
    pub origin: (f64, f64),
    /// The display it mirrored, by the user's choice: a projector showing
    /// the built-in display. None when it mirrored none.
    pub mirrors: Option<u32>,
}

/// One display configuration that undoes what a new display's arrival did
/// to the user's displays (`unmirror_plan`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct UnmirrorPlan {
    /// Displays to take out of their mirror set.
    pub unmirror: Vec<u32>,
    /// User mirrors to set again, (display, the display it mirrors).
    pub remirror: Vec<(u32, u32)>,
    /// User displays to put back at their earlier origins.
    pub origins: Vec<(u32, (f64, f64))>,
    /// User displays to give back their earlier mode.
    pub modes: Vec<u32>,
}

/// What to configure once new displays `new` landed on the user's screen,
/// from the user displays `before` and what each online display mirrors
/// `now` (display, master). Only mirrors a new display is in come apart:
/// the new displays, and the displays mirroring one. A mirror the user
/// chose before stays, set again where macOS moved it to a new display.
/// A display mirroring another shares that one's origin and mode, so only
/// displays that mirrored none before get theirs back.
pub fn unmirror_plan(before: &[UserBefore], now: &[(u32, u32)], new: &[u32]) -> UnmirrorPlan {
    let master_now = |d: u32| now.iter().find(|&&(s, _)| s == d).map(|&(_, m)| m);
    let mut plan = UnmirrorPlan::default();
    for u in before {
        match u.mirrors {
            Some(m) if before.iter().any(|b| b.id == m) => {
                if master_now(u.id) != Some(m) {
                    plan.remirror.push((u.id, m));
                }
            }
            Some(_) => {}
            None => {
                if master_now(u.id).is_some_and(|m| new.contains(&m)) {
                    plan.unmirror.push(u.id);
                }
                plan.origins.push((u.id, u.origin));
                plan.modes.push(u.id);
            }
        }
    }
    for &d in new {
        if !plan.unmirror.contains(&d) {
            plan.unmirror.push(d);
        }
    }
    // Others' displays macOS put under a new one.
    for &(d, m) in now {
        if new.contains(&m)
            && !plan.unmirror.contains(&d)
            && !plan.remirror.iter().any(|&(r, _)| r == d)
        {
            plan.unmirror.push(d);
        }
    }
    plan
}

/// What Agent Screen does with a new display that landed on the user's
/// screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OnLanding {
    /// Turn the mirror off, park the display and store that arrangement
    /// for this set (`kCGConfigurePermanently`), then keep the display.
    /// `WindowServer` applies a stored arrangement that fits instead of its
    /// default, so the same set at the same size lands parked next time.
    Unmirror,
    /// Release it at once and refuse new displays (`BadUnits`).
    Release,
}

impl OnLanding {
    /// Each landing flashes the user's screen. Only unmirror when both
    /// the arrangement and the saved instance history allow another try.
    /// A failed check or a write that lasts only this launch is an error.
    pub fn after_checks<E>(arrangement: Result<Self, E>, history: Result<Self, E>) -> Self {
        match (arrangement, history) {
            (Ok(Self::Unmirror), Ok(Self::Unmirror)) => Self::Unmirror,
            _ => Self::Release,
        }
    }
}

/// Most sets `StoredSets` remembers; the oldest go first.
pub const STORED_SETS_MAX: usize = 256;

/// How long after Agent Screen stored an arrangement a mirror of that same
/// arrangement means `WindowServer` doesn't apply it (`OnLanding::Release`).
/// Later, something else has replaced it in between, the user's System
/// Settings or another app, and it is stored again. Also the window in
/// which `UNMIRRORS_PER_SET` counts.
pub const FRESH_STORE_SECS: u64 = BAD_UNIT_SECS;

/// Unmirrors of one set of displays, at any sizes, within
/// `FRESH_STORE_SECS` after which the next landing of that set is released.
/// Each size stored replaces the set's arrangement, so sizes that alternate
/// would flash the user's screen at every creation.
pub const UNMIRRORS_PER_SET: usize = 2;

/// Displays landing on the user's screen in one instance within
/// `FRESH_STORE_SECS`, at any sets and sizes, the last of which is released
/// (`RecentMirrors`): each is a flash of the user's screen, and each size
/// has its own serial, so its own set, which `UNMIRRORS_PER_SET` counts
/// apart.
pub const MIRRORS_PER_INSTANCE: usize = 3;

/// When displays of this instance landed on the user's screen (seconds
/// since 1970), unmirrored or released, within `FRESH_STORE_SECS`. Kept
/// apart from `StoredSets`, so forgetting a set doesn't reset it.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct RecentMirrors {
    pub times: Vec<u64>,
}

impl RecentMirrors {
    pub const fn new() -> Self {
        Self { times: Vec::new() }
    }

    /// Release when this is the instance's `MIRRORS_PER_INSTANCE`th landing
    /// in the window, independently of the arrangement check.
    pub fn on_landing(&self, now: u64) -> OnLanding {
        let recent = self
            .times
            .iter()
            .filter(|&&t| now < t + FRESH_STORE_SECS)
            .count();
        if recent + 1 >= MIRRORS_PER_INSTANCE {
            OnLanding::Release
        } else {
            OnLanding::Unmirror
        }
    }

    /// A display landed on the user's screen at `at`.
    pub fn landed(&mut self, at: u64) {
        self.times.retain(|&t| at < t + FRESH_STORE_SECS);
        self.times.push(at);
    }

    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({ "mirrors": self.times })
    }

    /// None for anything but what `to_json` writes.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let times = value
            .get("mirrors")?
            .as_array()?
            .iter()
            .map(serde_json::Value::as_u64)
            .collect::<Option<_>>()?;
        Some(Self { times })
    }
}

/// The arrangement Agent Screen last stored for a set, and when it
/// unmirrored the set (seconds since 1970), the last time last.
#[derive(Clone, PartialEq, Debug)]
pub struct StoredSet {
    pub key: String,
    pub unmirrors: Vec<u64>,
}

impl StoredSet {
    /// When the arrangement was stored.
    pub fn at(&self) -> u64 {
        self.unmirrors.last().copied().unwrap_or(0)
    }
}

/// The arrangements (`arrangement_key`) Agent Screen stored after macOS
/// mirrored a new display, one per set of displays (`display_set`) as
/// `WindowServer` keeps them. `WindowServer` keeps stored arrangements across
/// logins, so the app keeps this in a file all instances share.
///
/// Why: since 2026-11-17 17:05 this Mac's `WindowServer` gives a set it has
/// no fitting arrangement for a default that mirrors the built-in display
/// onto the new one ("Applying default configuration … `is_mirror`: 0x1").
/// A set with one never mirrored: at 13:38 serial 3 came up parked at
/// 1728,-2400, where it had been before. A set stored at another size
/// since did: at 16:44 a 1280x800 display mirrored, its set stored at
/// 1280x800 at 14:34, then at 1200x800 and 1152x800.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct StoredSets {
    /// `display_set` → what Agent Screen stored for it.
    pub sets: alloc::collections::BTreeMap<String, StoredSet>,
}

impl StoredSets {
    pub const fn new() -> Self {
        Self {
            sets: alloc::collections::BTreeMap::new(),
        }
    }

    /// At `now` (seconds since 1970): release a landing of arrangement
    /// `key` when Agent Screen stored that very arrangement less than
    /// `FRESH_STORE_SECS` ago, or unmirrored its set `UNMIRRORS_PER_SET`
    /// times in that window. Any other landing, a set stored at another
    /// size since included, is unmirrored and stored like a new one.
    pub fn on_landing(&self, key: &str, now: u64) -> OnLanding {
        let Some(set) = self.sets.get(&display_set(key)) else {
            return OnLanding::Unmirror;
        };
        let fresh = |t: u64| now < t + FRESH_STORE_SECS;
        let recent = set.unmirrors.iter().filter(|&&t| fresh(t)).count();
        if (set.key == key && fresh(set.at())) || recent >= UNMIRRORS_PER_SET {
            OnLanding::Release
        } else {
            OnLanding::Unmirror
        }
    }

    /// Agent Screen unmirrored and stored arrangement `key` at `at`,
    /// replacing what its set had, as `WindowServer` does.
    pub fn stored(&mut self, key: &str, at: u64) {
        let set = display_set(key);
        let mut unmirrors: Vec<u64> = self.sets.get(&set).map_or(Vec::new(), |s| {
            s.unmirrors
                .iter()
                .copied()
                .filter(|&t| at < t + FRESH_STORE_SECS)
                .collect()
        });
        unmirrors.push(at);
        self.sets.insert(
            set,
            StoredSet {
                key: key.to_string(),
                unmirrors,
            },
        );
        while self.sets.len() > STORED_SETS_MAX {
            let oldest = self
                .sets
                .iter()
                .min_by_key(|&(set, s)| (s.at(), set.clone()))
                .map(|(set, _)| set.clone());
            match oldest {
                Some(set) => self.sets.remove(&set),
                None => break,
            };
        }
    }

    /// `key`'s set was released. Forgotten, the next landing after the
    /// refusal tries unmirroring again: at worst one flash per refusal, as
    /// 0.1.39.
    pub fn forget(&mut self, key: &str) {
        self.sets.remove(&display_set(key));
    }

    pub fn to_json(&self) -> serde_json::Value {
        let keys: Vec<serde_json::Value> = self
            .sets
            .values()
            .map(|s| serde_json::json!([s.key, s.at(), s.unmirrors]))
            .collect();
        serde_json::json!({ "stored": keys })
    }

    /// None for anything but what `to_json` writes. 0.1.40 wrote each
    /// arrangement with its time only, several per set: the newest counts.
    pub fn from_json(value: &serde_json::Value) -> Option<Self> {
        let mut out = Self::new();
        for row in value.get("stored")?.as_array()? {
            let (key, at, unmirrors) = match row.as_array()?.as_slice() {
                [k, t] => (k.as_str()?, t.as_u64()?, vec![t.as_u64()?]),
                [k, t, u] => (
                    k.as_str()?,
                    t.as_u64()?,
                    u.as_array()?
                        .iter()
                        .map(serde_json::Value::as_u64)
                        .collect::<Option<Vec<u64>>>()?,
                ),
                _ => return None,
            };
            if unmirrors.last() != Some(&at) {
                return None;
            }
            let newer = out.sets.get(&display_set(key)).is_none_or(|s| at >= s.at());
            if newer {
                out.sets.insert(
                    display_set(key),
                    StoredSet {
                        key: key.to_string(),
                        unmirrors,
                    },
                );
            }
        }
        Some(out)
    }
}

#[cfg(test)]
mod tests;
