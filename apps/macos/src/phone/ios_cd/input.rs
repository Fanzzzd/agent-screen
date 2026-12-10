//! CoreDevice real-time HID pointer, synthetic touch scroll, verified Consumer `0x0C`
//! hardware buttons, `mainKeyboard` keys, pasteboard text entry (never touching Mac
//! clipboard), and standalone `ScreenCaptureServiceClient` PNG capture.

use agent_screen_model::ios_coredevice::{ScreenOrientation, hid_point};
use agent_screen_model::phone::PhoneKey;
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

// Phase 1 verified Consumer Usage Page (0x0C) hardware buttons.
const CONSUMER_USAGE_PAGE: u64 = 0x0C;
const USAGE_HOME: u64 = 0x40;
const USAGE_POWER_LOCK: u64 = 0x30;
const USAGE_VOLUME_UP: u64 = 0xE9;
const USAGE_VOLUME_DOWN: u64 = 0xEA;
const USAGE_MUTE: u64 = 0xE2;

// HID Keyboard/Keypad Page (0x07) usages.
const KEY_ENTER: u8 = 0x28;
const KEY_ESCAPE: u8 = 0x29;
const KEY_BACKSPACE: u8 = 0x2A;
const KEY_TAB: u8 = 0x2B;
const KEY_RIGHT: u8 = 0x4F;
const KEY_LEFT: u8 = 0x50;
const KEY_DOWN: u8 = 0x51;
const KEY_UP: u8 = 0x52;
const KEY_V: u8 = 0x19;
const KEY_LEFT_GUI: u8 = 0xE3;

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
        percentile_slice(self.recent_ms.as_slices(), 0.95)
    }

    #[allow(dead_code)] // Available for telemetry/diagnostics.
    pub(crate) fn p50_ms(&self) -> f64 {
        percentile_slice(self.recent_ms.as_slices(), 0.50)
    }
}

fn percentile_slice(slices: (&[f64], &[f64]), p: f64) -> f64 {
    let len = slices.0.len() + slices.1.len();
    if len == 0 {
        return 0.0;
    }
    let mut sorted = Vec::with_capacity(len);
    sorted.extend_from_slice(slices.0);
    sorted.extend_from_slice(slices.1);
    sorted.sort_by(|a, b| a.total_cmp(b));
    let idx = ((sorted.len() as f64 - 1.0) * p).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

/// CoreDevice HID input controller bound to an active `displayservice` lease.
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
            handshake
                .connect(handle)
                .await
                .map_err(|e| format!("connect UniversalHidServiceClient failed: {e}"))?;
        let indigo: IndigoHidClient<Box<dyn ReadWrite>> = handshake
            .connect(handle)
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
        let surfaces = self
            .uhid
            .list_connected_services()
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
        self.uhid
            .send_touchscreen(state, x, y, None)
            .await
            .map_err(|e| format!("send_touchscreen failed: {e}"))?;
        let elapsed = t0.elapsed();
        self.metrics.record(elapsed);
        Ok(elapsed.as_secs_f64() * 1000.0)
    }

    /// Send a zero-contact multitouch frame (safe probe for `--no-swipe` gate runs).
    pub(crate) async fn send_empty_multitouch(&mut self) -> Result<f64, String> {
        let t0 = Instant::now();
        self.uhid
            .send_multitouch(&[], None)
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
        self.execute_touch_cmds(&scroll_lifts, size).await?;

        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _ms = self
            .send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)
            .await?;
        self.pointer_down_pos = Some((hx, hy));
        Ok(())
    }

    pub(crate) async fn touch_move(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _ms = self
            .send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)
            .await?;
        self.pointer_down_pos = Some((hx, hy));
        Ok(())
    }

    pub(crate) async fn touch_up(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let res = self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy).await;
        self.pointer_down_pos = None;
        let scroll_cmds = self.touch_scroll.on_pointer_active(false);
        debug_assert!(scroll_cmds.is_empty());
        res.map(|_| ())
    }

    pub(crate) async fn tap(&mut self, pt: (f64, f64), size: (u32, u32)) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let t0 = Instant::now();
        self.uhid
            .tap(hx, hy)
            .await
            .map_err(|e| format!("UniversalHidServiceClient::tap failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        Ok(())
    }

    #[allow(dead_code)] // Wired by Phase 3a IosCoreDeviceDriver.
    pub(crate) async fn double_tap(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
    ) -> Result<(), String> {
        self.tap(pt, size).await?;
        tokio::time::sleep(Duration::from_millis(80)).await;
        self.tap(pt, size).await
    }

    #[allow(dead_code)] // Wired by Phase 3a IosCoreDeviceDriver.
    pub(crate) async fn long_press(
        &mut self,
        pt: (f64, f64),
        size: (u32, u32),
        duration_ms: u64,
    ) -> Result<(), String> {
        let (hx, hy) = hid_point(pt, size, self.orientation);
        let _down_ms = self
            .send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)
            .await?;
        tokio::time::sleep(Duration::from_millis(duration_ms.clamp(200, 5_000))).await;
        let _up_ms = self
            .send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)
            .await?;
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
        self.uhid
            .drag(x1, y1, x2, y2, steps, delay_ms)
            .await
            .map_err(|e| format!("UniversalHidServiceClient::drag failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        Ok(())
    }

    /// iOS left-edge swipe back gesture (`0.02 -> 0.55` across vertical midpoint).
    pub(crate) async fn edge_back(&mut self, size: (u32, u32)) -> Result<(), String> {
        let w = size.0.max(1) as f64;
        let h = size.1.max(1) as f64;
        self.drag((w * 0.02, h * 0.50), (w * 0.55, h * 0.50), size, 240)
            .await
    }

    /// Feed a Viewer wheel event through the pure [`TouchScroll`] state machine.
    pub(crate) async fn on_wheel(
        &mut self,
        event: WheelEvent,
        now: Duration,
    ) -> Result<(), String> {
        let cmds = self.touch_scroll.on_wheel(event, now);
        self.execute_touch_cmds(&cmds, event.screen_size).await
    }

    /// Periodic tick lifting idle discrete-wheel contacts.
    pub(crate) async fn on_scroll_tick(
        &mut self,
        now: Duration,
        size: (u32, u32),
    ) -> Result<(), String> {
        let cmds = self.touch_scroll.on_tick(now);
        self.execute_touch_cmds(&cmds, size).await
    }

    /// Lift any active pointer or synthetic scroll touch (called on release / Viewer close).
    pub(crate) async fn release_active_touches(&mut self, size: (u32, u32)) -> Result<(), String> {
        let cmds = self.touch_scroll.cancel();
        let mut first_err: Option<String> = None;
        if let Err(err) = self.execute_touch_cmds(&cmds, size).await {
            first_err = Some(err);
        }
        if let Some((hx, hy)) = self.pointer_down_pos.take()
            && let Err(err) = self.send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy).await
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
                    let _ms = self
                        .send_raw_touch(TOUCHSCREEN_STATE_CONTACT, hx, hy)
                        .await?;
                }
                TouchCmd::Up(x, y) => {
                    let (hx, hy) = hid_point((x, y), size, self.orientation);
                    let _ms = self
                        .send_raw_touch(TOUCHSCREEN_STATE_RELEASE, hx, hy)
                        .await?;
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
        self.indigo
            .send_button(usage_page, usage_code, ButtonState::Down)
            .await
            .map_err(|e| format!("IndigoHidClient::send_button(Down) failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        tokio::time::sleep(BUTTON_HOLD_DELAY).await;
        let t1 = Instant::now();
        self.indigo
            .send_button(usage_page, usage_code, ButtonState::Up)
            .await
            .map_err(|e| format!("IndigoHidClient::send_button(Up) failed: {e}"))?;
        self.metrics.record(t1.elapsed());
        Ok(())
    }

    async fn ensure_main_keyboard(&mut self) -> Result<bool, String> {
        if self.main_keyboard.as_ref().is_some_and(|kb| kb.is_active()) {
            return Ok(true);
        }
        match self.uhid.create_main_keyboard().await {
            Ok(kb) => {
                self.main_keyboard = Some(kb);
                Ok(true)
            }
            Err(err) => {
                log::warn!(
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
        if self.ensure_main_keyboard().await?
            && let Some(kb) = self.main_keyboard.as_mut()
        {
            let t0 = Instant::now();
            self.uhid
                .set_main_keyboard_usages(kb, [parsed])
                .await
                .map_err(|e| format!("mainKeyboard key down failed: {e}"))?;
            self.metrics.record(t0.elapsed());
            tokio::time::sleep(KEY_HOLD_DELAY).await;
            let t1 = Instant::now();
            self.uhid
                .set_main_keyboard_usages(kb, [])
                .await
                .map_err(|e| format!("mainKeyboard key up failed: {e}"))?;
            self.metrics.record(t1.elapsed());
            return Ok(());
        }

        let t0 = Instant::now();
        self.indigo
            .send_keyboard(u64::from(usage), ButtonState::Down)
            .await
            .map_err(|e| format!("IndigoHidClient::send_keyboard(Down) failed: {e}"))?;
        self.metrics.record(t0.elapsed());
        tokio::time::sleep(KEY_HOLD_DELAY).await;
        let t1 = Instant::now();
        self.indigo
            .send_keyboard(u64::from(usage), ButtonState::Up)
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

        if self.ensure_main_keyboard().await?
            && let Some(kb) = self.main_keyboard.as_mut()
        {
            let t0 = Instant::now();
            self.uhid
                .set_main_keyboard_usages(kb, [mod_usage])
                .await
                .map_err(|e| format!("mainKeyboard modifier down failed: {e}"))?;
            self.metrics.record(t0.elapsed());
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.uhid
                .set_main_keyboard_usages(kb, [mod_usage, key_usage])
                .await
                .map_err(|e| format!("mainKeyboard chord down failed: {e}"))?;
            tokio::time::sleep(KEY_HOLD_DELAY).await;
            self.uhid
                .set_main_keyboard_usages(kb, [mod_usage])
                .await
                .map_err(|e| format!("mainKeyboard key up failed: {e}"))?;
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.uhid
                .set_main_keyboard_usages(kb, [])
                .await
                .map_err(|e| format!("mainKeyboard modifier up failed: {e}"))?;
            return Ok(());
        }

        self.indigo
            .send_keyboard(u64::from(modifier), ButtonState::Down)
            .await
            .map_err(|e| format!("Indigo modifier down failed: {e}"))?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.indigo
            .send_keyboard(u64::from(key), ButtonState::Down)
            .await
            .map_err(|e| format!("Indigo key down failed: {e}"))?;
        tokio::time::sleep(KEY_HOLD_DELAY).await;
        self.indigo
            .send_keyboard(u64::from(key), ButtonState::Up)
            .await
            .map_err(|e| format!("Indigo key up failed: {e}"))?;
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.indigo
            .send_keyboard(u64::from(modifier), ButtonState::Up)
            .await
            .map_err(|e| format!("Indigo modifier up failed: {e}"))?;
        Ok(())
    }

    /// Dispatch a logical [`PhoneKey`] using Phase 1 verified mappings.
    pub(crate) async fn press_key(
        &mut self,
        key: PhoneKey,
        size: (u32, u32),
    ) -> Result<(), String> {
        match key {
            PhoneKey::Home => self.press_button(CONSUMER_USAGE_PAGE, USAGE_HOME).await,
            PhoneKey::Power | PhoneKey::Lock => {
                self.press_button(CONSUMER_USAGE_PAGE, USAGE_POWER_LOCK)
                    .await
            }
            PhoneKey::VolumeUp => {
                self.press_button(CONSUMER_USAGE_PAGE, USAGE_VOLUME_UP)
                    .await
            }
            PhoneKey::VolumeDown => {
                self.press_button(CONSUMER_USAGE_PAGE, USAGE_VOLUME_DOWN)
                    .await
            }
            PhoneKey::Mute => self.press_button(CONSUMER_USAGE_PAGE, USAGE_MUTE).await,
            PhoneKey::Enter => self.press_keyboard_usage(KEY_ENTER).await,
            PhoneKey::Backspace => self.press_keyboard_usage(KEY_BACKSPACE).await,
            PhoneKey::Tab => self.press_keyboard_usage(KEY_TAB).await,
            PhoneKey::Escape => self.press_keyboard_usage(KEY_ESCAPE).await,
            PhoneKey::Right => self.press_keyboard_usage(KEY_RIGHT).await,
            PhoneKey::Left => self.press_keyboard_usage(KEY_LEFT).await,
            PhoneKey::Down => self.press_keyboard_usage(KEY_DOWN).await,
            PhoneKey::Up => self.press_keyboard_usage(KEY_UP).await,
            PhoneKey::Back => self.edge_back(size).await,
            other => Err(format!(
                "key '{}' is not supported on CoreDevice USB (supported: home, back, power, lock, volume_up, volume_down, mute, enter, backspace, tab, escape, up, down, left, right)",
                other.as_str()
            )),
        }
    }

    /// Type arbitrary UTF-8/CJK text by writing the iPhone's pasteboard via
    /// `PasteboardServiceClient`, sending Cmd+V over HID, and immediately restoring
    /// the phone's prior pasteboard. Never touches the Mac's `NSPasteboard`.
    pub(crate) async fn type_text(
        &mut self,
        handle: &mut AdapterHandle,
        handshake: &mut RsdHandshake,
        text: &str,
    ) -> Result<(), String> {
        if text.is_empty() {
            return Ok(());
        }
        let mut pb: PasteboardServiceClient<Box<dyn ReadWrite>> =
            handshake
                .connect(handle)
                .await
                .map_err(|e| format!("connect PasteboardServiceClient failed: {e}"))?;

        let previous = match pb.get(GENERAL_PASTEBOARD).await {
            Ok(snap) => snap.text(),
            Err(err) => {
                log::debug!(
                    "ios_cd {}: could not read prior phone pasteboard before typing: {err}",
                    self.udid
                );
                None
            }
        };

        pb.set_text(text, GENERAL_PASTEBOARD)
            .await
            .map_err(|e| format!("PasteboardServiceClient::set_text failed: {e}"))?;

        tokio::time::sleep(PASTE_PRE_CMD_DELAY).await;
        let paste_res = self.press_keyboard_chord(KEY_LEFT_GUI, KEY_V).await;
        tokio::time::sleep(PASTE_POST_CMD_DELAY).await;

        let restore_text = previous.as_deref().unwrap_or("");
        if let Err(err) = pb.set_text(restore_text, GENERAL_PASTEBOARD).await {
            log::warn!(
                "ios_cd {}: failed to restore phone pasteboard after typing: {err}",
                self.udid
            );
        }

        paste_res
    }

    /// Cleanly lift any active touch and deregister `mainKeyboard` before releasing the lease.
    pub(crate) async fn shutdown(&mut self, size: (u32, u32)) {
        if let Err(err) = self.release_active_touches(size).await {
            log::debug!(
                "ios_cd {}: release_active_touches during shutdown failed: {err}",
                self.udid
            );
        }
        if let Some(mut kb) = self.main_keyboard.take()
            && let Err(err) = self.uhid.remove_main_keyboard(&mut kb).await
        {
            log::debug!(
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
    let mut sc: ScreenCaptureServiceClient<Box<dyn ReadWrite>> = handshake
        .connect(handle)
        .await
        .map_err(|e| format!("connect ScreenCaptureServiceClient failed: {e}"))?;
    sc.take_screenshot(None, ImageFormat::Png)
        .await
        .map_err(|e| format!("ScreenCaptureServiceClient::take_screenshot failed: {e}"))
}
