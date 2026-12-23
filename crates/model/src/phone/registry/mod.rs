//! The `Phones` registry: discovered phones, their display handles, and the
//! order the user sees them in. Dismissal and attachment live in submodules.

#[cfg(not(test))]
use crate::prelude::*;
mod attachment;
mod dismissal;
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
/// dismissed phones, and pending access requests.
#[derive(Default, Debug)]
pub struct Phones {
    pub devices: BTreeMap<PhoneId, PhoneSession>,
    /// Phones the user declined or explicitly disconnected from an agent.
    pub kept: BTreeSet<PhoneId>,
    /// Phones the user removed from Peek/Agent Screen until explicitly added
    /// back through Add Device.
    pub dismissed: BTreeSet<PhoneId>,
    /// Lowercased device name recorded when a named iPhone Mirroring entry is
    /// dismissed, persisted so restoring its matching USB iPhone while
    /// Mirroring is closed clears the Mirroring dismissal immediately.
    dismissed_mirroring_names: BTreeMap<PhoneId, String>,
    /// Lowercased device name recorded when a USB iPhone (non-iPadOS) is
    /// dismissed, persisted so restoring its matching Mirroring entry while USB
    /// is unplugged clears a unique offline USB dismissal immediately.
    dismissed_usb_names: BTreeMap<PhoneId, String>,
    /// Monotonic sequence number ordering user `dismiss` and `restore` actions
    /// across restarts so an older twin dismissal can never undo a newer
    /// explicit restore when an ambiguous same-name peer later disconnects.
    dismiss_seq: u64,
    /// Sequence number at which each currently dismissed phone was dismissed.
    dismissed_seq: BTreeMap<PhoneId, u64>,
    /// Sequence number at which each non-Mirroring phone ID was last explicitly
    /// restored (unique per device ID).
    restored_seq: BTreeMap<PhoneId, u64>,
    /// Sequence number at which iPhone Mirroring was last explicitly restored,
    /// keyed by lowercased device name (since Mirroring reuses one shared ID
    /// across different physical iPhones).
    restored_mirroring_seq: BTreeMap<String, u64>,
    /// Dismissed IDs loaded from a legacy array JSON file (pre-metadata schema)
    /// that have not yet been backfilled from a live scan. Only these IDs are
    /// eligible for one-time name backfill on `sync`; an explicit dismissal of
    /// an unnamed Mirroring window is never backfilled onto another iPhone.
    legacy_dismissed: BTreeSet<PhoneId>,
    pub requests: VecDeque<PhoneAccessRequest>,
    next_request_id: u64,
    next_attachment_id: u64,
    pointer_seq: u64,
    /// Display handles by phone, stable for the app's run so a phone
    /// unplugged and plugged back keeps its `display_id`.
    handles: BTreeMap<PhoneId, u32>,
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
            // Dismissed devices leave immediately so offline-restore and
            // twin-propagation state stay exact.
            if self.dismissed.contains(&id) || max_misses == 1 {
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
        self.sync_dismissals();
        gone
    }

    fn sync_dismissals(&mut self) {
        // Backfill device-name metadata ONLY for IDs loaded from a legacy array
        // JSON file (never for an explicit dismissal of an unnamed Mirroring
        // window, which must not later bind to whichever iPhone Mirroring opens).
        let legacy_online: Vec<PhoneId> = self
            .devices
            .keys()
            .filter(|id| self.dismissed.contains(*id) && self.legacy_dismissed.contains(*id))
            .cloned()
            .collect();
        for id in legacy_online {
            if self.note_dismissed_name_if_missing(&id) {
                self.legacy_dismissed.remove(&id);
            }
        }
        // Propagate dismissal across an active, explicitly named iPhone
        // Mirroring + USB pair (never for unnamed "iPhone Mirroring" or iPads),
        // UNLESS the visible side was explicitly restored more recently than
        // the hidden side was dismissed (scoped by Mirroring device name so
        // restoring Mirroring for iPhone A never suppresses propagation for
        // iPhone B, and dismissing Mirroring for iPhone A or an unnamed
        // Mirroring window never hides USB B).
        if let Some((mirroring_id, usb_id)) = self.active_named_mirroring_usb_pair() {
            let m_name = self
                .devices
                .get(&mirroring_id)
                .and_then(|p| Self::mirroring_device_name(&p.info));
            let m_dismissed = self.dismissed.contains(&mirroring_id);
            let u_dismissed = self.dismissed.contains(&usb_id);
            if m_dismissed && !u_dismissed {
                let name_matches = m_name.as_ref().is_some_and(|cur| {
                    self.dismissed_mirroring_names
                        .get(&mirroring_id)
                        .is_some_and(|recorded| recorded == cur)
                });
                let m_seq = self.dismissed_seq.get(&mirroring_id).copied().unwrap_or(0);
                let u_restored = self.restored_seq.get(&usb_id).copied();
                if name_matches && u_restored.is_none_or(|r| r <= m_seq) {
                    self.dismissed.insert(usb_id.clone());
                    self.dismissed_seq.insert(usb_id.clone(), m_seq);
                    self.restored_seq.remove(&usb_id);
                    self.note_dismissed_name(&mirroring_id);
                    self.note_dismissed_name(&usb_id);
                    self.detach(&usb_id, true);
                    self.requests.retain(|r| r.phone_id != usb_id);
                }
            } else if u_dismissed && !m_dismissed {
                let u_seq = self.dismissed_seq.get(&usb_id).copied().unwrap_or(0);
                let m_restored = m_name
                    .as_deref()
                    .and_then(|name| self.restored_mirroring_seq.get(name).copied());
                if m_restored.is_none_or(|r| r <= u_seq) {
                    self.dismissed.insert(mirroring_id.clone());
                    self.dismissed_seq.insert(mirroring_id.clone(), u_seq);
                    if let Some(name) = m_name {
                        self.restored_mirroring_seq.remove(&name);
                    }
                    self.note_dismissed_name(&mirroring_id);
                    self.note_dismissed_name(&usb_id);
                    self.detach(&mirroring_id, true);
                    self.requests.retain(|r| r.phone_id != mirroring_id);
                }
            }
        }
    }

    pub fn get(&self, id: &str) -> Option<&PhoneSession> {
        self.devices.get(id)
    }

    /// The display handle of `phone_id`, assigned on first use.
    pub fn handle(&mut self, phone_id: &str) -> u32 {
        if let Some(handle) = self.handles.get(phone_id) {
            return *handle;
        }
        #[expect(
            clippy::cast_possible_truncation,
            reason = "one app run sees far fewer than u32::MAX phones"
        )]
        let handle = PHONE_HANDLE_BASE + (self.handles.len() as u32 % PHONE_HANDLE_SPAN);
        self.handles.insert(phone_id.to_string(), handle);
        handle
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

    /// All discovered phones sorted by live/available/name/id, including
    /// dismissed ones.
    fn ordered_all(&self) -> Vec<&PhoneSession> {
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

    /// Ordered active (non-dismissed) phones for Peek and agent listings: live
    /// agent-owned phones first, then available idle phones, then unavailable
    /// ones, sorted by name/id.
    pub fn ordered(&self) -> Vec<&PhoneSession> {
        self.ordered_all()
            .into_iter()
            .filter(|p| !self.dismissed.contains(&p.info.id))
            .collect()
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
        let ordered = self.ordered_all();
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
