//! The [`PhoneStreams`] registry: which surfaces want which phone, the latest
//! frame per phone, and one supervisor per wanted phone.

use super::entry::{PhoneEntry, alloc_generation};
use super::slot::{FrameSink, LatestPhoneFrame, SendPixelBuffer};
use super::{PhoneFrame, PhoneStreamNotice, supervisor, tiers};
use crate::phone::frame;
use agent_screen_model::phone::{PhoneId, PhoneInfo};
use core_video::pixel_buffer::CVPixelBuffer;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{Context, EventEmitter};
use std::collections::HashMap;
use std::sync::Arc;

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

    pub(crate) fn frame(&self, id: &str) -> Option<CVPixelBuffer> {
        self.entries.get(id).and_then(|e| e.latest.get())
    }

    /// Active capture degradation or unavailability notice for `id`.
    pub(crate) fn stream_notice(&self, id: &str) -> Option<&PhoneStreamNotice> {
        self.entries.get(id).and_then(|e| e.notice.as_ref())
    }

    /// True while a real-time push stream (`cd-hevc`, `cmio`, `wda-mjpeg`,
    /// `scrcpy`, or `sc-window`) is actively delivering frames for `id`, so
    /// Viewer actions don't need to block on a synchronous PNG roundtrip.
    pub(crate) fn has_live_stream(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(|e| e.active_live)
    }

    /// Each phone stream for `debugPhones`: backward-compatible `transport`,
    /// canonical `tier`, liveness, frames received, subscribers, and notice.
    pub(crate) fn debug(&self) -> serde_json::Value {
        let map: serde_json::Map<String, serde_json::Value> = self
            .entries
            .iter()
            .map(|(id, e)| {
                let tier = e.active_tier;
                let transport = match tier {
                    Some(name) => tiers::transport_label(name),
                    None if e.running && e.unavailable => "unavailable",
                    None => "none",
                };
                let value = serde_json::json!({
                    "transport": transport,
                    "tier": tier,
                    "live": e.active_live,
                    "frames": e.latest.count(),
                    "wants": e.wants.keys().copied().collect::<Vec<_>>(),
                    "notice": e.notice.as_ref().map(PhoneStreamNotice::code),
                });
                (id.clone(), value)
            })
            .collect();
        serde_json::Value::Object(map)
    }

    /// The latest-frame slot for `id`, creating an unwatched entry if needed.
    fn latest_for(&mut self, id: &PhoneId) -> Arc<LatestPhoneFrame> {
        self.entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry::new(None))
            .latest
            .clone()
    }

    /// Store an already-decoded pixel buffer into the live UI frame cache
    /// synchronously on the main thread.
    pub(crate) fn push_pixel_buffer(
        &mut self,
        id: &str,
        pb: SendPixelBuffer,
        cx: &mut Context<Self>,
    ) {
        let id: PhoneId = id.to_owned();
        let tx = self.ensure_wake_pump(cx);
        let latest = self.latest_for(&id);
        if latest.store(pb, latest.epoch())
            && let Err(err) = latest.wake(&tx, &id)
        {
            tracing::warn!(
                "phone stream {id}: wake channel send failed in push_pixel_buffer: {err}"
            );
        }
    }

    /// Push a freshly captured PNG (e.g. from an agent tool call) into the
    /// live UI frame cache immediately, off the main thread.
    pub(crate) fn push_png(&mut self, id: PhoneId, png: Vec<u8>, cx: &mut Context<Self>) {
        let tx = self.ensure_wake_pump(cx);
        let latest = self.latest_for(&id);
        let sink = FrameSink::new(latest.clone(), latest.epoch(), tx, id);

        cx.background_executor()
            .spawn(async move {
                match frame::decode_to_pixel_buffer(&png, Some(1080)) {
                    Ok((pb, _, _)) => {
                        sink.publish(pb);
                    }
                    Err(err) => {
                        tracing::warn!(
                            "phone stream {}: failed to decode pushed PNG: {err}",
                            sink.phone_id()
                        );
                    }
                }
            })
            .detach();
    }

    /// Subscribe or unsubscribe `who` for live streaming of `info`.
    /// `interval_ms == 0` unsubscribes `who`.
    pub(crate) fn want(
        &mut self,
        info: PhoneInfo,
        who: &'static str,
        interval_ms: u64,
        cx: &mut Context<Self>,
    ) {
        let tx = self.ensure_wake_pump(cx);
        let id = info.id.clone();
        let next_gen = &mut self.next_generation;
        let entry = self
            .entries
            .entry(id.clone())
            .or_insert_with(|| PhoneEntry::new(Some(info.clone())));
        let prev_mode = entry.surface_mode();
        let prev = entry.info.as_ref().map(|i| (i.route, i.available));
        entry.info = Some(info);
        if interval_ms > 0 {
            entry.wants.insert(who, interval_ms);
        } else {
            entry.wants.remove(who);
        }
        if entry.wants.is_empty() {
            entry.stop_state(next_gen);
            return;
        }
        let next = entry.info.as_ref().map(|i| (i.route, i.available));
        if entry.running && (prev_mode != entry.surface_mode() || prev != next) {
            entry.wake_supervisor();
        }
        if !entry.running {
            entry.running = true;
            let generation = alloc_generation(next_gen);
            entry.generation = generation;
            let (sig_tx, sig_rx) = mpsc::unbounded();
            entry.signal_tx = Some(sig_tx);
            supervisor::spawn(id, generation, tx, sig_rx, cx);
        }
    }

    pub(crate) fn stop_subscriber(&mut self, who: &'static str) {
        self.keep_subscriber(who, &[]);
    }

    /// Unsubscribe `who` from every phone but `keep`, leaving kept streams
    /// running (for example Peek swapping which entry of one iPhone it shows).
    pub(crate) fn keep_subscriber(&mut self, who: &'static str, keep: &[PhoneId]) {
        let next_gen = &mut self.next_generation;
        for (id, entry) in &mut self.entries {
            if keep.contains(id) || !entry.wants.contains_key(who) {
                continue;
            }
            let prev_mode = entry.surface_mode();
            entry.wants.remove(who);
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
        let prev_avail = entry.info.as_ref().is_some_and(|i| i.available);
        let prev_route = entry.info.as_ref().map(|i| i.route);
        let route_changed = prev_route.is_some_and(|r| r != info.route);
        entry.info = Some(info.clone());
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
        entry.signal_tx = None;
        entry.recovery_seq = entry.recovery_seq.wrapping_add(1);
        let generation = alloc_generation(&mut self.next_generation);
        entry.generation = generation;
        if entry.wants.is_empty() {
            entry.running = false;
            None
        } else {
            entry.running = true;
            let (sig_tx, sig_rx) = mpsc::unbounded();
            entry.signal_tx = Some(sig_tx);
            Some((generation, sig_rx))
        }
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
        if let Some(mut entry) = self.entries.remove(id) {
            entry.latest.bump_epoch();
            entry.generation = entry.generation.wrapping_add(1);
            entry.signal_tx = None;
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
    fn retry_preserves_wants_and_debug_exposes_both_transport_and_tier() {
        let mut streams = PhoneStreams::new();
        let id = "ios-usb:udid-1".to_string();
        let mut entry = PhoneEntry::new(Some(sample_info(&id, PhoneRoute::IosWda, true)));
        entry.wants.insert("viewer", 90);
        entry.wants.insert("peek", 1200);
        entry.wants.insert("card", 250);
        entry.active_tier = Some("wda-mjpeg");
        entry.active_live = true;
        entry.notice = Some(PhoneStreamNotice::CameraPermissionDenied);
        entry.running = true;
        entry.generation = 1;
        streams.entries.insert(id.clone(), entry);
        streams.next_generation = 2;

        let dbg = streams.debug();
        assert_eq!(dbg[&id]["transport"], "mjpeg");
        assert_eq!(dbg[&id]["tier"], "wda-mjpeg");
        assert_eq!(dbg[&id]["live"], true);
        assert_eq!(dbg[&id]["notice"], "camera_denied");
        assert!(streams.has_live_stream(&id));

        let (new_gen, _rx) = streams
            .prepare_retry(&id)
            .expect("active wants should schedule new supervisor");
        assert_eq!(new_gen, 2);
        let entry = &streams.entries[&id];
        assert_eq!(entry.generation, 2);
        assert_eq!(entry.recovery_seq, 1);
        assert!(entry.notice.is_none());
        assert!(entry.active_tier.is_none());
        assert!(!entry.active_live);
        assert!(entry.running);
        assert_eq!(entry.wants.get("viewer"), Some(&90));
        assert_eq!(entry.wants.get("peek"), Some(&1200));
        assert_eq!(entry.wants.get("card"), Some(&250));

        // Transition available: true -> false clears latest + bumps epoch.
        let epoch_before = entry.latest.epoch();
        assert!(streams.apply_info_update(&sample_info(&id, PhoneRoute::IosWda, false)));
        let entry = &streams.entries[&id];
        assert!(entry.latest.epoch() > epoch_before);
        let seq_before_recovery = entry.recovery_seq;

        // Transition available: false -> true bumps recovery_seq.
        assert!(!streams.apply_info_update(&sample_info(&id, PhoneRoute::IosWda, true)));
        let entry = &streams.entries[&id];
        assert_eq!(entry.recovery_seq, seq_before_recovery + 1);

        // Empty wants: prepare_retry bumps generation without starting a supervisor.
        streams.entries.get_mut(&id).unwrap().wants.clear();
        assert!(streams.prepare_retry(&id).is_none());
        let entry = &streams.entries[&id];
        assert_eq!(entry.generation, 3);
        assert!(!entry.running);
    }
}
