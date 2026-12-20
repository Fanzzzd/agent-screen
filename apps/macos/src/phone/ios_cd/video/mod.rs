//! Unified `displayservice` RTP/HEVC + RTCP feedback + VideoToolbox `IOSurface` decoder.

mod decoder;
mod receiver;
mod stats;

pub(crate) use decoder::center_strip_hash_and_luma;
pub(crate) use stats::{StreamNegotiationMeta, VideoStats};

use super::session::is_media_busy;
use decoder::CdVideoDecoder;
use idevice::ReadWrite;
use idevice::services::core_device::display_stream::{
    CallInfoBlob, DisplayServiceClient, build_liveness, build_screen_audio_offer,
    build_screen_video_offer, build_start_audio_parameters, build_start_video_parameters,
    parse_answer_media_blob,
};
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::{AdapterHandle, UdpSocketHandle};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use parking_lot::Mutex;
use receiver::{LIVENESS_INTERVAL, ReceiverParts, VideoReceiver};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use tokio::task::JoinHandle;

const OUR_VIDEO_SSRC: u32 = 0x1234_5678;
const OUR_AUDIO_SSRC: u32 = 0x1234_5679;
const RTCP_CNAME: &str = "agent-screen@host";

/// Callback receiving each hardware-decoded `420f` `IOSurface`-backed `CVPixelBuffer`.
pub(crate) type FrameCallback = Arc<dyn Fn(CFRetained<CVPixelBuffer>) + Send + Sync>;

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

fn answer_keys(answer: &plist::Value) -> Vec<String> {
    answer
        .as_dictionary()
        .map(|d| d.keys().cloned().collect())
        .unwrap_or_default()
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

        let negotiation = Box::pin(negotiate(
            udid,
            &mut display,
            host_ip,
            peer_ip,
            (audio_udp.local_port(), video_udp.local_port()),
        ))
        .await?;

        // Allocate VideoToolbox decoder before spawning receive loop so creation failure surfaces cleanly.
        let decoder = CdVideoDecoder::new()?;

        let started_at = Instant::now();
        let stats = Arc::new(VideoStats::new(started_at));
        let stop_flag = Arc::new(AtomicBool::new(false));
        let frame_cb = Arc::new(Mutex::new(on_frame));

        let audio_task = tokio::spawn(drain_audio(udid.to_string(), audio_udp, stop_flag.clone()));
        let receiver = VideoReceiver::new(ReceiverParts {
            udid: udid.to_string(),
            udp: video_udp,
            stop: stop_flag.clone(),
            stats: stats.clone(),
            frame_cb: frame_cb.clone(),
            decoder,
            started_at,
        });
        let video_task = tokio::spawn(receiver.run());

        Ok(Self {
            udid: udid.to_string(),
            display,
            stop_flag,
            frame_cb,
            stats,
            negotiation,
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
        let mut current = self.frame_cb.lock();
        if cb.is_none() {
            self.stats.clear_picture();
        }
        *current = cb;
    }

    /// Stop the stream cleanly on the device and join background receive tasks.
    pub(crate) async fn stop(mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.set_frame_callback(None);

        if let Err(err) = Box::pin(self.display.stop_media_stream()).await {
            tracing::debug!(
                "ios_cd {}: stop_media_stream returned error during shutdown: {err}",
                self.udid
            );
        }
        if let Some(vt) = self.video_task.take() {
            match tokio::time::timeout(Duration::from_secs(2), vt).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    tracing::warn!("ios_cd {}: video task panicked on stop: {err}", self.udid);
                }
                Err(_) => {
                    tracing::debug!("ios_cd {}: video task did not stop within 2s", self.udid);
                }
            }
        }
        if let Some(at) = self.audio_task.take() {
            at.abort();
            if let Err(err) = at.await
                && !err.is_cancelled()
            {
                tracing::warn!("ios_cd {}: audio task error on stop: {err}", self.udid);
            }
        }
    }
}

impl Drop for CdVideoStream {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::Release);
        self.set_frame_callback(None);
        if let Some(vt) = self.video_task.take() {
            vt.abort();
        }
        if let Some(at) = self.audio_task.take() {
            at.abort();
        }
    }
}

/// Start the audio stream, then the video stream (iOS's `AVConference`
/// negotiator wants audio first), and keep what the phone answered.
async fn negotiate(
    udid: &str,
    display: &mut DisplayServiceClient<Box<dyn ReadWrite>>,
    host_ip: &str,
    peer_ip: &str,
    (audio_port, video_port): (u16, u16),
) -> Result<StreamNegotiationMeta, String> {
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
        audio_port,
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
        Ok(ans) => answer_keys(&ans),
        Err(err) if is_media_busy(&err.to_string()) => {
            tracing::debug!("ios_cd {udid}: a call is in progress; streaming without audio");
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
        video_port,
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
    let video_stream_groups = video_ans
        .as_dictionary()
        .and_then(|d| d.get("negotiatorAnswer"))
        .and_then(|v| v.as_data())
        .and_then(|b| parse_answer_media_blob(b).ok())
        .map(|b| b.stream_groups.len());

    Ok(StreamNegotiationMeta {
        audio_keys,
        video_keys: answer_keys(&video_ans),
        video_stream_groups,
    })
}

/// Drain the audio socket (the picture needs the audio stream running) and
/// send RTCP liveness every second.
async fn drain_audio(udid: String, udp: Arc<UdpSocketHandle>, stop: Arc<AtomicBool>) {
    let mut peer_port: Option<u16> = None;
    let mut last_live = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        match tokio::time::timeout(Duration::from_millis(500), udp.recv()).await {
            Ok(Ok(dg)) => {
                if peer_port.is_none() {
                    peer_port = Some(dg.source_port);
                }
            }
            Ok(Err(err)) => {
                if !stop.load(Ordering::Relaxed) {
                    tracing::debug!("ios_cd {udid}: audio UDP closed: {err}");
                }
                break;
            }
            Err(_) => {}
        }
        if let Some(pp) = peer_port
            && last_live.elapsed() >= LIVENESS_INTERVAL
        {
            if let Err(err) = udp
                .send_to(pp, build_liveness(OUR_AUDIO_SSRC, RTCP_CNAME, &[]))
                .await
            {
                tracing::debug!("ios_cd {udid}: audio RTCP liveness send failed: {err}");
            }
            last_live = Instant::now();
        }
    }
}
