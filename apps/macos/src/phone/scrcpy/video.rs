//! The H.264 stream: the VideoToolbox decoder and the loop that reads packets into frames.

use super::control::Control;
use super::{MAX_DECODE_ERRORS, MAX_PACKET};
use agent_screen_model::scrcpy::{self as proto, HEADER_LEN, Header};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use std::ffi::c_void;
use std::io::{BufReader, Read};
use std::net::TcpStream;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// MARK: VideoToolbox decoder

unsafe extern "C" {
    fn ASVideoDecoderCreate() -> *mut c_void;
    fn ASVideoDecoderDestroy(dec: *mut c_void);
    fn ASVideoDecoderConfigureH264(
        dec: *mut c_void,
        sps: *const u8,
        sps_len: usize,
        pps: *const u8,
        pps_len: usize,
    ) -> i32;
    fn ASVideoDecoderDecodeAvcc(
        dec: *mut c_void,
        data: *const u8,
        len: usize,
        status: *mut i32,
    ) -> *mut CVPixelBuffer;
}

/// `kVTInvalidSessionErr`: the decoder rebuilt its session and needs a key frame.
const VT_INVALID_SESSION: i32 = -12903;

/// An H.264 decoder that turns AVCC access units into GPU pixel buffers.
pub(super) struct Decoder(NonNull<c_void>);

// SAFETY: the native decoder has no thread affinity; one thread uses it at a time.
unsafe impl Send for Decoder {}

impl Decoder {
    pub(super) fn new() -> Result<Self, String> {
        // SAFETY: `ASVideoDecoderCreate` takes no arguments and returns an owned
        // decoder or null, which `NonNull::new` rejects.
        NonNull::new(unsafe { ASVideoDecoderCreate() })
            .map(Self)
            .ok_or_else(|| "could not allocate the H.264 decoder".to_string())
    }

    /// Set the stream's SPS and PPS; the same pair keeps the running session.
    pub(super) fn configure(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), i32> {
        // SAFETY: `self.0` is a live decoder; both slices outlive the call,
        // which reads exactly `len` bytes from each.
        let status = unsafe {
            ASVideoDecoderConfigureH264(
                self.0.as_ptr(),
                sps.as_ptr(),
                sps.len(),
                pps.as_ptr(),
                pps.len(),
            )
        };
        if status == 0 { Ok(()) } else { Err(status) }
    }

    /// Decode one AVCC access unit synchronously.
    pub(super) fn decode(&mut self, avcc: &[u8]) -> Result<Option<CFRetained<CVPixelBuffer>>, i32> {
        let mut status = 0;
        // SAFETY: `self.0` is a live decoder, `avcc` outlives the call, and
        // `status` is a valid `i32` the decoder writes once.
        let raw = unsafe {
            ASVideoDecoderDecodeAvcc(self.0.as_ptr(), avcc.as_ptr(), avcc.len(), &raw mut status)
        };
        // SAFETY: a non-null return is a +1 `CVPixelBuffer` the caller owns.
        let frame = NonNull::new(raw).map(|ptr| unsafe { CFRetained::from_raw(ptr) });
        if status != 0 {
            return Err(status);
        }
        Ok(frame)
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: `self.0` came from `ASVideoDecoderCreate` and is destroyed once, here.
        unsafe { ASVideoDecoderDestroy(self.0.as_ptr()) }
    }
}

/// Read packets until the stream ends; returns why it ended. The server ends
/// the stream when a send to this socket blocks for 10 s, so `on_frame` must
/// not block.
pub(super) fn read_video(
    video: TcpStream,
    control: &Control,
    stop: &AtomicBool,
    frames: &AtomicU64,
    on_frame: &dyn Fn(CFRetained<CVPixelBuffer>),
) -> String {
    let mut video = BufReader::with_capacity(64 * 1024, video);
    let mut stream = match StreamDecoder::new(control) {
        Ok(stream) => stream,
        Err(e) => return e,
    };
    let mut header = [0u8; HEADER_LEN];
    let mut packet = Vec::with_capacity(256 * 1024);
    while !stop.load(Ordering::Relaxed) {
        if let Err(e) = video.read_exact(&mut header) {
            return format!("read: {e}");
        }
        match proto::parse_header(&header) {
            Header::Session { width, height, .. } => stream.new_session(width, height),
            Header::Packet {
                config,
                key_frame,
                len,
                ..
            } => {
                if len == 0 || len > MAX_PACKET {
                    return format!("invalid packet length {len}");
                }
                packet.resize(len as usize, 0);
                if let Err(e) = video.read_exact(&mut packet) {
                    return format!("read: {e}");
                }
                match stream.packet(&packet, config, key_frame) {
                    Ok(Some(frame)) => {
                        frames.fetch_add(1, Ordering::Relaxed);
                        on_frame(frame);
                    }
                    Ok(None) => {}
                    Err(why) => return why,
                }
            }
        }
    }
    "stopped".into()
}

/// The decoding state of one stream: its parameter sets, the wait for a key
/// frame after a reset, and the run of failures that ends the session so
/// polling takes over.
struct StreamDecoder<'a> {
    control: &'a Control,
    decoder: Decoder,
    avcc: Vec<u8>,
    param_sets: proto::ParameterSets,
    resync: proto::KeyframeResync,
    configured: bool,
    errors: u32,
}

impl<'a> StreamDecoder<'a> {
    fn new(control: &'a Control) -> Result<Self, String> {
        Ok(Self {
            control,
            decoder: Decoder::new()?,
            avcc: Vec::with_capacity(256 * 1024),
            param_sets: proto::ParameterSets::new(),
            resync: proto::KeyframeResync::default(),
            configured: false,
            errors: 0,
        })
    }

    /// The server started a new encoding session at `width` x `height`.
    fn new_session(&mut self, width: u32, height: u32) {
        if width > 0 && height > 0 {
            self.control.set_video_size((width, height));
        } else {
            tracing::warn!(
                "scrcpy: ignoring invalid session frame size {width}x{height} on {}",
                self.control.serial
            );
        }
        self.param_sets.reset();
        self.configured = false;
        self.resync.arm();
    }

    /// One Annex B packet: the frame it decoded to, if any. `Err` ends the
    /// stream with the reason.
    fn packet(
        &mut self,
        packet: &[u8],
        config: bool,
        key_frame: bool,
    ) -> Result<Option<CFRetained<CVPixelBuffer>>, String> {
        let (param_changed, has_idr) =
            proto::parse_annex_b_frame_into(&mut self.param_sets, packet, &mut self.avcc);
        if param_changed {
            self.configure()?;
        }
        if config {
            return Ok(None);
        }
        let is_key_frame = key_frame || has_idr;
        if !self.configured {
            self.skip_unconfigured(is_key_frame)?;
            return Ok(None);
        }
        match self.resync.on_packet(is_key_frame) {
            proto::ResyncAction::Skip => return Ok(None),
            proto::ResyncAction::Exhausted => {
                return Err(format!(
                    "H.264 decoder received {} non-key frames without a key frame",
                    self.resync.skipped()
                ));
            }
            proto::ResyncAction::Decode => {}
        }
        if self.avcc.is_empty() {
            return Ok(None);
        }
        self.decode()
    }

    /// Give the decoder the stream's new SPS and PPS.
    fn configure(&mut self) -> Result<(), String> {
        let Some((sps, pps)) = self.param_sets.pair() else {
            return Ok(());
        };
        let Err(status) = self.decoder.configure(sps, pps) else {
            self.configured = true;
            return Ok(());
        };
        self.configured = false;
        self.param_sets.reset();
        self.errors += 1;
        let errors = self.errors;
        tracing::warn!("H.264 decoder setup failed ({status}), {errors} in a row");
        if errors >= MAX_DECODE_ERRORS {
            return Err(format!(
                "H.264 decoder setup failed {errors} times in a row ({status})"
            ));
        }
        self.resync.arm();
        if let Err(reset_err) = self.control.reset_video() {
            tracing::warn!(
                "scrcpy: reset_video after decoder setup error failed on {}: {reset_err}",
                self.control.serial
            );
            return Err(format!(
                "H.264 decoder setup failed ({status}) and reset_video failed: {reset_err}"
            ));
        }
        Ok(())
    }

    /// A packet that arrived before the decoder had parameter sets.
    fn skip_unconfigured(&mut self, is_key_frame: bool) -> Result<(), String> {
        if self.resync.is_awaiting() && !is_key_frame {
            match self.resync.on_packet(false) {
                proto::ResyncAction::Skip => return Ok(()),
                proto::ResyncAction::Exhausted => {
                    return Err(format!(
                        "H.264 decoder stayed unconfigured without a key frame for {} packets",
                        self.resync.skipped()
                    ));
                }
                proto::ResyncAction::Decode => {}
            }
        }
        self.errors += 1;
        if self.errors >= MAX_DECODE_ERRORS {
            return Err(format!(
                "H.264 decoder stayed unconfigured for {} packets",
                self.errors
            ));
        }
        Ok(())
    }

    fn decode(&mut self) -> Result<Option<CFRetained<CVPixelBuffer>>, String> {
        let status = match self.decoder.decode(&self.avcc) {
            Ok(frame) => {
                if frame.is_some() {
                    self.errors = 0;
                }
                return Ok(frame);
            }
            Err(status) => status,
        };
        self.errors += 1;
        let errors = self.errors;
        if errors == 1 || errors.is_power_of_two() {
            tracing::warn!("H.264 decode failed ({status}), {errors} in a row");
        }
        // A new key frame resynchronizes the decoder; persistent failures end
        // the session so polling takes over.
        if errors >= MAX_DECODE_ERRORS {
            return Err(format!(
                "H.264 decode failed {errors} times in a row (last {status})"
            ));
        }
        if status == VT_INVALID_SESSION || errors == 3 {
            self.resync.arm();
            if let Err(reset_err) = self.control.reset_video() {
                tracing::warn!(
                    "scrcpy: reset_video after decode error ({status}) failed on {}: {reset_err}",
                    self.control.serial
                );
                return Err(format!(
                    "H.264 decode failed ({status}) and reset_video failed: {reset_err}"
                ));
            }
        }
        Ok(None)
    }
}
