//! Phones the user removed from Peek and Agent Screen, and how dismissal and
//! restore follow one iPhone across its iPhone Mirroring and USB entries.

use crate::phone::PhoneId;
use crate::phone::PhoneInfo;
use crate::phone::PhonePlatform;
use crate::phone::PhoneSession;
use crate::phone::Phones;
use crate::phone::hidden_duplicates;
#[cfg(not(test))]
use crate::prelude::*;
use alloc::collections::BTreeSet;

impl Phones {
    /// Load persisted dismissed phone IDs (e.g. from the `dismissed-phones` record).
    pub fn load_dismissed(&mut self, ids: impl IntoIterator<Item = PhoneId>) {
        self.dismissed = ids.into_iter().filter(|id| !id.is_empty()).collect();
        self.dismissed_mirroring_names
            .retain(|id, _| self.dismissed.contains(id));
        self.dismissed_usb_names
            .retain(|id, _| self.dismissed.contains(id));
        self.dismissed_seq
            .retain(|id, _| self.dismissed.contains(id));
        self.restored_seq
            .retain(|id, _| !self.dismissed.contains(id));
        self.legacy_dismissed
            .retain(|id| self.dismissed.contains(id));
    }

    /// Load persisted dismissal state (both IDs and device-name pairing maps)
    /// from JSON, accepting either the current object schema or a legacy array.
    pub fn load_dismissed_json(&mut self, text: &str) {
        self.dismissed.clear();
        self.dismissed_mirroring_names.clear();
        self.dismissed_usb_names.clear();
        self.dismiss_seq = 0;
        self.dismissed_seq.clear();
        self.restored_seq.clear();
        self.restored_mirroring_seq.clear();
        self.legacy_dismissed.clear();
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        if let Some(arr) = value.as_array() {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty()) {
                    self.dismissed.insert(id.to_string());
                    self.legacy_dismissed.insert(id.to_string());
                }
            }
            return;
        }
        let Some(obj) = value.as_object() else {
            return;
        };
        if let Some(arr) = obj.get("ids").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty()) {
                    self.dismissed.insert(id.to_string());
                }
            }
        }
        if let Some(map) = obj
            .get("mirroringNames")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    self.dismissed_mirroring_names
                        .insert(k.clone(), name.to_lowercase());
                }
            }
        }
        if let Some(map) = obj.get("usbNames").and_then(serde_json::Value::as_object) {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(name) = v.as_str().map(str::trim).filter(|s| !s.is_empty())
                {
                    self.dismissed_usb_names
                        .insert(k.clone(), name.to_lowercase());
                }
            }
        }
        let mut max_seq = obj
            .get("seq")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(0);
        if let Some(map) = obj
            .get("dismissedSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if self.dismissed.contains(k)
                    && let Some(seq) = v.as_u64()
                {
                    self.dismissed_seq.insert(k.clone(), seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(map) = obj
            .get("restoredSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                if !k.is_empty()
                    && !self.dismissed.contains(k)
                    && let Some(seq) = v.as_u64()
                {
                    self.restored_seq.insert(k.clone(), seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(map) = obj
            .get("restoredMirroringSeq")
            .and_then(serde_json::Value::as_object)
        {
            for (k, v) in map {
                let name = k.trim().to_lowercase();
                if !name.is_empty()
                    && let Some(seq) = v.as_u64()
                {
                    self.restored_mirroring_seq.insert(name, seq);
                    max_seq = max_seq.max(seq);
                }
            }
        }
        if let Some(arr) = obj.get("legacyIds").and_then(serde_json::Value::as_array) {
            for item in arr {
                if let Some(id) = item.as_str().filter(|s| !s.is_empty())
                    && self.dismissed.contains(id)
                {
                    self.legacy_dismissed.insert(id.to_string());
                }
            }
        }
        self.dismiss_seq = max_seq;
    }

    /// Serialize dismissed phone IDs and device-name pairing metadata to JSON.
    pub fn dismissed_to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "ids": self.dismissed.iter().collect::<Vec<_>>(),
            "mirroringNames": self.dismissed_mirroring_names,
            "usbNames": self.dismissed_usb_names,
            "seq": self.dismiss_seq,
            "dismissedSeq": self.dismissed_seq,
            "restoredSeq": self.restored_seq,
            "restoredMirroringSeq": self.restored_mirroring_seq,
            "legacyIds": self.legacy_dismissed.iter().collect::<Vec<_>>(),
        })
    }

    /// Parse persisted dismissed phone IDs from JSON (array or object schema),
    /// ignoring malformed input.
    pub fn dismissed_from_json(text: &str) -> BTreeSet<PhoneId> {
        let mut phones = Self::default();
        phones.load_dismissed_json(text);
        phones.dismissed
    }

    pub(super) fn mirroring_device_name(info: &PhoneInfo) -> Option<String> {
        if info.platform != PhonePlatform::IphoneMirroring || !info.available {
            return None;
        }
        let raw = info.name.trim();
        if raw.is_empty() || raw.eq_ignore_ascii_case("iPhone Mirroring") {
            return None;
        }
        let inner = if let Some(rest) = raw
            .strip_prefix("iPhone Mirroring (")
            .and_then(|rest| rest.strip_suffix(')'))
        {
            rest.trim()
        } else {
            raw
        };
        (!inner.is_empty()).then(|| inner.to_lowercase())
    }

    fn usb_iphone_name(info: &PhoneInfo) -> Option<String> {
        if info.platform != PhonePlatform::IosUsb
            || info
                .os_version
                .as_deref()
                .is_some_and(|v| v.starts_with("iPadOS"))
        {
            return None;
        }
        let trimmed = info.name.trim();
        (!trimmed.is_empty()).then(|| trimmed.to_lowercase())
    }

    pub(super) fn note_dismissed_name(&mut self, id: &str) {
        let Some(info) = self.devices.get(id).map(|p| &p.info) else {
            return;
        };
        if let Some(name) = Self::mirroring_device_name(info) {
            self.dismissed_mirroring_names.insert(id.to_string(), name);
        } else if let Some(name) = Self::usb_iphone_name(info) {
            self.dismissed_usb_names.insert(id.to_string(), name);
        }
    }

    pub(super) fn note_dismissed_name_if_missing(&mut self, id: &str) -> bool {
        let Some(info) = self.devices.get(id).map(|p| &p.info) else {
            return false;
        };
        if let Some(name) = Self::mirroring_device_name(info) {
            self.dismissed_mirroring_names
                .entry(id.to_string())
                .or_insert(name);
            true
        } else if let Some(name) = Self::usb_iphone_name(info) {
            self.dismissed_usb_names
                .entry(id.to_string())
                .or_insert(name);
            true
        } else {
            false
        }
    }

    fn record_restored_seq(&mut self, pid: &str, seq: u64, mirroring_name: Option<String>) {
        let is_mirroring = mirroring_name.is_some()
            || self
                .devices
                .get(pid)
                .is_some_and(|p| p.info.platform == PhonePlatform::IphoneMirroring)
            || self.dismissed_mirroring_names.contains_key(pid);
        if is_mirroring {
            // Prefer an explicit pairing name (e.g. restoring USB A clears
            // Mirroring's saved A dismissal without recording a restore for B
            // if Mirroring currently displays B), then the dismissed name, then
            // the live Mirroring name.
            let name = mirroring_name
                .or_else(|| self.dismissed_mirroring_names.get(pid).cloned())
                .or_else(|| {
                    self.devices
                        .get(pid)
                        .and_then(|p| Self::mirroring_device_name(&p.info))
                });
            if let Some(name) = name {
                self.restored_mirroring_seq.insert(name, seq);
            }
        } else {
            self.restored_seq.insert(pid.to_string(), seq);
        }
    }

    /// Active `(mirroring_id, usb_id)` pair ONLY when Mirroring is currently
    /// available AND carries an explicit non-placeholder device name that
    /// uniquely matches one connected USB iPhone (excluding iPads).
    pub(super) fn active_named_mirroring_usb_pair(&self) -> Option<(PhoneId, PhoneId)> {
        let ordered = self.ordered_all();
        let mirroring = ordered
            .iter()
            .copied()
            .find(|p| p.info.platform == PhonePlatform::IphoneMirroring && p.info.available)?;
        let device_name = Self::mirroring_device_name(&mirroring.info)?;
        let mut matches = ordered
            .iter()
            .copied()
            .filter(|p| Self::usb_iphone_name(&p.info).as_deref() == Some(device_name.as_str()));
        let usb = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        Some((mirroring.info.id.clone(), usb.info.id.clone()))
    }

    /// The mirrored/USB twin that shares dismissal state with `phone_id`.
    fn paired_dismiss_twin(&self, phone_id: &str) -> Option<PhoneId> {
        let (mirroring_id, usb_id) = self.active_named_mirroring_usb_pair()?;
        if mirroring_id == phone_id {
            Some(usb_id)
        } else if usb_id == phone_id {
            Some(mirroring_id)
        } else {
            None
        }
    }

    pub fn is_dismissed(&self, id: &str) -> bool {
        self.dismissed.contains(id)
    }

    /// Remove `id` (and its active named mirrored/USB twin for the same physical
    /// phone, if present) from Peek and agent discovery until the user adds it
    /// back. Detaches any live agent session and drops pending access requests
    /// for affected entries. Returns every affected `PhoneId`.
    pub fn dismiss(&mut self, id: &str) -> Vec<PhoneId> {
        let mut affected = vec![id.to_string()];
        if let Some(twin) = self.paired_dismiss_twin(id)
            && !affected.contains(&twin)
        {
            affected.push(twin);
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        for pid in &affected {
            self.dismissed.insert(pid.clone());
            self.legacy_dismissed.remove(pid);
            self.dismissed_seq.insert(pid.clone(), seq);
            self.restored_seq.remove(pid);
            if let Some(name) = self
                .devices
                .get(pid)
                .and_then(|p| Self::mirroring_device_name(&p.info))
            {
                self.restored_mirroring_seq.remove(&name);
            }
            self.note_dismissed_name(pid);
            self.miss_counts.remove(pid);
            self.detach(pid, true);
            self.requests.retain(|r| r.phone_id != *pid);
        }
        affected
    }

    /// Restore a previously removed phone (and its active or saved-name
    /// mirrored/USB counterpart, if uniquely matched) so it shows in Peek and
    /// is available to agents again without being re-hidden when the other
    /// transport reconnects.
    pub fn restore(&mut self, id: &str) -> bool {
        let direct_mirroring_name = self
            .devices
            .get(id)
            .and_then(|p| Self::mirroring_device_name(&p.info));
        let mut to_restore: Vec<(PhoneId, Option<String>)> =
            vec![(id.to_string(), direct_mirroring_name)];
        let has_id = |list: &[(PhoneId, Option<String>)], target: &str| {
            list.iter().any(|(pid, _)| pid == target)
        };
        if let Some(twin) = self.paired_dismiss_twin(id)
            && !has_id(&to_restore, &twin)
        {
            let twin_name = self
                .devices
                .get(&twin)
                .and_then(|p| Self::mirroring_device_name(&p.info));
            to_restore.push((twin, twin_name));
        }
        if let Some(info) = self.devices.get(id).map(|p| &p.info) {
            if let Some(name) = Self::usb_iphone_name(info) {
                let unique_connected_usb = self
                    .devices
                    .values()
                    .filter(|p| Self::usb_iphone_name(&p.info).as_deref() == Some(name.as_str()))
                    .count()
                    == 1;
                let other_dismissed_usb_same_name = self
                    .dismissed_usb_names
                    .iter()
                    .any(|(u_id, u_name)| u_id != id && u_name == &name);
                if unique_connected_usb && !other_dismissed_usb_same_name {
                    for (m_id, m_name) in &self.dismissed_mirroring_names {
                        if m_name == &name && !has_id(&to_restore, m_id) {
                            to_restore.push((m_id.clone(), Some(name.clone())));
                        }
                    }
                }
            } else if let Some(name) = Self::mirroring_device_name(info) {
                let matching_usb: Vec<PhoneId> = self
                    .dismissed_usb_names
                    .iter()
                    .filter(|(_, u_name)| *u_name == &name)
                    .map(|(u_id, _)| u_id.clone())
                    .collect();
                if matching_usb.len() == 1 {
                    let candidate = &matching_usb[0];
                    let other_connected_usb_same_name = self.devices.values().any(|p| {
                        &p.info.id != candidate
                            && Self::usb_iphone_name(&p.info).as_deref() == Some(name.as_str())
                    });
                    if !other_connected_usb_same_name && !has_id(&to_restore, candidate) {
                        to_restore.push((candidate.clone(), None));
                    }
                }
            }
        }
        let next_seq = self.dismiss_seq.saturating_add(1);
        let mut restored = false;
        for (pid, mirroring_name) in to_restore {
            if self.dismissed.remove(&pid) {
                restored = true;
                self.record_restored_seq(&pid, next_seq, mirroring_name);
            }
            self.legacy_dismissed.remove(&pid);
            self.dismissed_mirroring_names.remove(&pid);
            self.dismissed_usb_names.remove(&pid);
            self.dismissed_seq.remove(&pid);
        }
        if restored {
            self.dismiss_seq = next_seq;
        }
        restored
    }

    /// Restore only removed phone IDs that are currently offline (not in
    /// `self.devices`), keeping connected devices that the user chose to hide.
    /// Returns the number of restored offline IDs.
    pub fn restore_offline(&mut self) -> usize {
        let offline: Vec<PhoneId> = self
            .dismissed
            .iter()
            .filter(|id| !self.devices.contains_key(*id))
            .cloned()
            .collect();
        if offline.is_empty() {
            return 0;
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        for id in &offline {
            self.dismissed.remove(id);
            self.legacy_dismissed.remove(id);
            self.record_restored_seq(id, seq, None);
            self.dismissed_mirroring_names.remove(id);
            self.dismissed_usb_names.remove(id);
            self.dismissed_seq.remove(id);
        }
        offline.len()
    }

    /// Restore every removed phone ID. Returns the number restored.
    pub fn restore_all(&mut self) -> usize {
        let all: Vec<PhoneId> = self.dismissed.iter().cloned().collect();
        if all.is_empty() {
            return 0;
        }
        self.dismiss_seq = self.dismiss_seq.saturating_add(1);
        let seq = self.dismiss_seq;
        self.dismissed.clear();
        self.legacy_dismissed.clear();
        for id in &all {
            self.record_restored_seq(id, seq, None);
        }
        self.dismissed_mirroring_names.clear();
        self.dismissed_usb_names.clear();
        self.dismissed_seq.clear();
        all.len()
    }

    /// Currently discovered phones the user previously removed, deduplicated
    /// only when both transports form an active uniquely named Mirroring+USB
    /// pair (so restoring that single row restores both together).
    pub fn dismissed_shown(&self) -> Vec<&PhoneSession> {
        let all = self.ordered_all();
        let hidden = match self.active_named_mirroring_usb_pair() {
            Some((m_id, u_id))
                if self.dismissed.contains(&m_id) && self.dismissed.contains(&u_id) =>
            {
                hidden_duplicates(&all)
            }
            _ => BTreeSet::new(),
        };
        all.into_iter()
            .filter(|p| self.dismissed.contains(&p.info.id) && !hidden.contains(&p.info.id))
            .collect()
    }

    /// Number of dismissed phone IDs that are not currently connected (offline),
    /// so Add Device can offer a way to clear stale removals.
    pub fn dismissed_offline_count(&self) -> usize {
        self.dismissed
            .iter()
            .filter(|id| !self.devices.contains_key(*id))
            .count()
    }
}

#[cfg(test)]
mod tests;
