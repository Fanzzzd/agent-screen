//! The [`PhoneStreams`] registry: which surfaces want which phone, the latest
//! frame per phone, and one supervisor per wanted phone.

use super::entry::PhoneEntry;
use super::{PhoneFrame, PhoneSurface, supervisor, tiers};
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{Context, EventEmitter};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::collections::HashMap;

pub(crate) struct PhoneStreams {
    entries: HashMap<PhoneId, PhoneEntry>,
    wake_tx: Option<mpsc::UnboundedSender<PhoneId>>,
    /// Monotonic supervisor identity across entry removals and recreations.
    next_generation: u64,
}

impl EventEmitter<PhoneFrame> for PhoneStreams {}

impl PhoneStreams {
    pub(crate) fn new() -> Self {
        Self {
            entries: HashMap::new(),
            wake_tx: None,
            next_generation: 1,
        }
    }

    pub(super) fn entry(&self, id: &str) -> Option<&PhoneEntry> {
        self.entries.get(id)
    }

    pub(super) fn entry_mut(&mut self, id: &str) -> Option<&mut PhoneEntry> {
        self.entries.get_mut(id)
    }

    fn ensure_wake_pump(&mut self, cx: &mut Context<Self>) -> mpsc::UnboundedSender<PhoneId> {
        if let Some(tx) = &self.wake_tx {
            return tx.clone();
        }
        let (tx, mut rx) = mpsc::unbounded::<PhoneId>();
        self.wake_tx = Some(tx.clone());
        cx.spawn(async move |this, cx| {
            while let Some(id) = rx.next().await {
                let pumped = this.update(cx, |streams, cx| {
                    if let Some(entry) = streams.entries.get(&id) {
                        entry.latest.wake_handled();
                    }
                    cx.emit(PhoneFrame(id));
                });
                if pumped.is_err() {
                    break;
                }
            }
        })
        .detach();
        tx
    }

    /// Whether Peek, the Viewer or the Help Card shows phone `id`.
    pub(crate) fn wanted(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| !e.wants.is_empty())
    }

    pub(crate) fn frame(&self, id: &str) -> Option<CFRetained<CVPixelBuffer>> {
        self.entries.get(id).and_then(|e| e.latest.get())
    }

    /// Each phone stream for `debugPhones`: backward-compatible `transport`,
    /// canonical `tier`, liveness, frames received and subscribers.
    pub(crate) fn debug(&self) -> serde_json::Value {
        let map: serde_json::Map<String, serde_json::Value> = self
            .entries
            .iter()
            .map(|(id, e)| {
                let tier = e.active_tier;
                let transport = match tier {
                    Some(name) => tiers::transport_label(name),
                    None if e.signal_tx.is_some() && e.unavailable => "unavailable",
                    None => "none",
                };
                let value = serde_json::json!({
                    "transport": transport,
                    "tier": tier,
                    "live": e.active_live,
                    "frames": e.latest.count(),
                    "wants": e.wants,
                });
                (id.clone(), value)
            })
            .collect();
        serde_json::Value::Object(map)
    }

    pub(crate) fn subscribe(&mut self, info: PhoneInfo, who: PhoneSurface, cx: &mut Context<Self>) {
        let tx = self.ensure_wake_pump(cx);
        let id = info.id.clone();
        let next_gen = &mut self.next_generation;
        let entry = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry::new(info.clone()));
        let prev_mode = entry.surface_mode();
        let changed = entry.info.available != info.available || entry.info.route != info.route;
        entry.info = info;
        entry.wants.insert(who);
        if entry.signal_tx.is_some() {
            if prev_mode != entry.surface_mode() || changed {
                entry.wake_supervisor();
            }
        } else if let Some((generation, sig_rx)) = entry.restart(next_gen) {
            supervisor::spawn(id, generation, tx, sig_rx, cx);
        }
    }

    pub(crate) fn stop_subscriber(&mut self, who: PhoneSurface) {
        self.keep_subscriber(who, &[]);
    }

    /// Unsubscribe `who` from every phone but `keep`, leaving kept streams
    /// running (for example Peek swapping which entry of one iPhone it shows).
    pub(crate) fn keep_subscriber(&mut self, who: PhoneSurface, keep: &[PhoneId]) {
        let next_gen = &mut self.next_generation;
        for (id, entry) in &mut self.entries {
            if keep.contains(id) || !entry.wants.contains(&who) {
                continue;
            }
            let prev_mode = entry.surface_mode();
            entry.wants.remove(&who);
            if entry.wants.is_empty() {
                entry.stop_state(next_gen);
            } else if prev_mode != entry.surface_mode() {
                entry.wake_supervisor();
            }
        }
    }

    /// Apply a fresh discovery `PhoneInfo` to an existing stream entry.
    /// Returns `true` when the phone transitioned `available: true -> false`
    /// and its cached frame was cleared (so callers emit [`PhoneFrame`]).
    fn apply_info_update(&mut self, info: &PhoneInfo) -> bool {
        let Some(entry) = self.entries.get_mut(&info.id) else {
            return false;
        };
        let prev_avail = entry.info.available;
        let route_changed = entry.info.route != info.route;
        entry.info.clone_from(info);
        if !prev_avail && info.available {
            entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
            entry.wake_supervisor();
        } else if route_changed {
            entry.wake_supervisor();
        }
        if prev_avail && !info.available {
            entry.latest.clear();
            entry.clear_status();
            entry.wake_supervisor();
            return true;
        }
        false
    }

    /// Apply a fresh discovery view of `info` to an existing stream entry.
    pub(crate) fn update_info(&mut self, info: &PhoneInfo, cx: &mut Context<Self>) {
        if self.apply_info_update(info) {
            cx.emit(PhoneFrame(info.id.clone()));
            cx.notify();
        }
    }

    /// Tear down any active transport and bump generation + `recovery_seq` for
    /// `id` while preserving all existing subscribers (`wants`).
    fn prepare_retry(&mut self, id: &str) -> Option<(u64, mpsc::UnboundedReceiver<()>)> {
        let entry = self.entries.get_mut(id)?;
        entry.latest.bump_epoch();
        entry.clear_status();
        entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
        entry.restart(&mut self.next_generation)
    }

    /// Restart streaming for `id` with cleared retry backoff without dropping
    /// active subscribers (`"viewer"`, `"peek"`, `"card"`).
    pub(crate) fn retry(&mut self, id: &PhoneId, cx: &mut Context<Self>) {
        if let Some((generation, sig_rx)) = self.prepare_retry(id) {
            let tx = self.ensure_wake_pump(cx);
            supervisor::spawn(id.clone(), generation, tx, sig_rx, cx);
        }
    }

    pub(crate) fn drop_phone(&mut self, id: &str) {
        if let Some(entry) = self.entries.remove(id) {
            entry.latest.bump_epoch();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::phone::PhoneRoute;

    fn sample_info(id: &str, route: PhoneRoute, available: bool) -> PhoneInfo {
        let platform = route
            .platform()
            .unwrap_or_else(|| PhoneRoute::Adb.platform().unwrap());
        PhoneInfo {
            id: id.to_string(),
            platform,
            route,
            name: "iPhone".to_string(),
            serial: "udid-1".to_string(),
            os_version: None,
            screen_size: (390, 844),
            available,
            status_note: None,
            is_physical: true,
        }
    }

    #[test]
    fn a_stream_belongs_to_its_remaining_surfaces_until_the_last_one_closes() {
        let mut streams = PhoneStreams::new();
        let id = "ios-usb:shared";
        let mut entry = PhoneEntry::new(sample_info(id, PhoneRoute::IosCoreDevice, true));
        entry
            .wants
            .extend([PhoneSurface::Card, PhoneSurface::Viewer, PhoneSurface::Peek]);
        let (generation, _rx) = entry.restart(&mut streams.next_generation).unwrap();
        streams.entries.insert(id.into(), entry);
        assert_eq!(
            streams.debug()[id]["wants"],
            serde_json::json!(["viewer", "peek", "card"])
        );

        streams.stop_subscriber(PhoneSurface::Viewer);
        streams.stop_subscriber(PhoneSurface::Peek);
        assert!(streams.wanted(id));
        let entry = &streams.entries[id];
        assert_eq!(entry.surface_mode(), tiers::SurfaceMode::Peek);
        assert!(entry.snapshot(generation).is_some());

        streams.stop_subscriber(PhoneSurface::Card);
        assert!(!streams.wanted(id));
        let entry = &streams.entries[id];
        assert!(entry.snapshot(generation).is_none());
        assert!(entry.signal_tx.is_none());
    }

    #[test]
    fn retry_preserves_wants_and_debug_exposes_both_transport_and_tier() {
        let mut streams = PhoneStreams::new();
        let id = "ios-usb:udid-1".to_string();
        let mut entry = PhoneEntry::new(sample_info(&id, PhoneRoute::IosCoreDevice, true));
        entry.wants.insert(PhoneSurface::Viewer);
        entry.wants.insert(PhoneSurface::Peek);
        entry.wants.insert(PhoneSurface::Card);
        entry.active_tier = Some("cd-hevc");
        entry.active_live = true;
        let (_generation, _rx) = entry.restart(&mut streams.next_generation).unwrap();
        streams.entries.insert(id.clone(), entry);

        let dbg = streams.debug();
        assert_eq!(dbg[&id]["transport"], "cd-hevc");
        assert_eq!(dbg[&id]["tier"], "cd-hevc");
        assert_eq!(dbg[&id]["live"], true);

        let (new_gen, _rx) = streams
            .prepare_retry(&id)
            .expect("active wants should schedule new supervisor");
        assert_eq!(new_gen, 2);
        let entry = &streams.entries[&id];
        assert_eq!(entry.generation, 2);
        assert_eq!(entry.recovery_seq, 1);
        assert!(entry.active_tier.is_none());
        assert!(!entry.active_live);
        assert!(entry.signal_tx.is_some());
        assert!(entry.wants.contains(&PhoneSurface::Viewer));
        assert!(entry.wants.contains(&PhoneSurface::Peek));
        assert!(entry.wants.contains(&PhoneSurface::Card));

        // Transition available: true -> false clears latest + bumps epoch.
        let epoch_before = entry.latest.epoch();
        assert!(streams.apply_info_update(&sample_info(&id, PhoneRoute::IosCoreDevice, false)));
        let entry = &streams.entries[&id];
        assert!(entry.latest.epoch() > epoch_before);
        let seq_before_recovery = entry.recovery_seq;

        // Transition available: false -> true bumps recovery_seq.
        assert!(!streams.apply_info_update(&sample_info(&id, PhoneRoute::IosCoreDevice, true)));
        let entry = &streams.entries[&id];
        assert_eq!(entry.recovery_seq, seq_before_recovery + 1);

        // Empty wants: prepare_retry bumps generation without starting a supervisor.
        streams.entries.get_mut(&id).unwrap().wants.clear();
        assert!(streams.prepare_retry(&id).is_none());
        let entry = &streams.entries[&id];
        assert_eq!(entry.generation, 3);
        assert!(entry.signal_tx.is_none());
    }
}
