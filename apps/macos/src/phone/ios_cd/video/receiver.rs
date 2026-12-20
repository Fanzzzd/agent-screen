//! The video receive loop: RTP/HEVC depacketizing, VideoToolbox decoding,
//! and the RTCP feedback the phone needs to keep sending (frame acks, RCTL
//! every 50 ms, liveness every second, keyframe requests after errors).

use super::decoder::CdVideoDecoder;
use super::stats::VideoStats;
use super::{FrameCallback, OUR_VIDEO_SSRC, RTCP_CNAME};
use idevice::services::core_device::display_stream::{
    HevcDepacketizer, ReportBlock, RtpPacket, SenderReport, build_frame_ack,
    build_keyframe_request, build_liveness, build_rctl, is_rtcp,
};
use idevice::tcp::handle::UdpSocketHandle;
use objc2_core_video::{CVPixelBufferGetHeight, CVPixelBufferGetWidth};
use parking_lot::Mutex;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const RCTL_INTERVAL: Duration = Duration::from_millis(50);
pub(super) const LIVENESS_INTERVAL: Duration = Duration::from_secs(1);
const KEYFRAME_MIN_INTERVAL: Duration = Duration::from_secs(1);

/// The receive loop's shared parts, set up by [`super::CdVideoStream::start`].
pub(super) struct ReceiverParts {
    pub udid: String,
    pub udp: Arc<UdpSocketHandle>,
    pub stop: Arc<AtomicBool>,
    pub stats: Arc<VideoStats>,
    pub frame_cb: Arc<Mutex<Option<FrameCallback>>>,
    pub decoder: CdVideoDecoder,
    pub started_at: Instant,
}

/// RTP sequence tracking for receiver reports.
#[derive(Default)]
struct SeqTrack {
    base: Option<u16>,
    highest: u16,
    cycles: u32,
    init: bool,
}

impl SeqTrack {
    fn observe(&mut self, seq: u16) {
        if !self.init {
            self.base = Some(seq);
            self.highest = seq;
            self.init = true;
            return;
        }
        let diff = seq.wrapping_sub(self.highest);
        if diff > 0 && diff < 0x8000 {
            if seq < self.highest {
                self.cycles = self.cycles.wrapping_add(1);
            }
            self.highest = seq;
        }
    }

    fn extended_highest(&self) -> u32 {
        (self.cycles << 16) | u32::from(self.highest)
    }
}

pub(super) struct VideoReceiver {
    parts: ReceiverParts,
    depkt: HevcDepacketizer,
    peer_port: Option<u16>,
    media_ssrc: u32,
    seq: SeqTrack,
    last_sr_ntp: u32,
    last_sr_at: Option<Instant>,
    frame_counter: u16,
    fir_seq: u8,
    last_rctl: Instant,
    last_live: Instant,
    last_kf_req: Option<Instant>,
    last_rtp_ts: Option<u32>,
}

impl VideoReceiver {
    pub(super) fn new(parts: ReceiverParts) -> Self {
        Self {
            parts,
            depkt: HevcDepacketizer::new(),
            peer_port: None,
            media_ssrc: 0,
            seq: SeqTrack::default(),
            last_sr_ntp: 0,
            last_sr_at: None,
            frame_counter: 0,
            fir_seq: 0,
            last_rctl: Instant::now(),
            last_live: Instant::now(),
            last_kf_req: None,
            last_rtp_ts: None,
        }
    }

    /// Receive until the stream stops or the socket closes.
    pub(super) async fn run(mut self) {
        while !self.parts.stop.load(Ordering::Relaxed) {
            let received =
                tokio::time::timeout(Duration::from_millis(50), self.parts.udp.recv()).await;
            match received {
                Ok(Ok(dg)) => {
                    if self.peer_port.is_none() {
                        self.peer_port = Some(dg.source_port);
                    }
                    if is_rtcp(&dg.data) {
                        self.on_rtcp(&dg.data);
                    } else if let Some(pkt) = RtpPacket::parse(&dg.data) {
                        Box::pin(self.on_rtp(&pkt)).await;
                    }
                }
                Ok(Err(err)) => {
                    if !self.parts.stop.load(Ordering::Relaxed) {
                        tracing::warn!("ios_cd {}: video UDP recv ended: {err}", self.parts.udid);
                    }
                    break;
                }
                Err(_) => {}
            }
            Box::pin(self.send_periodic()).await;
        }
    }

    fn on_rtcp(&mut self, data: &[u8]) {
        self.parts.stats.rtcp_in.fetch_add(1, Ordering::Relaxed);
        if let Some(sr) = SenderReport::parse_first(data) {
            self.media_ssrc = sr.ssrc;
            self.last_sr_ntp = sr.ntp_middle;
            self.last_sr_at = Some(Instant::now());
        }
    }

    async fn on_rtp(&mut self, pkt: &RtpPacket<'_>) {
        self.parts.stats.rtp_packets.fetch_add(1, Ordering::Relaxed);
        if self.media_ssrc == 0 {
            self.media_ssrc = pkt.ssrc;
        }
        self.seq.observe(pkt.sequence_number);

        // Timestamp transition completes previous RTP frame -> send frame ack.
        let ts_changed = self.last_rtp_ts.is_some_and(|prev| prev != pkt.timestamp);
        if ts_changed && let (Some(pp), Some(prev_ts)) = (self.peer_port, self.last_rtp_ts) {
            self.send_frame_ack(pp, prev_ts, "frame_ack").await;
        }
        self.last_rtp_ts = Some(pkt.timestamp);

        self.depkt
            .push(pkt.sequence_number, pkt.timestamp, pkt.payload);
        let annexb = self.depkt.take_output();
        if annexb.is_empty() && !pkt.marker {
            return;
        }
        self.decode(&annexb, pkt.marker);

        if pkt.marker
            && let Some(pp) = self.peer_port
        {
            self.send_frame_ack(pp, pkt.timestamp, "marker frame_ack")
                .await;
            self.last_rtp_ts = None;
        }
    }

    /// Synchronous so no `!Send` pixel buffer lives across an `.await`.
    fn decode(&mut self, annexb: &[u8], marker: bool) {
        let watching = self.parts.frame_cb.lock().is_some();
        for outcome in self.parts.decoder.feed_annexb(annexb, marker, watching) {
            if outcome.status != 0 {
                self.parts
                    .stats
                    .decode_errors
                    .fetch_add(1, Ordering::Relaxed);
                continue;
            }
            if let Some(pb) = outcome.buffer {
                let w = u32::try_from(CVPixelBufferGetWidth(&pb)).unwrap_or(u32::MAX);
                let h = u32::try_from(CVPixelBufferGetHeight(&pb)).unwrap_or(u32::MAX);
                let cb = {
                    let current = self.parts.frame_cb.lock();
                    let Some(cb) = current.as_ref() else { return };
                    self.parts.stats.record_frame(outcome.at, w, h);
                    cb.clone()
                };
                cb(pb);
            }
        }
    }

    async fn send_frame_ack(&mut self, pp: u16, ts: u32, what: &str) {
        let res = self
            .parts
            .udp
            .send_to(pp, build_frame_ack(OUR_VIDEO_SSRC, ts))
            .await;
        if let Err(err) = res {
            tracing::debug!("ios_cd {}: {what} send failed: {err}", self.parts.udid);
        } else {
            self.parts
                .stats
                .frame_acks_sent
                .fetch_add(1, Ordering::Relaxed);
        }
        self.frame_counter = self.frame_counter.wrapping_add(1);
    }

    fn report_block(&self) -> ReportBlock {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "DLSR is a non-negative 16.16 fixed-point count of seconds"
        )]
        let dlsr = self
            .last_sr_at
            .map_or(0, |t| (t.elapsed().as_secs_f64() * 65536.0) as u32);
        ReportBlock {
            source_ssrc: self.media_ssrc,
            highest_seq: self.seq.extended_highest(),
            lsr: self.last_sr_ntp,
            dlsr,
            ..Default::default()
        }
    }

    async fn request_keyframe(&mut self, pp: u16) {
        self.fir_seq = self.fir_seq.wrapping_add(1);
        let request = build_keyframe_request(
            OUR_VIDEO_SSRC,
            RTCP_CNAME,
            self.media_ssrc,
            &[self.report_block()],
            self.fir_seq,
        );
        if let Err(err) = self.parts.udp.send_to(pp, request).await {
            tracing::debug!(
                "ios_cd {}: keyframe request send failed: {err}",
                self.parts.udid
            );
        } else {
            self.parts
                .stats
                .keyframe_requests
                .fetch_add(1, Ordering::Relaxed);
        }
        self.last_kf_req = Some(Instant::now());
    }

    /// Periodic RTCP RCTL (50 ms) and Liveness (1 s).
    async fn send_periodic(&mut self) {
        let Some(pp) = self.peer_port else {
            return;
        };
        if self.last_rctl.elapsed() >= RCTL_INTERVAL {
            let clock_ms = u16::try_from(self.parts.started_at.elapsed().as_millis() & 0xffff)
                .unwrap_or_default();
            let rel_seq = self.seq.highest.wrapping_sub(self.seq.base.unwrap_or(0));
            let rctl = build_rctl(OUR_VIDEO_SSRC, clock_ms, self.frame_counter, rel_seq);
            if let Err(err) = self.parts.udp.send_to(pp, rctl).await {
                tracing::debug!("ios_cd {}: RCTL send failed: {err}", self.parts.udid);
            } else {
                self.parts.stats.rctl_sent.fetch_add(1, Ordering::Relaxed);
            }
            self.last_rctl = Instant::now();
            // A static phone may send no new frame when the Viewer reopens.
            if (self.parts.decoder.needs_keyframe() || self.parts.stats.dims().is_none())
                && self.parts.frame_cb.lock().is_some()
                && self
                    .last_kf_req
                    .is_none_or(|t| t.elapsed() >= KEYFRAME_MIN_INTERVAL)
            {
                self.request_keyframe(pp).await;
            }
        }
        if self.last_live.elapsed() >= LIVENESS_INTERVAL {
            let liveness = build_liveness(OUR_VIDEO_SSRC, RTCP_CNAME, &[self.report_block()]);
            if let Err(err) = self.parts.udp.send_to(pp, liveness).await {
                tracing::debug!(
                    "ios_cd {}: video RTCP liveness failed: {err}",
                    self.parts.udid
                );
            }
            self.last_live = Instant::now();
        }
    }
}
