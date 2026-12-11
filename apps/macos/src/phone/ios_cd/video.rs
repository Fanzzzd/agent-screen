//! Unified `displayservice` RTP/HEVC + RTCP feedback + VideoToolbox `IOSurface` decoder
//! (Fable §2a + Phase 1 Fact #4).

use core_foundation::base::TCFType;
use core_video::pixel_buffer::{CVPixelBuffer, CVPixelBufferRef, kCVPixelBufferLock_ReadOnly};
use idevice::ReadWrite;
use idevice::services::core_device::display_stream::{
    CallInfoBlob, DisplayServiceClient, HevcDepacketizer, ReportBlock, RtpPacket, SenderReport,
    build_frame_ack, build_keyframe_request, build_liveness, build_rctl, build_screen_audio_offer,
    build_screen_video_offer, build_start_audio_parameters, build_start_video_parameters, is_rtcp,
    parse_answer_media_blob,
};
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

const OUR_VIDEO_SSRC: u32 = 0x1234_5678;
const OUR_AUDIO_SSRC: u32 = 0x1234_5679;
const RTCP_CNAME: &str = "agent-screen@host";
const RCTL_INTERVAL: Duration = Duration::from_millis(50);
const LIVENESS_INTERVAL: Duration = Duration::from_secs(1);
const KEYFRAME_MIN_INTERVAL: Duration = Duration::from_secs(1);
const VT_INVALID_SESSION: i32 = -12903;

/// Callback receiving each hardware-decoded `420f` `IOSurface`-backed `CVPixelBuffer`.
pub(crate) type FrameCallback = Arc<dyn Fn(CVPixelBuffer) + Send + Sync>;

unsafe extern "C" {
    fn ASVideoDecoderCreate() -> *mut c_void;
    fn ASVideoDecoderDestroy(raw: *mut c_void);
    fn ASVideoDecoderConfigureHEVC(
        raw: *mut c_void,
        vps: *const u8,
        vps_len: usize,
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
    ) -> i32;
    fn ASVideoDecoderDecodeAvcc(
        raw: *mut c_void,
        data: *const u8,
        len: usize,
        status_out: *mut i32,
    ) -> CVPixelBufferRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    fn CVPixelBufferGetIOSurface(pixel_buffer: CVPixelBufferRef) -> *const c_void;
}

/// Result of decoding one assembled HEVC access unit through VideoToolbox.
pub(crate) struct DecodeOutcome {
    pub at: Instant,
    pub buffer: Option<CVPixelBuffer>,
    pub status: i32,
}

/// Stateful HEVC Annex-B -> HVCC VideoToolbox decoder emitting `420f` `IOSurface` frames.
pub(crate) struct CdVideoDecoder {
    raw: NonNull<c_void>,
    vps: Option<Vec<u8>>,
    sps: Option<Vec<u8>>,
    pps: Option<Vec<u8>>,
    configured: bool,
    seen_irap: bool,
    au_nals: Vec<Vec<u8>>,
    au_has_irap: bool,
}

// SAFETY: ASVideoDecoder has no thread affinity and is used exclusively by one decode task.
unsafe impl Send for CdVideoDecoder {}

impl CdVideoDecoder {
    pub(crate) fn new() -> Result<Self, String> {
        let raw = NonNull::new(unsafe { ASVideoDecoderCreate() })
            .ok_or_else(|| "ASVideoDecoderCreate returned null".to_string())?;
        Ok(Self {
            raw,
            vps: None,
            sps: None,
            pps: None,
            configured: false,
            seen_irap: false,
            au_nals: Vec::new(),
            au_has_irap: false,
        })
    }

    /// Feed Annex-B bytes emitted by `HevcDepacketizer` and decode completed access units.
    pub(crate) fn feed_annexb(&mut self, bytes: &[u8], flush_end: bool) -> Vec<DecodeOutcome> {
        let mut out = Vec::new();
        for nal in split_annexb(bytes) {
            if nal.len() < 2 {
                continue;
            }
            let ntype = (nal[0] >> 1) & 0x3f;
            match ntype {
                35 => {
                    // AUD marks the boundary before the next access unit.
                    if let Some(frame) = self.flush_au() {
                        out.push(frame);
                    }
                }
                32 => {
                    self.vps = Some(nal.to_vec());
                    self.try_configure();
                }
                33 => {
                    self.sps = Some(nal.to_vec());
                    self.try_configure();
                }
                34 => {
                    self.pps = Some(nal.to_vec());
                    self.try_configure();
                }
                0..=31 => {
                    if (16..=23).contains(&ntype) {
                        self.au_has_irap = true;
                    }
                    self.au_nals.push(nal.to_vec());
                }
                _ => {}
            }
        }
        if flush_end && let Some(frame) = self.flush_au() {
            out.push(frame);
        }
        out
    }

    fn try_configure(&mut self) {
        if let (Some(v), Some(s), Some(p)) = (&self.vps, &self.sps, &self.pps) {
            let status = unsafe {
                ASVideoDecoderConfigureHEVC(
                    self.raw.as_ptr(),
                    v.as_ptr(),
                    v.len(),
                    s.as_ptr(),
                    s.len(),
                    p.as_ptr(),
                    p.len(),
                )
            };
            if status == 0 {
                self.configured = true;
            } else {
                log::warn!(
                    "ios_cd: ASVideoDecoderConfigureHEVC failed: OSStatus={status} (vps={}, sps={}, pps={})",
                    v.len(),
                    s.len(),
                    p.len()
                );
            }
        }
    }

    fn flush_au(&mut self) -> Option<DecodeOutcome> {
        if self.au_nals.is_empty() {
            return None;
        }
        let nals = std::mem::take(&mut self.au_nals);
        let is_irap = std::mem::take(&mut self.au_has_irap);
        if !self.configured {
            return None;
        }
        if !self.seen_irap {
            if !is_irap {
                return None;
            }
            self.seen_irap = true;
        }

        let total_len: usize = nals.iter().map(|n| 4 + n.len()).sum();
        let mut hvcc = Vec::with_capacity(total_len);
        for nal in &nals {
            hvcc.extend_from_slice(&(nal.len() as u32).to_be_bytes());
            hvcc.extend_from_slice(nal);
        }

        let mut status = 0i32;
        let raw_pb = unsafe {
            ASVideoDecoderDecodeAvcc(self.raw.as_ptr(), hvcc.as_ptr(), hvcc.len(), &mut status)
        };
        let buffer =
            (!raw_pb.is_null()).then(|| unsafe { CVPixelBuffer::wrap_under_create_rule(raw_pb) });

        if status == VT_INVALID_SESSION {
            // Native VideoDecoder rebuilt the VTDecompressionSession; wait for next IRAP.
            self.seen_irap = false;
        }

        Some(DecodeOutcome {
            at: Instant::now(),
            buffer,
            status,
        })
    }
}

impl Drop for CdVideoDecoder {
    fn drop(&mut self) {
        unsafe { ASVideoDecoderDestroy(self.raw.as_ptr()) };
    }
}

/// Split an Annex-B byte stream on 3-byte (`00 00 01`) or 4-byte (`00 00 00 01`) start codes.
fn split_annexb(buf: &[u8]) -> Vec<&[u8]> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut i = 0usize;
    while i + 2 < buf.len() {
        if buf[i] == 0 && buf[i + 1] == 0 {
            if i + 3 < buf.len() && buf[i + 2] == 0 && buf[i + 3] == 1 {
                spans.push((i, i + 4));
                i += 4;
                continue;
            }
            if buf[i + 2] == 1 {
                spans.push((i, i + 3));
                i += 3;
                continue;
            }
        }
        i += 1;
    }
    let mut out = Vec::with_capacity(spans.len());
    for (idx, &(_, payload_start)) in spans.iter().enumerate() {
        let end = spans.get(idx + 1).map_or(buf.len(), |&(s, _)| s);
        if payload_start < end {
            out.push(&buf[payload_start..end]);
        }
    }
    out
}

/// Compute FNV-1a center-strip luma hash and luma sum over plane 0 of a `420f` `CVPixelBuffer`
/// (matching Phase 1 `hevc_vt.m` for live gate input-to-frame latency checks).
pub(crate) fn center_strip_hash_and_luma(pb: &CVPixelBuffer) -> (u64, u64, u32, u32, bool) {
    let w = pb.get_width() as u32;
    let h = pb.get_height() as u32;
    let has_iosurface = unsafe { !CVPixelBufferGetIOSurface(pb.as_concrete_TypeRef()).is_null() };

    let mut hash: u64 = 1_469_598_103_934_665_603;
    let mut luma_sum: u64 = 0;

    if pb.lock_base_address(kCVPixelBufferLock_ReadOnly) == 0 {
        let y_base = unsafe { pb.get_base_address_of_plane(0) } as *const u8;
        let y_stride = pb.get_bytes_per_row_of_plane(0);
        let y_w = pb.get_width_of_plane(0);
        let y_h = pb.get_height_of_plane(0);
        if !y_base.is_null() && y_w > 0 && y_h > 0 && y_stride >= y_w {
            let r0 = (y_h * 35) / 100;
            let r1 = (y_h * 65) / 100;
            let c0 = (y_w * 15) / 100;
            let c1 = (y_w * 85) / 100;
            for r in (r0..r1).step_by(4) {
                let row = unsafe { std::slice::from_raw_parts(y_base.add(r * y_stride), y_w) };
                for &v in row[c0..c1].iter().step_by(4) {
                    luma_sum = luma_sum.saturating_add(u64::from(v));
                    let q = v >> 3;
                    hash ^= u64::from(q);
                    hash = hash.wrapping_mul(1_099_511_628_211);
                }
            }
        }
        let unlock_status = pb.unlock_base_address(kCVPixelBufferLock_ReadOnly);
        if unlock_status != 0 {
            log::debug!("ios_cd: CVPixelBuffer unlock returned {unlock_status}");
        }
    }

    (hash, luma_sum, w, h, has_iosurface)
}

/// Live atomic metrics for a running [`CdVideoStream`].
pub(crate) struct VideoStats {
    started_at: Instant,
    pub frames_decoded: AtomicU64,
    pub decode_errors: AtomicU64,
    pub keyframe_requests: AtomicU64,
    pub rtp_packets: AtomicU64,
    pub rtcp_in: AtomicU64,
    pub rctl_sent: AtomicU64,
    pub frame_acks_sent: AtomicU64,
    pub width: AtomicU32,
    pub height: AtomicU32,
    first_frame_us: AtomicU64,
    recent_frames: Mutex<VecDeque<Instant>>,
}

impl VideoStats {
    pub(crate) fn new(started_at: Instant) -> Self {
        Self {
            started_at,
            frames_decoded: AtomicU64::new(0),
            decode_errors: AtomicU64::new(0),
            keyframe_requests: AtomicU64::new(0),
            rtp_packets: AtomicU64::new(0),
            rtcp_in: AtomicU64::new(0),
            rctl_sent: AtomicU64::new(0),
            frame_acks_sent: AtomicU64::new(0),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
            first_frame_us: AtomicU64::new(0),
            recent_frames: Mutex::new(VecDeque::with_capacity(128)),
        }
    }

    fn record_frame(&self, at: Instant, width: u32, height: u32) {
        self.frames_decoded.fetch_add(1, Ordering::Relaxed);
        self.width.store(width, Ordering::Relaxed);
        self.height.store(height, Ordering::Relaxed);
        if self.first_frame_us.load(Ordering::Relaxed) == 0 {
            let elapsed_us = at.saturating_duration_since(self.started_at).as_micros() as u64;
            if self
                .first_frame_us
                .compare_exchange(0, elapsed_us.max(1), Ordering::AcqRel, Ordering::Relaxed)
                .is_err()
            {
                // Another frame won the race.
            }
        }
        let mut recent = self.recent_frames.lock().unwrap_or_else(|e| e.into_inner());
        recent.push_back(at);
        let cutoff = at.checked_sub(Duration::from_secs(1)).unwrap_or(at);
        while recent.front().is_some_and(|&t| t < cutoff) {
            recent.pop_front();
        }
    }

    pub(crate) fn fps(&self) -> f64 {
        let now = Instant::now();
        let cutoff = now.checked_sub(Duration::from_secs(1)).unwrap_or(now);
        let mut recent = self.recent_frames.lock().unwrap_or_else(|e| e.into_inner());
        while recent.front().is_some_and(|&t| t < cutoff) {
            recent.pop_front();
        }
        recent.len() as f64
    }

    pub(crate) fn first_frame_ms(&self) -> Option<f64> {
        let us = self.first_frame_us.load(Ordering::Acquire);
        (us > 0).then_some(us as f64 / 1000.0)
    }

    pub(crate) fn dims(&self) -> Option<(u32, u32)> {
        let w = self.width.load(Ordering::Relaxed);
        let h = self.height.load(Ordering::Relaxed);
        (w > 0 && h > 0).then_some((w, h))
    }
}

/// Optional metadata captured from `DisplayServiceClient::start_media_stream` negotiation.
#[derive(Clone, Debug)]
pub(crate) struct StreamNegotiationMeta {
    pub audio_keys: Vec<String>,
    pub video_keys: Vec<String>,
    pub video_stream_groups: Option<usize>,
}

/// Running `com.apple.coredevice.displayservice` audio+video stream with RTCP feedback
/// and VideoToolbox HEVC decoding.
pub(crate) struct CdVideoStream {
    udid: String,
    display: DisplayServiceClient<Box<dyn ReadWrite>>,
    stop_flag: Arc<AtomicBool>,
    frame_cb: Arc<Mutex<Option<FrameCallback>>>,
    stats: Arc<VideoStats>,
    negotiation: StreamNegotiationMeta,
    started_at: Instant,
    video_task: Option<JoinHandle<()>>,
    audio_task: Option<JoinHandle<()>>,
}

impl CdVideoStream {
    /// Start audio then video streams over `displayservice`, bind userspace UDP sockets on
    /// `handle`, and spawn the RTCP + HEVC decode loop publishing `CVPixelBuffer`s into `on_frame`.
    pub(crate) async fn start(
        udid: &str,
        handle: &mut AdapterHandle,
        handshake: &mut RsdHandshake,
        host_ip: &str,
        peer_ip: &str,
        on_frame: Option<FrameCallback>,
    ) -> Result<Self, String> {
        let mut display: DisplayServiceClient<Box<dyn ReadWrite>> =
            Box::pin(handshake.connect(handle))
                .await
                .map_err(|e| format!("connect DisplayServiceClient failed: {e}"))?;

        let audio_udp = Arc::new(
            handle
                .bind_udp(0)
                .await
                .map_err(|e| format!("bind audio UDP failed: {e}"))?,
        );
        let video_udp = Arc::new(
            handle
                .bind_udp(0)
                .await
                .map_err(|e| format!("bind video UDP failed: {e}"))?,
        );

        let session_uuid = uuid::Uuid::new_v4();
        let call_info = CallInfoBlob {
            call_id: 0,
            client_version: 2,
            device_type: "Mac15,6".into(),
            framework_version: "2255.80.1".into(),
            os_version: "26.0".into(),
            device_name: Some("Mac".into()),
            audio_device_uid: None,
        };

        // Start audio first (required by iOS AVConference negotiator before video).
        let audio_call_id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let audio_offer = build_screen_audio_offer(&audio_call_id, &call_info)
            .map_err(|e| format!("build_screen_audio_offer failed: {e}"))?;
        let audio_params = build_start_audio_parameters(
            host_ip,
            audio_udp.local_port(),
            peer_ip,
            0,
            audio_offer,
            0,
            session_uuid,
        );
        // During a phone or FaceTime call iOS refuses the screen's audio
        // (CoreDeviceError 9022, "A phone or VoIP call is currently in
        // progress"); try the picture without it.
        let audio_keys = match Box::pin(display.start_media_stream(audio_params)).await {
            Ok(ans) => ans
                .as_dictionary()
                .map(|d| d.keys().cloned().collect())
                .unwrap_or_default(),
            Err(err) if super::session::is_media_busy(&err.to_string()) => {
                log::debug!("ios_cd {udid}: a call is in progress; streaming without audio");
                Vec::new()
            }
            Err(err) => return Err(format!("start_media_stream(audio) failed: {err}")),
        };

        // Start video on display_id = 1 sharing the same session UUID.
        let video_call_id = uuid::Uuid::new_v4().to_string().to_uppercase();
        let video_offer = build_screen_video_offer(&video_call_id, &call_info, OUR_VIDEO_SSRC)
            .map_err(|e| format!("build_screen_video_offer failed: {e}"))?;
        let video_params = build_start_video_parameters(
            host_ip,
            video_udp.local_port(),
            peer_ip,
            0,
            video_offer,
            0,
            1,
            session_uuid,
        );
        let video_ans = Box::pin(display.start_media_stream(video_params))
            .await
            .map_err(|e| format!("start_media_stream(video) failed: {e}"))?;
        let video_keys = video_ans
            .as_dictionary()
            .map(|d| d.keys().cloned().collect())
            .unwrap_or_default();
        let video_stream_groups = video_ans
            .as_dictionary()
            .and_then(|d| d.get("negotiatorAnswer"))
            .and_then(|v| v.as_data())
            .and_then(|b| parse_answer_media_blob(b).ok())
            .map(|b| b.stream_groups.len());

        // Allocate VideoToolbox decoder before spawning receive loop so creation failure surfaces cleanly.
        let mut decoder = CdVideoDecoder::new()?;

        let started_at = Instant::now();
        let stats = Arc::new(VideoStats::new(started_at));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let frame_cb = Arc::new(Mutex::new(on_frame));

        // Audio drain + 1 s RTCP liveness task.
        let audio_stop = stop_flag.clone();
        let audio_udid = udid.to_string();
        let audio_task = tokio::spawn(async move {
            let mut peer_port: Option<u16> = None;
            let mut last_live = Instant::now();
            while !audio_stop.load(Ordering::Relaxed) {
                match tokio::time::timeout(Duration::from_millis(500), audio_udp.recv()).await {
                    Ok(Ok(dg)) => {
                        if peer_port.is_none() {
                            peer_port = Some(dg.source_port);
                        }
                    }
                    Ok(Err(err)) => {
                        if !audio_stop.load(Ordering::Relaxed) {
                            log::debug!("ios_cd {audio_udid}: audio UDP closed: {err}");
                        }
                        break;
                    }
                    Err(_) => {}
                }
                if let Some(pp) = peer_port
                    && last_live.elapsed() >= LIVENESS_INTERVAL
                {
                    if let Err(err) = audio_udp
                        .send_to(pp, build_liveness(OUR_AUDIO_SSRC, RTCP_CNAME, &[]))
                        .await
                    {
                        log::debug!("ios_cd {audio_udid}: audio RTCP liveness send failed: {err}");
                    }
                    last_live = Instant::now();
                }
            }
        });

        // Video RTP/HEVC depacketize + VideoToolbox decode + full RTCP feedback loop.
        let video_stop = stop_flag.clone();
        let video_stats = stats.clone();
        let video_cb = frame_cb.clone();
        let video_udid = udid.to_string();
        let video_task = tokio::spawn(async move {
            let mut depkt = HevcDepacketizer::new();
            let mut peer_port: Option<u16> = None;
            let mut media_ssrc: u32 = 0;
            let mut base_seq: Option<u16> = None;
            let mut highest_seq_u16: u16 = 0;
            let mut seq_cycles: u32 = 0;
            let mut last_seq_init = false;
            let mut last_sr_ntp: u32 = 0;
            let mut last_sr_at: Option<Instant> = None;
            let mut frame_counter: u16 = 0;
            let mut fir_seq: u8 = 0;
            let mut last_rctl = Instant::now();
            let mut last_live = Instant::now();
            let mut last_kf_req: Option<Instant> = None;
            let mut last_rtp_ts: Option<u32> = None;

            while !video_stop.load(Ordering::Relaxed) {
                let dg =
                    match tokio::time::timeout(Duration::from_millis(50), video_udp.recv()).await {
                        Ok(Ok(dg)) => Some(dg),
                        Ok(Err(err)) => {
                            if !video_stop.load(Ordering::Relaxed) {
                                log::warn!("ios_cd {video_udid}: video UDP recv ended: {err}");
                            }
                            break;
                        }
                        Err(_) => None,
                    };

                if let Some(dg) = dg {
                    if peer_port.is_none() {
                        peer_port = Some(dg.source_port);
                    }
                    if is_rtcp(&dg.data) {
                        video_stats.rtcp_in.fetch_add(1, Ordering::Relaxed);
                        if let Some(sr) = SenderReport::parse_first(&dg.data) {
                            media_ssrc = sr.ssrc;
                            last_sr_ntp = sr.ntp_middle;
                            last_sr_at = Some(Instant::now());
                        }
                    } else if let Some(pkt) = RtpPacket::parse(&dg.data) {
                        video_stats.rtp_packets.fetch_add(1, Ordering::Relaxed);
                        if media_ssrc == 0 {
                            media_ssrc = pkt.ssrc;
                        }
                        if !last_seq_init {
                            base_seq = Some(pkt.sequence_number);
                            highest_seq_u16 = pkt.sequence_number;
                            last_seq_init = true;
                        } else {
                            let diff = pkt.sequence_number.wrapping_sub(highest_seq_u16);
                            if diff > 0 && diff < 0x8000 {
                                if pkt.sequence_number < highest_seq_u16 {
                                    seq_cycles = seq_cycles.wrapping_add(1);
                                }
                                highest_seq_u16 = pkt.sequence_number;
                            }
                        }

                        // Timestamp transition completes previous RTP frame -> send frame ack.
                        let ts_changed = last_rtp_ts.is_some_and(|prev| prev != pkt.timestamp);
                        if ts_changed && let (Some(pp), Some(prev_ts)) = (peer_port, last_rtp_ts) {
                            if let Err(err) = video_udp
                                .send_to(pp, build_frame_ack(OUR_VIDEO_SSRC, prev_ts))
                                .await
                            {
                                log::debug!("ios_cd {video_udid}: frame_ack send failed: {err}");
                            } else {
                                video_stats.frame_acks_sent.fetch_add(1, Ordering::Relaxed);
                            }
                            frame_counter = frame_counter.wrapping_add(1);
                        }
                        last_rtp_ts = Some(pkt.timestamp);

                        depkt.push(pkt.sequence_number, pkt.timestamp, pkt.payload);
                        let annexb = depkt.take_output();
                        if !annexb.is_empty() || pkt.marker {
                            // Keep all `!Send` `CVPixelBuffer`s strictly inside this sync block so
                            // none live across an `.await` point in the spawned task future.
                            let mut need_keyframe = false;
                            {
                                let decoded = decoder.feed_annexb(&annexb, pkt.marker);
                                for outcome in decoded {
                                    if outcome.status != 0 {
                                        video_stats.decode_errors.fetch_add(1, Ordering::Relaxed);
                                        need_keyframe = true;
                                        continue;
                                    }
                                    if let Some(pb) = outcome.buffer {
                                        let w = pb.get_width() as u32;
                                        let h = pb.get_height() as u32;
                                        video_stats.record_frame(outcome.at, w, h);
                                        let cb = video_cb
                                            .lock()
                                            .unwrap_or_else(|e| e.into_inner())
                                            .clone();
                                        if let Some(cb) = cb {
                                            cb(pb);
                                        }
                                    }
                                }
                            }

                            if pkt.marker
                                && let Some(pp) = peer_port
                            {
                                if let Err(err) = video_udp
                                    .send_to(pp, build_frame_ack(OUR_VIDEO_SSRC, pkt.timestamp))
                                    .await
                                {
                                    log::debug!(
                                        "ios_cd {video_udid}: marker frame_ack send failed: {err}"
                                    );
                                } else {
                                    video_stats.frame_acks_sent.fetch_add(1, Ordering::Relaxed);
                                }
                                frame_counter = frame_counter.wrapping_add(1);
                                last_rtp_ts = None;
                            }

                            if need_keyframe
                                && let Some(pp) = peer_port
                                && last_kf_req.is_none_or(|t| t.elapsed() >= KEYFRAME_MIN_INTERVAL)
                            {
                                fir_seq = fir_seq.wrapping_add(1);
                                let rb = ReportBlock {
                                    source_ssrc: media_ssrc,
                                    highest_seq: (seq_cycles << 16) | u32::from(highest_seq_u16),
                                    lsr: last_sr_ntp,
                                    dlsr: last_sr_at
                                        .map(|t| (t.elapsed().as_secs_f64() * 65536.0) as u32)
                                        .unwrap_or(0),
                                    ..Default::default()
                                };
                                if let Err(err) = video_udp
                                    .send_to(
                                        pp,
                                        build_keyframe_request(
                                            OUR_VIDEO_SSRC,
                                            RTCP_CNAME,
                                            media_ssrc,
                                            &[rb],
                                            fir_seq,
                                        ),
                                    )
                                    .await
                                {
                                    log::debug!(
                                        "ios_cd {video_udid}: keyframe request send failed: {err}"
                                    );
                                } else {
                                    video_stats
                                        .keyframe_requests
                                        .fetch_add(1, Ordering::Relaxed);
                                }
                                last_kf_req = Some(Instant::now());
                            }
                        }
                    }
                }

                // Periodic RTCP RCTL (50 ms) and Liveness (1 s).
                if let Some(pp) = peer_port {
                    if last_rctl.elapsed() >= RCTL_INTERVAL {
                        let clock_ms = (started_at.elapsed().as_millis() & 0xffff) as u16;
                        let rel_seq = highest_seq_u16.wrapping_sub(base_seq.unwrap_or(0));
                        if let Err(err) = video_udp
                            .send_to(
                                pp,
                                build_rctl(OUR_VIDEO_SSRC, clock_ms, frame_counter, rel_seq),
                            )
                            .await
                        {
                            log::debug!("ios_cd {video_udid}: RCTL send failed: {err}");
                        } else {
                            video_stats.rctl_sent.fetch_add(1, Ordering::Relaxed);
                        }
                        last_rctl = Instant::now();
                    }
                    if last_live.elapsed() >= LIVENESS_INTERVAL {
                        let rb = ReportBlock {
                            source_ssrc: media_ssrc,
                            highest_seq: (seq_cycles << 16) | u32::from(highest_seq_u16),
                            lsr: last_sr_ntp,
                            dlsr: last_sr_at
                                .map(|t| (t.elapsed().as_secs_f64() * 65536.0) as u32)
                                .unwrap_or(0),
                            ..Default::default()
                        };
                        if let Err(err) = video_udp
                            .send_to(pp, build_liveness(OUR_VIDEO_SSRC, RTCP_CNAME, &[rb]))
                            .await
                        {
                            log::debug!("ios_cd {video_udid}: video RTCP liveness failed: {err}");
                        }
                        last_live = Instant::now();
                    }
                }
            }
        });

        Ok(Self {
            udid: udid.to_string(),
            display,
            stop_flag,
            frame_cb,
            stats,
            negotiation: StreamNegotiationMeta {
                audio_keys,
                video_keys,
                video_stream_groups,
            },
            started_at,
            video_task: Some(video_task),
            audio_task: Some(audio_task),
        })
    }

    pub(crate) fn stats(&self) -> &Arc<VideoStats> {
        &self.stats
    }

    pub(crate) fn started_at(&self) -> Instant {
        self.started_at
    }

    pub(crate) fn negotiation(&self) -> &StreamNegotiationMeta {
        &self.negotiation
    }

    /// Replace or clear the active frame delivery callback (guarantees immediate cutoff on `None`).
    pub(crate) fn set_frame_callback(&self, cb: Option<FrameCallback>) {
        *self.frame_cb.lock().unwrap_or_else(|e| e.into_inner()) = cb;
    }

    /// Stop the stream cleanly on the device and join background receive tasks.
    pub(crate) async fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        *self.frame_cb.lock().unwrap_or_else(|e| e.into_inner()) = None;

        if let Err(err) = Box::pin(self.display.stop_media_stream()).await {
            log::debug!(
                "ios_cd {}: stop_media_stream returned error during shutdown: {err}",
                self.udid
            );
        }
        if let Some(vt) = self.video_task.take() {
            match tokio::time::timeout(Duration::from_secs(2), vt).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    log::warn!("ios_cd {}: video task panicked on stop: {err}", self.udid);
                }
                Err(_) => {
                    log::debug!("ios_cd {}: video task did not stop within 2s", self.udid);
                }
            }
        }
        if let Some(at) = self.audio_task.take() {
            at.abort();
            if let Err(err) = at.await
                && !err.is_cancelled()
            {
                log::warn!("ios_cd {}: audio task error on stop: {err}", self.udid);
            }
        }
    }
}

impl Drop for CdVideoStream {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        *self.frame_cb.lock().unwrap_or_else(|e| e.into_inner()) = None;
        if let Some(vt) = self.video_task.take() {
            vt.abort();
        }
        if let Some(at) = self.audio_task.take() {
            at.abort();
        }
    }
}
