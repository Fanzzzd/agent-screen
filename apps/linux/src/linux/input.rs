//! Persistent Wayland virtual pointer & virtual keyboard input worker per Agent Display.
//!
//! Uses `zwlr_virtual_pointer_manager_v1` and `zwp_virtual_keyboard_manager_v1`
//! directly on the display's private Wayland socket — never touching the user's
//! host pointer, keyboard, clipboard, or IME.

use super::keymap::{
    self, build_unicode_batches, chord_to_evdev, standard_us_keymap, xkb_mod_mask,
};
use super::wayland_io;
use agent_screen_model::keychord::{KeyChord, Modifiers};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};
use tempfile::tempfile;
use wayland_client::protocol::{wl_callback, wl_keyboard, wl_pointer, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::{
    zwp_virtual_keyboard_manager_v1, zwp_virtual_keyboard_v1,
};
use wayland_protocols_wlr::virtual_pointer::v1::client::{
    zwlr_virtual_pointer_manager_v1, zwlr_virtual_pointer_v1,
};

#[path = "input_cmd.rs"]
mod cmd;

use self::cmd::{
    CancelGuard, InputMessage, InputTask, TaskCancel, clamped_hold_seconds, sleep_cancellable,
};
pub(crate) use self::cmd::{InputCommand, MouseButton, PreClickCheck};

/// Upper bounds preventing a stalled compositor from hanging display startup or input.
const INPUT_IO_TIMEOUT: Duration = Duration::from_secs(3);
const INPUT_STARTUP_TIMEOUT: Duration = Duration::from_secs(5);

/// Handle to send pointer and keyboard actions to one display's input worker thread.
pub(crate) struct InputHandle {
    tx: Sender<InputMessage>,
    cursor: Arc<Mutex<Option<(f64, f64)>>>,
    paused: Arc<AtomicBool>,
    generation: Arc<AtomicU64>,
}

impl InputHandle {
    /// Start the dedicated virtual input thread connected to `wayland_socket`.
    pub(crate) fn start(
        wayland_socket: PathBuf,
        width: u32,
        height: u32,
        paused: Arc<AtomicBool>,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<InputMessage>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let cursor = Arc::new(Mutex::new(None));
        let cursor_clone = cursor.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let paused_worker = paused.clone();
        let gen_worker = generation.clone();

        std::thread::Builder::new()
            .name("agent-screen-input".into())
            .spawn(move || {
                let mut worker =
                    match WaylandInputWorker::connect(&wayland_socket, width, height, cursor_clone)
                    {
                        Ok(w) => {
                            ready_tx.send(Ok(())).ok();
                            w
                        }
                        Err(err) => {
                            ready_tx.send(Err(err)).ok();
                            return;
                        }
                    };
                while let Ok(msg) = rx.recv() {
                    match msg {
                        InputMessage::ReleaseAll => {
                            worker.release_held_state();
                        }
                        InputMessage::Task(task) => {
                            let cancel = TaskCancel {
                                task: &task.cancelled,
                                paused: &paused_worker,
                                generation: &gen_worker,
                                expected_gen: task.expected_gen,
                            };
                            if cancel.is_cancelled() {
                                worker.release_held_state();
                                task.reply
                                    .send(Err(anyhow::anyhow!("input command cancelled")))
                                    .ok();
                                continue;
                            }
                            let result = worker.execute(task.cmd, &cancel);
                            if cancel.is_cancelled() {
                                worker.release_held_state();
                            }
                            task.reply.send(result).ok();
                        }
                    }
                }
            })?;

        ready_rx
            .recv_timeout(INPUT_STARTUP_TIMEOUT)
            .map_err(|err| match err {
                RecvTimeoutError::Timeout => {
                    anyhow::anyhow!("virtual input worker timed out during startup")
                }
                RecvTimeoutError::Disconnected => {
                    anyhow::anyhow!("virtual input worker exited during startup")
                }
            })??;
        Ok(Self {
            tx,
            cursor,
            paused,
            generation,
        })
    }

    /// Immediately invalidate every queued and in-flight input command and wake the
    /// worker to release any held mouse buttons or keyboard modifiers.
    pub(crate) fn cancel_all(&self) {
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.tx.send(InputMessage::ReleaseAll).ok();
    }

    /// Execute one input command on the worker thread asynchronously.
    /// Dropping the future (client disconnect), timing out, or entering Takeover cancels both
    /// queued and running commands and releases any held buttons, keys, or modifiers.
    pub(crate) async fn send(&self, cmd: InputCommand) -> Result<()> {
        let expected_gen = self.generation.load(Ordering::Acquire);
        if self.paused.load(Ordering::Acquire) {
            anyhow::bail!("display is in Takeover; call wait_for_control");
        }
        let timeout = cmd.reply_timeout();
        let (reply_tx, reply_rx) = tokio::sync::oneshot::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let mut guard = CancelGuard {
            flag: cancelled.clone(),
            disarmed: false,
        };
        self.tx
            .send(InputMessage::Task(InputTask {
                cmd,
                reply: reply_tx,
                cancelled,
                expected_gen,
            }))
            .map_err(|_| anyhow::anyhow!("virtual input worker stopped"))?;
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok(inner)) => {
                guard.disarmed = true;
                inner
            }
            Ok(Err(_)) => Err(anyhow::anyhow!("virtual input worker dropped reply")),
            Err(_) => Err(anyhow::anyhow!(
                "virtual input worker timed out waiting for compositor"
            )),
        }
    }

    pub(crate) fn cursor_position(&self) -> Option<(f64, f64)> {
        *self.cursor.lock()
    }
}

#[derive(Default)]
struct InputRegistryState {
    seat: Option<wl_seat::WlSeat>,
    pointer_mgr: Option<zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1>,
    keyboard_mgr: Option<zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1>,
    sync_done: bool,
}

impl Dispatch<wl_callback::WlCallback, ()> for InputRegistryState {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if matches!(event, wl_callback::Event::Done { .. }) {
            state.sync_done = true;
        }
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for InputRegistryState {
    fn event(
        state: &mut Self,
        reg: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        (): &(),
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name,
            interface,
            version,
        } = event
        {
            match interface.as_str() {
                "wl_seat" if state.seat.is_none() => {
                    state.seat = Some(reg.bind(name, version.min(7), qh, ()));
                }
                "zwlr_virtual_pointer_manager_v1" => {
                    state.pointer_mgr = Some(reg.bind(name, version.min(2), qh, ()));
                }
                "zwp_virtual_keyboard_manager_v1" => {
                    state.keyboard_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                }
                _ => {}
            }
        }
    }
}

macro_rules! noop_input_dispatch {
    ($($ty:ty),* $(,)?) => {
        $(
            impl Dispatch<$ty, ()> for InputRegistryState {
                fn event(
                    _: &mut Self,
                    _: &$ty,
                    _: <$ty as wayland_client::Proxy>::Event,
                    _: &(),
                    _: &Connection,
                    _: &QueueHandle<Self>,
                ) {}
            }
        )*
    };
}

noop_input_dispatch!(
    wl_seat::WlSeat,
    zwlr_virtual_pointer_manager_v1::ZwlrVirtualPointerManagerV1,
    zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    zwp_virtual_keyboard_manager_v1::ZwpVirtualKeyboardManagerV1,
    zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
);

struct WaylandInputWorker {
    conn: Connection,
    eq: EventQueue<InputRegistryState>,
    state: InputRegistryState,
    pointer: zwlr_virtual_pointer_v1::ZwlrVirtualPointerV1,
    keyboard: zwp_virtual_keyboard_v1::ZwpVirtualKeyboardV1,
    width: u32,
    height: u32,
    origin: Instant,
    cursor: Arc<Mutex<Option<(f64, f64)>>>,
    us_keymap_active: bool,
    held_buttons: u8,
    held_key: Option<u32>,
    mods_held: bool,
}

fn input_roundtrip_until(
    conn: &Connection,
    eq: &mut EventQueue<InputRegistryState>,
    qh: &QueueHandle<InputRegistryState>,
    state: &mut InputRegistryState,
    deadline: Instant,
) -> Result<()> {
    state.sync_done = false;
    let _cb = conn.display().sync(qh, ());
    while !state.sync_done {
        if Instant::now() >= deadline {
            anyhow::bail!("Wayland input roundtrip timed out");
        }
        wayland_io::dispatch_once_until(conn, eq, state, deadline, "Wayland input")?;
    }
    Ok(())
}

impl WaylandInputWorker {
    fn connect(
        wayland_socket: &PathBuf,
        width: u32,
        height: u32,
        cursor: Arc<Mutex<Option<(f64, f64)>>>,
    ) -> Result<Self> {
        let stream = UnixStream::connect(wayland_socket).with_context(|| {
            format!("connect wayland input socket {}", wayland_socket.display())
        })?;
        stream.set_read_timeout(Some(INPUT_IO_TIMEOUT)).ok();
        stream.set_write_timeout(Some(INPUT_IO_TIMEOUT)).ok();
        let deadline = Instant::now() + INPUT_IO_TIMEOUT;
        let conn = Connection::from_socket(stream)?;
        let mut eq = conn.new_event_queue();
        let qh = eq.handle();
        let mut state = InputRegistryState::default();
        let _registry = conn.display().get_registry(&qh, ());
        input_roundtrip_until(&conn, &mut eq, &qh, &mut state, deadline)?;
        input_roundtrip_until(&conn, &mut eq, &qh, &mut state, deadline)?;

        let seat = state.seat.clone().context("compositor missing wl_seat")?;
        let pointer_mgr = state
            .pointer_mgr
            .clone()
            .context("compositor missing zwlr_virtual_pointer_manager_v1")?;
        let keyboard_mgr = state
            .keyboard_mgr
            .clone()
            .context("compositor missing zwp_virtual_keyboard_manager_v1")?;

        let pointer = pointer_mgr.create_virtual_pointer(Some(&seat), &qh, ());
        let keyboard = keyboard_mgr.create_virtual_keyboard(&seat, &qh, ());

        let mut worker = Self {
            conn,
            eq,
            state,
            pointer,
            keyboard,
            width: width.max(1),
            height: height.max(1),
            origin: Instant::now(),
            cursor,
            us_keymap_active: false,
            held_buttons: 0,
            held_key: None,
            mods_held: false,
        };
        worker.ensure_us_keymap()?;
        Ok(worker)
    }

    fn time_ms(&self) -> u32 {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "Wayland event timestamps wrap modulo 2^32 milliseconds by protocol spec"
        )]
        {
            self.origin.elapsed().as_millis() as u32
        }
    }

    fn flush(&mut self) -> Result<()> {
        let qh = self.eq.handle();
        let deadline = Instant::now() + INPUT_IO_TIMEOUT;
        input_roundtrip_until(&self.conn, &mut self.eq, &qh, &mut self.state, deadline)
    }

    fn install_keymap(&mut self, text: &str) -> Result<()> {
        let mut file = tempfile()?;
        file.write_all(text.as_bytes())?;
        file.write_all(&[0])?;
        file.flush()?;
        let size = u32::try_from(text.len() + 1).context("keymap exceeds u32")?;
        self.keyboard
            .keymap(wl_keyboard::KeymapFormat::XkbV1.into(), file.as_fd(), size);
        self.flush()
    }

    fn ensure_us_keymap(&mut self) -> Result<()> {
        if !self.us_keymap_active {
            self.install_keymap(&standard_us_keymap())?;
            self.us_keymap_active = true;
        }
        Ok(())
    }

    fn move_to(&mut self, x: f64, y: f64) -> Result<()> {
        let cx = x.clamp(0.0, f64::from(self.width.saturating_sub(1)));
        let cy = y.clamp(0.0, f64::from(self.height.saturating_sub(1)));
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped coordinates fit non-negative u32 display dimensions"
        )]
        let px = cx.round() as u32;
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped coordinates fit non-negative u32 display dimensions"
        )]
        let py = cy.round() as u32;
        self.pointer
            .motion_absolute(self.time_ms(), px, py, self.width, self.height);
        self.pointer.frame();
        *self.cursor.lock() = Some((cx, cy));
        self.flush()
    }

    fn set_mods(&mut self, mods: Modifiers) -> Result<()> {
        self.ensure_us_keymap()?;
        self.keyboard.modifiers(xkb_mod_mask(mods), 0, 0, 0);
        self.mods_held = xkb_mod_mask(mods) != 0;
        self.flush()
    }

    fn clear_mods(&mut self) -> Result<()> {
        self.keyboard.modifiers(0, 0, 0, 0);
        let res = self.flush();
        if res.is_ok() {
            self.mods_held = false;
        }
        res
    }

    fn press_button(&mut self, button: MouseButton, pressed: bool) -> Result<()> {
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        self.pointer.button(self.time_ms(), button.evdev(), state);
        self.pointer.frame();
        if pressed {
            self.held_buttons |= button.bit();
        }
        let res = self.flush();
        if !pressed && res.is_ok() {
            self.held_buttons &= !button.bit();
        }
        res
    }

    fn press_key(&mut self, evdev: u32, mask: Option<u32>, pressed: bool) -> Result<()> {
        if pressed {
            if let Some(m) = mask {
                self.keyboard.modifiers(m, 0, 0, 0);
                if m != 0 {
                    self.mods_held = true;
                }
            }
            self.keyboard.key(self.time_ms(), evdev, 1);
            self.held_key = Some(evdev);
            return self.flush();
        }
        self.keyboard.key(self.time_ms(), evdev, 0);
        if mask.is_some() {
            self.keyboard.modifiers(0, 0, 0, 0);
        }
        let res = self.flush();
        if res.is_ok() {
            if self.held_key == Some(evdev) {
                self.held_key = None;
            }
            if mask.is_some() {
                self.mods_held = false;
            }
        }
        res
    }

    /// Release any key, mouse button, or keyboard modifier left held after
    /// `MouseDown`, Takeover cancellation, or a partial Wayland flush failure.
    fn release_held_state(&mut self) {
        if let Some(evdev) = self.held_key {
            self.keyboard.key(self.time_ms(), evdev, 0);
            if self.flush().is_ok() {
                self.held_key = None;
            }
        }
        for button in MouseButton::ALL {
            if self.held_buttons & button.bit() != 0 {
                self.press_button(button, false).ok();
            }
        }
        if self.mods_held {
            self.clear_mods().ok();
        }
    }

    fn execute(&mut self, cmd: InputCommand, cancel: &TaskCancel<'_>) -> Result<()> {
        if cancel.is_cancelled() {
            anyhow::bail!("input command cancelled");
        }
        match cmd {
            InputCommand::Click {
                x,
                y,
                button,
                count,
                modifiers,
            } => self.do_click(x, y, button, count, modifiers, cancel),
            InputCommand::GuardedClick {
                x,
                y,
                button,
                pre_check,
            } => {
                pre_check.run()?;
                cancel.check()?;
                self.do_click(x, y, button, 1, Modifiers::default(), cancel)
            }
            InputCommand::Move { x, y, modifiers } => {
                let has_mods = xkb_mod_mask(modifiers) != 0;
                let res = (|| -> Result<()> {
                    if has_mods {
                        self.set_mods(modifiers)?;
                    }
                    cancel.check()?;
                    self.move_to(x, y)
                })();
                if has_mods {
                    let clear_res = self.clear_mods();
                    if res.is_ok() {
                        clear_res?;
                    }
                }
                res
            }
            InputCommand::MouseDown { x, y, modifiers } => {
                let res = (|| -> Result<()> {
                    if let (Some(px), Some(py)) = (x, y) {
                        self.move_to(px, py)?;
                    }
                    cancel.check()?;
                    if xkb_mod_mask(modifiers) != 0 {
                        self.set_mods(modifiers)?;
                    }
                    cancel.check()?;
                    self.press_button(MouseButton::Left, true)
                })();
                if res.is_err() {
                    self.release_held_state();
                }
                res
            }
            InputCommand::MouseUp { x, y, modifiers } => {
                let res = (|| -> Result<()> {
                    if let (Some(px), Some(py)) = (x, y) {
                        self.move_to(px, py)?;
                    }
                    cancel.check()?;
                    self.press_button(MouseButton::Left, false)?;
                    if self.mods_held || xkb_mod_mask(modifiers) != 0 {
                        self.clear_mods()?;
                    }
                    Ok(())
                })();
                if res.is_err() {
                    self.release_held_state();
                    if xkb_mod_mask(modifiers) != 0 {
                        self.clear_mods().ok();
                    }
                }
                res
            }
            InputCommand::Drag {
                from_x,
                from_y,
                to_x,
                to_y,
                modifiers,
            } => self.do_drag(from_x, from_y, to_x, to_y, modifiers, cancel),
            InputCommand::Scroll {
                x,
                y,
                delta_x,
                delta_y,
                modifiers,
            } => self.do_scroll(x, y, delta_x, delta_y, modifiers, cancel),
            InputCommand::Key { chords } => self.do_keys(&chords, cancel),
            InputCommand::HoldKey { chord, seconds } => self.do_hold_key(chord, seconds, cancel),
            InputCommand::TypeText { text } => self.do_type_text(&text, cancel),
        }
    }

    fn do_click(
        &mut self,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        modifiers: Modifiers,
        cancel: &TaskCancel<'_>,
    ) -> Result<()> {
        let has_mods = xkb_mod_mask(modifiers) != 0;
        let result = (|| -> Result<()> {
            if has_mods {
                self.set_mods(modifiers)?;
            }
            cancel.check()?;
            self.move_to(x, y)?;
            for i in 0..count.max(1) {
                if i > 0 && sleep_cancellable(Duration::from_millis(35), cancel) {
                    anyhow::bail!("input command cancelled");
                }
                cancel.check()?;
                let down_res = self.press_button(button, true);
                let was_cancelled =
                    down_res.is_ok() && sleep_cancellable(Duration::from_millis(18), cancel);
                let release_res = self.press_button(button, false);
                down_res?;
                if was_cancelled {
                    anyhow::bail!("input command cancelled");
                }
                release_res?;
            }
            Ok(())
        })();
        if has_mods {
            let clear_res = self.clear_mods();
            if result.is_ok() {
                clear_res?;
            }
        }
        result
    }

    fn do_drag(
        &mut self,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        modifiers: Modifiers,
        cancel: &TaskCancel<'_>,
    ) -> Result<()> {
        let has_mods = xkb_mod_mask(modifiers) != 0;
        let result = (|| -> Result<()> {
            if has_mods {
                self.set_mods(modifiers)?;
            }
            cancel.check()?;
            self.move_to(from_x, from_y)?;
            cancel.check()?;
            let mut step_result = self.press_button(MouseButton::Left, true);
            if step_result.is_ok() {
                let steps = 12_u32;
                for step in 1..=steps {
                    if sleep_cancellable(Duration::from_millis(12), cancel) {
                        step_result = Err(anyhow::anyhow!("input command cancelled"));
                        break;
                    }
                    let t = f64::from(step) / f64::from(steps);
                    let nx = from_x + (to_x - from_x) * t;
                    let ny = from_y + (to_y - from_y) * t;
                    if let Err(err) = self.move_to(nx, ny) {
                        step_result = Err(err);
                        break;
                    }
                }
            }
            let release_res = self.press_button(MouseButton::Left, false);
            step_result?;
            release_res
        })();
        if has_mods {
            let clear_res = self.clear_mods();
            if result.is_ok() {
                clear_res?;
            }
        }
        result
    }

    fn do_scroll(
        &mut self,
        x: f64,
        y: f64,
        delta_x: f64,
        delta_y: f64,
        modifiers: Modifiers,
        cancel: &TaskCancel<'_>,
    ) -> Result<()> {
        let has_mods = xkb_mod_mask(modifiers) != 0;
        let result = (|| -> Result<()> {
            if has_mods {
                self.set_mods(modifiers)?;
            }
            cancel.check()?;
            self.move_to(x, y)?;
            cancel.check()?;
            let t = self.time_ms();
            self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
            // MCP uses positive delta_y for up and positive delta_x for left;
            // Wayland uses positive vertical for down and positive horizontal for right.
            if delta_y.abs() > f64::EPSILON {
                let value = -delta_y * 15.0;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "wheel detent counts are small integers"
                )]
                let discrete = (-delta_y).round() as i32;
                self.pointer
                    .axis_discrete(t, wl_pointer::Axis::VerticalScroll, value, discrete);
            }
            if delta_x.abs() > f64::EPSILON {
                let value = -delta_x * 15.0;
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "wheel detent counts are small integers"
                )]
                let discrete = (-delta_x).round() as i32;
                self.pointer
                    .axis_discrete(t, wl_pointer::Axis::HorizontalScroll, value, discrete);
            }
            self.pointer.frame();
            self.flush()
        })();
        if has_mods {
            let clear_res = self.clear_mods();
            if result.is_ok() {
                clear_res?;
            }
        }
        result
    }

    fn do_keys(&mut self, chords: &[KeyChord], cancel: &TaskCancel<'_>) -> Result<()> {
        self.ensure_us_keymap()?;
        for (idx, &chord) in chords.iter().enumerate() {
            if idx > 0 && sleep_cancellable(Duration::from_millis(20), cancel) {
                anyhow::bail!("input command cancelled");
            }
            cancel.check()?;
            let (evdev, mask) = chord_to_evdev(chord)?;
            let down_res = self.press_key(evdev, Some(mask), true);
            let was_cancelled =
                down_res.is_ok() && sleep_cancellable(Duration::from_millis(18), cancel);
            let release_res = self.press_key(evdev, Some(mask), false);
            down_res?;
            if was_cancelled {
                anyhow::bail!("input command cancelled");
            }
            release_res?;
        }
        Ok(())
    }

    fn do_hold_key(
        &mut self,
        chord: KeyChord,
        seconds: f64,
        cancel: &TaskCancel<'_>,
    ) -> Result<()> {
        self.ensure_us_keymap()?;
        cancel.check()?;
        let (evdev, mask) = chord_to_evdev(chord)?;
        let down_res = self.press_key(evdev, Some(mask), true);
        let hold = Duration::from_secs_f64(clamped_hold_seconds(seconds));
        let was_cancelled = down_res.is_ok() && sleep_cancellable(hold, cancel);
        let release_res = self.press_key(evdev, Some(mask), false);
        down_res?;
        if was_cancelled {
            anyhow::bail!("input command cancelled");
        }
        release_res
    }

    fn do_type_text(&mut self, text: &str, cancel: &TaskCancel<'_>) -> Result<()> {
        let batches = build_unicode_batches(text);
        if batches.is_empty() {
            return Ok(());
        }
        let result = (|| -> Result<()> {
            for batch in batches {
                cancel.check()?;
                self.us_keymap_active = false;
                self.install_keymap(&batch.keymap)?;
                self.keyboard.modifiers(0, 0, 0, 0);
                for evdev in batch.evdev_keys {
                    cancel.check()?;
                    let down_res = self.press_key(evdev, None, true);
                    let cancelled_down =
                        down_res.is_ok() && sleep_cancellable(Duration::from_millis(4), cancel);
                    let release_res = self.press_key(evdev, None, false);
                    down_res?;
                    if cancelled_down {
                        anyhow::bail!("input command cancelled");
                    }
                    release_res?;
                    if sleep_cancellable(Duration::from_millis(4), cancel) {
                        anyhow::bail!("input command cancelled");
                    }
                }
            }
            Ok(())
        })();
        let restore_res = self.ensure_us_keymap();
        // Avoid unused import warning for keymap helpers.
        let _ = keymap::MOD_SHIFT;
        result?;
        restore_res
    }
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
