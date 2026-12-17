//! `CoreDevice` real-time HID pointer, synthetic touch scroll, verified Consumer `0x0C`
//! hardware buttons, `mainKeyboard` keys, pasteboard text entry (never touching Mac
//! clipboard), and standalone `ScreenCaptureServiceClient` PNG capture.

use agent_screen_model::ios_coredevice::{ScreenOrientation, ascii_hid_usage, hid_point};
use agent_screen_model::phone::PhoneKey;
use agent_screen_model::phone_caps::{CdKey, coredevice_key, ios_edge_back_path};
use agent_screen_model::touch_scroll::{TouchCmd, TouchScroll, WheelEvent};
use idevice::ReadWrite;
use idevice::services::core_device::hid::{
    ButtonState, IndigoHidClient, KeyboardUsage, MainKeyboardService, TOUCHSCREEN_STATE_CONTACT,
    TOUCHSCREEN_STATE_RELEASE, UniversalHidServiceClient,
};
use idevice::services::core_device::{
    GENERAL_PASTEBOARD, ImageFormat, PasteboardServiceClient, ScreenCaptureServiceClient,
};
use idevice::services::rsd::RsdHandshake;
use idevice::tcp::handle::AdapterHandle;
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Phase 1 Fact #5: wait 200 ms after connecting HID clients so `dtuhidd` registers
/// virtual surfaces before the first touch or hardware button event.
const HID_SETTLE_DELAY: Duration = Duration::from_millis(200);
const BUTTON_HOLD_DELAY: Duration = Duration::from_millis(50);
const KEY_HOLD_DELAY: Duration = Duration::from_millis(40);
const PASTE_PRE_CMD_DELAY: Duration = Duration::from_millis(30);
const PASTE_POST_CMD_DELAY: Duration = Duration::from_millis(100);
const HID_LATENCY_WINDOW: usize = 256;

// Consumer page (0x0C) Home usage, pressed twice for the App Switcher.
const CONSUMER_USAGE_PAGE: u64 = 0x0C;
const USAGE_HOME: u64 = 0x40;
const DOUBLE_HOME_GAP: Duration = Duration::from_millis(120);

// HID Keyboard/Keypad Page (0x07) usages for Shift and the pasteboard Cmd+V chord.
const KEY_V: u8 = 0x19;
const KEY_LEFT_SHIFT: u8 = 0xE1;
const KEY_LEFT_GUI: u8 = 0xE3;
const ASCII_KEY_GAP: Duration = Duration::from_millis(16);

/// Rolling HID send count and latency summary for `debug_state()` (`hid.sent`, `hid.p95Ms`).
#[derive(Clone, Debug, Default)]
pub(crate) struct HidMetrics {
    pub sent: u64,
    recent_ms: VecDeque<f64>,
}

impl HidMetrics {
    fn record(&mut self, elapsed: Duration) {
        self.sent = self.sent.saturating_add(1);
        let ms = elapsed.as_secs_f64() * 1000.0;
        if self.recent_ms.len() >= HID_LATENCY_WINDOW {
            self.recent_ms.pop_front();
        }
        self.recent_ms.push_back(ms);
    }

    pub(crate) fn p95_ms(&self) -> f64 {
        let (front, back) = self.recent_ms.as_slices();
        percentile(&[front, back].concat(), 0.95)
    }
}

/// The `p` quantile (0 to 1) of `vals` by nearest rank; 0 when empty.
pub(crate) fn percentile(vals: &[f64], p: f64) -> f64 {
    if vals.is_empty() {
        return 0.0;
    }
    let mut sorted = vals.to_vec();
    sorted.sort_by(f64::total_cmp);
    let last = sorted.len() - 1;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        clippy::cast_precision_loss,
        reason = "p is in 0..=1, so the rank is a small non-negative index"
    )]
    let idx = (last as f64 * p).round() as usize;
    sorted[idx.min(last)]
}

/// `CoreDevice` HID input controller bound to an active `displayservice` lease.
pub(crate) struct CdInput {
    udid: String,
    uhid: UniversalHidServiceClient<Box<dyn ReadWrite>>,
    indigo: IndigoHidClient<Box<dyn ReadWrite>>,
    main_keyboard: Option<MainKeyboardService>,
    touch_scroll: TouchScroll,
    orientation: ScreenOrientation,
    pointer_down_pos: Option<(u16, u16)>,
    metrics: HidMetrics,
}

impl CdInput {
    /// Connect `UniversalHidServiceClient` and `IndigoHidClient` over RSD, then wait
    /// 200 ms for `dtuhidd` surface registration (Phase 1 Fact #5).
    pub(crate) async fn connect(
        udid: &str,
        handle: &mut AdapterHandle,
        handshake: &mut RsdHandshake,
    ) -> Result<Self, String> {
        let uhid: UniversalHidServiceClient<Box<dyn ReadWrite>> =
            Box::pin(handshake.connect(handle))
                .await
                .map_err(|e| format!("connect UniversalHidServiceClient failed: {e}"))?;
        let indigo: IndigoHidClient<Box<dyn ReadWrite>> = Box::pin(handshake.connect(handle))
            .await
            .map_err(|e| format!("connect IndigoHidClient failed: {e}"))?;

        tokio::time::sleep(HID_SETTLE_DELAY).await;

        Ok(Self {
            udid: udid.to_string(),
            uhid,
            indigo,
            main_keyboard: None,
            touch_scroll: TouchScroll::new(),
            orientation: ScreenOrientation::Portrait,
            pointer_down_pos: None,
            metrics: HidMetrics::default(),
        })
    }

    pub(crate) fn metrics(&self) -> &HidMetrics {
        &self.metrics
    }

    pub(crate) fn has_active_scroll(&self) -> bool {
        self.touch_scroll.is_active()
    }

    pub(crate) async fn connected_surface_count(&mut self) -> Result<usize, String> {
        let surfaces = Box::pin(self.uhid.list_connected_services())
            .await
            .map_err(|e| format!("list_connected_services failed: {e}"))?;
        Ok(surfaces.len())
    }

    /// Send a raw `mainTouchscreen` report (`TOUCHSCREEN_STATE_CONTACT` or `TOUCHSCREEN_STATE_RELEASE`)
    /// in normalized `0..=65535` space and return the send latency in milliseconds.
    pub(crate) async fn send_raw_touch(
        &mut self,
        state: u8,
        x: u16,
        y: u16,
    ) -> Result<f64, String> {
        let t0 = Instant::now();
        Box::pin(self.uhid.send_touchscreen(state, x, y, None))
            .await
            .map_err(|e| format!("send_touchscreen failed: {e}"))?;
        let elapsed = t0.elapsed();
        self.metrics.record(elapsed);
        Ok(elapsed.as_secs_f64() * 1000.0)
    }

    /// Send a zero-contact multitouch frame (safe probe for `--no-swipe` gate runs).
    pub(crate) async fn send_empty_multitouch(&mut self) -> Result<f64, String> {
        let t0 = Instant::now();
        Box::pin(self.uhid.send_multitouch(&[], None))
            .await
            .map_err(|e| format!("send_multitouch failed: {e}"))?;
        let elapsed = t0.elapsed();
        self.metrics.record(elapsed);
        Ok(elapsed.as_secs_f64() * 1000.0)
    }

    pub(crate) async fn touch_down(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        // Lift any in-progress synthetic scroll contact first so pointer and wheel never collide.
        let scroll_lifts = self.touch_scroll.on_pointer_active(true);
        Box::pin(self.execute_touch_cmds(&scroll_lifts, size)).await?;

        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _ms = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)).await?;
        self.pointer_down_pos = Some((hx, hy));
        Ok(())
    }

    pub(crate) async fn touch_move(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _ms = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)).await?;
        self.pointer_down_pos = Some((hx, hy));
        Ok(())
    }

    pub(crate) async fn touch_up(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let res = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)).await;
        self.pointer_down_pos = None;
        let scroll_cmds = self.touch_scroll.on_pointer_active(false);
        debug_assert!(scroll_cmds.is_empty());
        res.map(|_| ())
    }

    pub(crate) async fn tap(&mut self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let t0 = Instant::now();
        Box::pin(self.uhid.tap(hx, hy))
            .await
            .map_err(|e| format!("UniversalHidServiceClient::tap failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        Ok(())
    }

    pub(crate) async fn double_tap(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        Box::pin(self.tap(pt, size)).await?;
        tokio::time::sleep(Duration::from_millis(80)).await;
        Box::pin(self.tap(pt, size)).await
    }

    pub(crate) async fn long_press(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _down_ms = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)).await?;
        tokio::time::sleep(Duration::from_millis(duration_ms.clamp(200, 5_000))).await;
        let _up_ms = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)).await?;
        Ok(())
    }

    pub(crate) async fn drag(
        &mut self,
        from: (f64, f64),
        to: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
    ) -> Result<(), String> {
        let (x1, y1) = hid_point(from, size, self.orientation);
        let (x2, y2) = hid_point(to, size, self.orientation);
        let dur = duration_ms.clamp(80, 4_000);
        let steps = ((dur / 16).clamp(6, 120)) as u32;
        let delay_ms = (dur / u64::from(steps)).max(8);
        let t0 = Instant::now();
        Box::pin(self.uhid.drag(x1, y1, x2, y2, steps, delay_ms))
            .await
            .map_err(|e| format!("UniversalHidServiceClient::drag failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        Ok(())
    }

    /// iOS left-edge swipe back gesture along the model's shared edge-back path.
    pub(crate) async fn edge_back(&mut self, size: (u32, u32)) -> Result<(), String> {
        let (from, to) = ios_edge_back_path(size);
        Box::pin(self.drag(from, to, size, 240)).await
    }

    /// Feed a Viewer wheel event through the pure [`TouchScroll`] state machine.
    pub(crate) async fn on_wheel(
        &mut self,
        event: WheelEvent,
        now: Duration,
    ) -> Result<(), String> {
        let cmds = self.touch_scroll.on_wheel(event, now);
        Box::pin(self.execute_touch_cmds(&cmds, event.screen_size)).await
    }

    /// Periodic tick lifting idle discrete-wheel contacts.
    pub(crate) async fn on_scroll_tick(
        &mut self,
        now: Duration,
        size: (u32, u32),
    ) -> Result<(), String> {
        let cmds = self.touch_scroll.on_tick(now);
        Box::pin(self.execute_touch_cmds(&cmds, size)).await
    }

    /// Lift any active pointer or synthetic scroll touch (called on release / Viewer close).
    pub(crate) async fn release_active_touches(&mut self, size: (u32, u32)) -> Result<(), String> {
        let cmds = self.touch_scroll.cancel();
        let mut first_err: Option<String> = None;
        if let Err(err) = Box::pin(self.execute_touch_cmds(&cmds, size)).await {
            first_err = Some(err);
        }
        if let Some((hx, hy)) = self.pointer_down_pos.take()
            && let Err(err) = Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)).await
            && first_err.is_none()
        {
            first_err = Some(err);
        }
        let scroll_cmds = self.touch_scroll.on_pointer_active(false);
        debug_assert!(scroll_cmds.is_empty());
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    async fn execute_touch_cmds(
        &mut self,
        cmds: &[TouchCmd],
        size: (u32, u32),
    ) -> Result<(), String> {
        for &cmd in cmds {
            match cmd {
                TouchCmd::Down(x, y) | TouchCmd::Move(x, y) => {
                    let (hx, hy) = hid_point((x, y), size, self.orientation);
                    let _ms =
                        Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)).await?;
                }
                TouchCmd::Up(x, y) => {
                    let (hx, hy) = hid_point((x, y), size, self.orientation);
                    let _ms =
                        Box::pin(self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)).await?;
                }
            }
        }
        Ok(())
    }

    /// Press and release one hardware button via `IndigoHidClient::send_button`.
    pub(crate) async fn press_button(
        &mut self,
        usage_page: u64,
        usage_code: u64,
    ) -> Result<(), String> {
        let t0 = Instant::now();
        Box::pin(
            self.indigo
                .send_button(usage_page, usage_code, ButtonState::Down),
        )
        .await
        .map_err(|e| format!("IndigoHidClient::send_button(Down) failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        tokio::time::sleep(BUTTON_HOLD_DELAY).await;
        let t1 = Instant::now();
        Box::pin(
            self.indigo
                .send_button(usage_page, usage_code, ButtonState::Up),
        )
        .await
        .map_err(|e| format!("IndigoHidClient::send_button(Up) failed: {e}"))?;
        self.metrics.record(t1.elapsed());
        Ok(())
    }

    async fn ensure_main_keyboard(&mut self) -> Result<bool, String> {
        if self
            .main_keyboard
            .as_ref()
            .is_some_and(MainKeyboardService::is_active)
        {
            return Ok(true);
        }
        match Box::pin(self.uhid.create_main_keyboard()).await {
            Ok(kb) => {
                self.main_keyboard = Some(kb);
                Ok(true)
            }
            Err(err) => {
                tracing::warn!(
                    "ios_cd {}: create_main_keyboard failed ({err}); falling back to Indigo keyboard",
                    self.udid
                );
                Ok(false)
            }
        }
    }

    /// Press and release one Keyboard/Keypad page (`0x07`) HID usage via `mainKeyboard`
    /// (falling back to `IndigoHidClient::send_keyboard` if `mainKeyboard` registration failed).
    pub(crate) async fn press_keyboard_usage(&mut self, usage: u8) -> Result<(), String> {
        let parsed = KeyboardUsage::new(u16::from(usage))
            .map_err(|e| format!("invalid keyboard HID usage 0x{usage:02X}: {e}"))?;
        if Box::pin(self.ensure_main_keyboard()).await?
            && let Some(kb) = self.main_keyboard.as_mut()
        {
            let t0 = Instant::now();
            Box::pin(self.uhid.set_main_keyboard_usages(kb, [parsed]))
                .await
                .map_err(|e| format!("mainKeyboard key down failed: {e}"))?;
            self.metrics.record(t0.elapsed());
            tokio::time::sleep(KEY_HOLD_DELAY).await;
            let t1 = Instant::now();
            Box::pin(self.uhid.set_main_keyboard_usages(kb, []))
                .await
                .map_err(|e| format!("mainKeyboard key up failed: {e}"))?;
            self.metrics.record(t1.elapsed());
            return Ok(());
        }

        let t0 = Instant::now();
        Box::pin(
            self.indigo
                .send_keyboard(u64::from(usage), ButtonState::Down),
        )
        .await
        .map_err(|e| format!("IndigoHidClient::send_keyboard(Down) failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        tokio::time::sleep(KEY_HOLD_DELAY).await;
        let t1 = Instant::now();
        Box::pin(self.indigo.send_keyboard(u64::from(usage), ButtonState::Up))
            .await
            .map_err(|e| format!("IndigoHidClient::send_keyboard(Up) failed: {e}"))?;
        self.metrics.record(t1.elapsed());
        Ok(())
    }

    /// Press a modifier + key chord (such as Cmd+V: `[0xE3, 0x19]`).
    pub(crate) async fn press_keyboard_chord(
        &mut self,
        modifier: u8,
        key: u8,
    ) -> Result<(), String> {
        let mod_usage = KeyboardUsage::new(u16::from(modifier))
            .map_err(|e| format!("invalid modifier usage 0x{modifier:02X}: {e}"))?;
        let key_usage = KeyboardUsage::new(u16::from(key))
            .map_err(|e| format!("invalid key usage 0x{key:02X}: {e}"))?;

        if Box::pin(self.ensure_main_keyboard()).await?
            && let Some(kb) = self.main_keyboard.as_mut()
        {
            let t0 = Instant::now();
            Box::pin(self.uhid.set_main_keyboard_usages(kb, [mod_usage]))
                .await
                .map_err(|e| format!("mainKeyboard modifier down failed: {e}"))?;
            self.metrics.record(t0.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
            Box::pin(
                self.uhid
                    .set_main_keyboard_usages(kb, [mod_usage, key_usage]),
            )
            .await
            .map_err(|e| format!("mainKeyboard chord down failed: {e}"))?;
            tokio::time::sleep(KEY_HOLD_DELAY).await;
            Box::pin(self.uhid.set_main_keyboard_usages(kb, [mod_usage]))
                .await
                .map_err(|e| format!("mainKeyboard key up failed: {e}"))?;
            tokio::time::sleep(Duration::from_millis(20)).await;
            Box::pin(self.uhid.set_main_keyboard_usages(kb, []))
                .await
                .map_err(|e| format!("mainKeyboard modifier up failed: {e}"))?;
            return Ok(());
        }

        Box::pin(
            self.indigo
                .send_keyboard(u64::from(modifier), ButtonState::Down),
        )
        .await
        .map_err(|e| format!("Indigo modifier down failed: {e}"))?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        Box::pin(self.indigo.send_keyboard(u64::from(key), ButtonState::Down))
            .await
            .map_err(|e| format!("Indigo key down failed: {e}"))?;
        tokio::time::sleep(KEY_HOLD_DELAY).await;
        Box::pin(self.indigo.send_keyboard(u64::from(key), ButtonState::Up))
            .await
            .map_err(|e| format!("Indigo key up failed: {e}"))?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        Box::pin(
            self.indigo
                .send_keyboard(u64::from(modifier), ButtonState::Up),
        )
        .await
        .map_err(|e| format!("Indigo modifier up failed: {e}"))?;
        Ok(())
    }

    /// Dispatch a logical [`PhoneKey`] through the model's single `CoreDevice` key table.
    pub(crate) async fn press_key(
        &mut self,
        key: PhoneKey,
        size: (u32, u32),
    ) -> Result<(), String> {
        match coredevice_key(key) {
            Some(CdKey::Button { page, usage }) => {
                Box::pin(self.press_button(u64::from(page), u64::from(usage))).await
            }
            Some(CdKey::Keyboard(usage)) => Box::pin(self.press_keyboard_usage(usage)).await,
            Some(CdKey::EdgeBack) => Box::pin(self.edge_back(size)).await,
            Some(CdKey::DoubleHome) => {
                Box::pin(self.press_button(CONSUMER_USAGE_PAGE, USAGE_HOME)).await?;
                tokio::time::sleep(DOUBLE_HOME_GAP).await;
                Box::pin(self.press_button(CONSUMER_USAGE_PAGE, USAGE_HOME)).await
            }
            None => Err(format!(
                "key '{}' is not supported on this iPhone connection (supported: home, back, power, lock, volume_up, volume_down, mute, enter, backspace, tab, escape, up, down, left, right)",
                key.as_str()
            )),
        }
    }

    /// Type text into the focused iPhone field.
    ///
    /// Pure printable ASCII goes straight through `mainKeyboard` HID keystrokes so it never
    /// touches the pasteboard or triggers iOS's "Allow Paste" privacy prompt. Non-ASCII/CJK
    /// text uses `PasteboardServiceClient` + Cmd+V without immediately clobbering the phone's
    /// pasteboard (otherwise tapping "Allow Paste" a moment later would paste stale/empty text).
    pub(crate) async fn type_text(
        &mut self,
        handle: &mut AdapterHandle,
        handshake: &mut RsdHandshake,
        text: &str,
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        if let Some(keys) = text
            .chars()
            .map(ascii_hid_usage)
            .collect::<Option<Vec<(bool, u8)>>>()
        {
            for (idx, (shift, usage)) in keys.into_iter().enumerate() {
                if idx > 0 {
                    tokio::time::sleep(ASCII_KEY_GAP).await;
                }
                if shift {
                    Box::pin(self.press_keyboard_chord(KEY_LEFT_SHIFT, usage)).await?;
                } else {
                    Box::pin(self.press_keyboard_usage(usage)).await?;
                }
            }
            return Ok(());
        }

        let mut pb: PasteboardServiceClient<Box<dyn ReadWrite>> =
            Box::pin(handshake.connect(handle))
                .await
                .map_err(|e| format!("connect PasteboardServiceClient failed: {e}"))?;

        Box::pin(pb.set_text(text, GENERAL_PASTEBOARD))
            .await
            .map_err(|e| format!("PasteboardServiceClient::set_text failed: {e}"))?;

        tokio::time::sleep(PASTE_PRE_CMD_DELAY).await;
        let paste_res = Box::pin(self.press_keyboard_chord(KEY_LEFT_GUI, KEY_V)).await;
        tokio::time::sleep(PASTE_POST_CMD_DELAY).await;

        paste_res
    }

    /// Cleanly lift any active touch and deregister `mainKeyboard` before releasing the lease.
    pub(crate) async fn shutdown(&mut self, size: (u32, u32)) {
        if let Err(err) = Box::pin(self.release_active_touches(size)).await {
            tracing::debug!(
                "ios_cd {}: release_active_touches during shutdown failed: {err}",
                self.udid
            );
        }
        if let Some(mut kb) = self.main_keyboard.take()
            && let Err(err) = Box::pin(self.uhid.remove_main_keyboard(&mut kb)).await
        {
            tracing::debug!(
                "ios_cd {}: remove_main_keyboard during shutdown failed: {err}",
                self.udid
            );
        }
    }
}

/// Capture a standalone lossless PNG screenshot via `com.apple.coredevice.screencaptureservice`.
///
/// Does NOT require a `displayservice` media lease (Fable §1a + Phase 1 U4).
pub(crate) async fn take_screenshot(
    handle: &mut AdapterHandle,
    handshake: &mut RsdHandshake,
) -> Result<Vec<u8>, String> {
    let mut sc: ScreenCaptureServiceClient<Box<dyn ReadWrite>> =
        Box::pin(handshake.connect(handle))
            .await
            .map_err(|e| format!("connect ScreenCaptureServiceClient failed: {e}"))?;
    Box::pin(sc.take_screenshot(None, ImageFormat::Png))
        .await
        .map_err(|e| format!("ScreenCaptureServiceClient::take_screenshot failed: {e}"))
}

/// Width and height from a PNG's `IHDR` chunk, when both are non-zero.
pub(crate) fn png_dims(png: &[u8]) -> Option<(u32, u32)> {
    if png.len() < 24 || &png[0..8] != b"\x89PNG\r\n\x1a\n" || &png[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    (width > 0 && height > 0).then_some((width, height))
}
