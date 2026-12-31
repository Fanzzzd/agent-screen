//! The `Phones` registry: discovered phones, their display handles, and the
//! order the user sees them in. Attachment and element numbers live in
//! submodules.

#[cfg(not(test))]
use crate::prelude::*;
mod attachment;
mod elements;

pub use attachment::owner_matches;
pub use elements::{ElementError, PhoneInput, TreeRead};

use crate::phone::PHONE_HANDLE_BASE;
use crate::phone::PHONE_HANDLE_SPAN;
use crate::phone::PhoneAccessRequest;
use crate::phone::PhoneId;
use crate::phone::PhoneInfo;
use crate::phone::PhoneSession;
use crate::phone::hidden_duplicates;
use crate::phone::mirrored_usb;
use alloc::collections::BTreeMap;
use alloc::collections::BTreeSet;
use alloc::collections::VecDeque;

const REPLUG_WINDOW_MS: u64 = 180_000;

#[derive(Debug)]
struct Absence {
    replug_until_ms: Option<u64>,
    scans: u8,
}

impl Absence {
    fn new(session: &PhoneSession, now_ms: u64) -> Self {
        let attached =
            session.info.route == crate::phone::PhoneRoute::IosCoreDevice && session.is_live();
        Self {
            replug_until_ms: attached.then(|| now_ms.saturating_add(REPLUG_WINDOW_MS)),
            scans: 0,
        }
    }

    fn expired(&self, now_ms: u64) -> bool {
        self.replug_until_ms.is_some_and(|until| now_ms >= until)
    }

    fn evict(&mut self, session: &PhoneSession, max_misses: u8, now_ms: u64) -> bool {
        self.scans = self.scans.saturating_add(1);
        if self.replug_until_ms.is_some() && session.is_live() {
            self.expired(now_ms)
        } else {
            self.scans >= max_misses
        }
    }
}

/// Pure state registry for discovered phones, claims, Takeover, Kept phones,
/// and pending access requests.
#[derive(Default, Debug)]
pub struct Phones {
    pub devices: BTreeMap<PhoneId, PhoneSession>,
    /// Phones the user declined or explicitly disconnected from an agent.
    pub kept: BTreeSet<PhoneId>,
    pub requests: VecDeque<PhoneAccessRequest>,
    next_request_id: u64,
    next_attachment_id: u64,
    pointer_seq: u64,
    /// Display handles by phone, stable for the app's run so a phone
    /// unplugged and plugged back keeps its `display_id`.
    handles: BTreeMap<PhoneId, u32>,
    next_handle: u32,
    elements: BTreeMap<PhoneId, elements::Elements>,
    /// Last session `(session_key, connection)` that attached each phone in
    /// this app run, preserved across detach/unplug so an ended-display reply
    /// knows whether the calling session owned it in the current run.
    last_owner: BTreeMap<PhoneId, (String, u64)>,
    absent: BTreeMap<PhoneId, Absence>,
}

impl Phones {
    /// Merge a fresh discovery snapshot into the registry without losing live
    /// ownership, Takeover, or pointer state for phones that remain connected.
    /// Phones missing from `discovered` are removed immediately.
    pub fn sync(&mut self, discovered: Vec<PhoneInfo>) -> Vec<PhoneId> {
        self.sync_with_grace(discovered, 1, 0)
    }

    /// Whether the last discovery pass missed this phone.
    pub fn is_absent(&self, id: &str) -> bool {
        self.absent.contains_key(id)
    }

    /// Retain missing phones as unavailable until `max_misses`. With grace
    /// enabled, an attached `CoreDevice` iPhone gets three minutes to return
    /// regardless of scan frequency. `now_ms` is monotonic.
    pub fn sync_with_grace(
        &mut self,
        discovered: Vec<PhoneInfo>,
        max_misses: u8,
        now_ms: u64,
    ) -> Vec<PhoneId> {
        let max_misses = max_misses.max(1);
        let mut gone = Vec::new();
        let mut seen = BTreeSet::new();
        for mut info in discovered {
            seen.insert(info.id.clone());
            if let Some(absence) = self.absent.remove(&info.id)
                && absence.expired(now_ms)
            {
                self.devices.remove(&info.id);
                gone.push(info.id.clone());
            }
            if let Some(existing) = self.devices.get_mut(&info.id) {
                if (!info.available || info.route != existing.info.route)
                    && let Some(view) = self.elements.get_mut(&info.id)
                {
                    view.clear();
                }
                if info.screen_size.0 == 0 || info.screen_size.1 == 0 {
                    info.screen_size = existing.info.screen_size;
                }
                if info.platform == crate::phone::PhonePlatform::IosUsb && !info.available {
                    existing.attempts.note_probe_miss();
                }
                existing.info = info;
            } else {
                self.devices
                    .insert(info.id.clone(), PhoneSession::new(info));
            }
        }
        let missing: Vec<PhoneId> = self
            .devices
            .keys()
            .filter(|id| !seen.contains(*id))
            .cloned()
            .collect();
        for id in missing {
            if let Some(view) = self.elements.get_mut(&id) {
                view.clear();
            }
            if max_misses == 1 {
                gone.push(id);
                continue;
            }
            let Some(session) = self.devices.get_mut(&id) else {
                continue;
            };
            let absence = self
                .absent
                .entry(id.clone())
                .or_insert_with(|| Absence::new(session, now_ms));
            if absence.evict(session, max_misses, now_ms) {
                gone.push(id);
            } else {
                session.attempts.note_probe_miss();
                session.info.available = false;
                session.info.status_note =
                    Some("Device temporarily unreachable; reconnecting…".into());
            }
        }
        for id in &gone {
            if !seen.contains(id) {
                self.devices.remove(id);
            }
            self.absent.remove(id);
            self.requests.retain(|r| &r.phone_id != id);
        }
        self.absent.retain(|id, _| self.devices.contains_key(id));
        gone
    }

    pub fn get(&self, id: &str) -> Option<&PhoneSession> {
        self.devices.get(id)
    }

    /// The display handle of `phone_id`, assigned on first use.
    pub fn handle(&mut self, phone_id: &str) -> u32 {
        if let Some(handle) = self.handles.get(phone_id) {
            return *handle;
        }
        let handle = PHONE_HANDLE_BASE + self.next_handle;
        self.next_handle = (self.next_handle + 1) % PHONE_HANDLE_SPAN;
        self.handles.insert(phone_id.to_string(), handle);
        handle
    }

    /// Retire a removed or switched route so re-adding it never revives an old handle.
    pub fn retire_handle(&mut self, id: &str) {
        self.handles.remove(id);
        self.last_owner.remove(id);
        self.absent.remove(id);
        if let Some(view) = self.elements.get_mut(id) {
            view.clear();
        }
    }

    /// The phone a display handle names, if it was ever assigned.
    pub fn by_handle(&self, handle: u32) -> Option<&PhoneId> {
        self.handles
            .iter()
            .find_map(|(id, h)| (*h == handle).then_some(id))
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut PhoneSession> {
        self.devices.get_mut(id)
    }

    /// Added phones for Peek and agent listings: live agent-owned phones first,
    /// then available idle phones, then unavailable ones, sorted by name/id.
    pub fn ordered(&self) -> Vec<&PhoneSession> {
        let mut list: Vec<&PhoneSession> = self.devices.values().collect();
        list.sort_by(|a, b| {
            let rank = |p: &PhoneSession| -> u8 {
                if p.owner.is_some() {
                    0
                } else if p.info.available {
                    1
                } else {
                    2
                }
            };
            rank(a)
                .cmp(&rank(b))
                .then_with(|| a.info.name.cmp(&b.info.name))
                .then_with(|| a.info.id.cmp(&b.info.id))
        });
        list
    }

    /// The phones the user sees, one per physical phone (#378): as
    /// [`Phones::ordered`], without the entry [`hidden_duplicates`] hides
    /// when iPhone Mirroring shows an iPhone that is also on USB.
    pub fn shown(&self) -> Vec<&PhoneSession> {
        let ordered = self.ordered();
        let hidden = hidden_duplicates(&ordered);
        ordered
            .into_iter()
            .filter(|p| !hidden.contains(&p.info.id))
            .collect()
    }

    /// The other entry for the same physical phone as `phone_id`, when
    /// [`mirrored_usb`] pairs them.
    pub fn same_phone(&self, phone_id: &str) -> Option<&PhoneId> {
        let ordered = self.ordered();
        let (mirroring, usb) = mirrored_usb(&ordered)?;
        if mirroring.info.id == phone_id {
            Some(&usb.info.id)
        } else if usb.info.id == phone_id {
            Some(&mirroring.info.id)
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests;
