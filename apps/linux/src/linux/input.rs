//! Persistent Wayland virtual pointer & virtual keyboard input worker per Agent Display.
//!
//! Uses `zwlr_virtual_pointer_manager_v1` and `zwp_virtual_keyboard_manager_v1`
//! directly on the display's private Wayland socket — never touching the user's
//! host pointer, keyboard, clipboard, or IME.

use super::elements::Elements;
use super::keymap::{
    UnicodeBatch, build_unicode_batches, chord_to_evdev, standard_us_keymap, xkb_mod_mask,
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
use wayland_client::protocol::{wl_keyboard, wl_pointer};
use wayland_client::{Connection, EventQueue, QueueHandle};
use wayland_protocols_misc::zwp_virtual_keyboard_v1::client::zwp_virtual_keyboard_v1;
use wayland_protocols_wlr::virtual_pointer::v1::client::zwlr_virtual_pointer_v1;

#[path = "input_cmd.rs"]
mod cmd;
#[path = "input_proto.rs"]
mod proto;

pub(crate) use self::cmd::{
    Aim, Aimed, CANCEL_SLICE, CancelGuard, ControlWatch, Device, Held, InputCommand, InputOrigin,
    MouseButton, Ready, TaskCancel,
};
use self::cmd::{
    InputMessage, InputTask, clamped_hold_seconds, deliver, hand_over, sleep_cancellable,
};
use self::proto::InputRegistryState;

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
    /// `elements` hears of what goes out, and `lands` says which window a
    /// click at a point goes to.
    pub(crate) fn start(
        wayland_socket: PathBuf,
        width: u32,
        height: u32,
        paused: Arc<AtomicBool>,
        elements: Elements,
        lands: impl Fn((f64, f64), &TaskCancel<'_>) -> Option<i64> + Send + 'static,
    ) -> Result<Self> {
        Self::start_on(
            move |cursor| WaylandInputWorker::connect(&wayland_socket, width, height, cursor),
            paused,
            elements,
            lands,
        )
    }

    /// As [`Self::start`], on the device that `connect` opens on the thread.
    pub(crate) fn start_on<D: Device>(
        connect: impl FnOnce(Arc<Mutex<Option<(f64, f64)>>>) -> Result<D> + Send + 'static,
        paused: Arc<AtomicBool>,
        elements: Elements,
        lands: impl Fn((f64, f64), &TaskCancel<'_>) -> Option<i64> + Send + 'static,
    ) -> Result<Self> {
        let (tx, rx) = mpsc::channel::<InputMessage>();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<()>>(1);
        let cursor = Arc::new(Mutex::new(None));
        let cursor_worker = cursor.clone();
        let generation = Arc::new(AtomicU64::new(0));
        let paused_worker = paused.clone();
        let gen_worker = generation.clone();

        std::thread::Builder::new()
            .name("agent-screen-input".into())
            .spawn(move || {
                let mut device = match connect(cursor_worker.clone()) {
                    Ok(device) => {
                        ready_tx.send(Ok(())).ok();
                        device
                    }
                    Err(err) => {
                        ready_tx.send(Err(err)).ok();
                        return;
                    }
                };
                while let Ok(msg) = rx.recv() {
                    match msg {
                        InputMessage::ReleaseAll => device.release_held_state(),
                        InputMessage::Task(task) => {
                            let cancel = TaskCancel {
                                task: &task.cancelled,
                                paused: &paused_worker,
                                generation: &gen_worker,
                                expected_gen: task.expected_gen,
                                origin: task.origin,
                            };
                            let leaves_held = task.cmd.leaves_held();
                            let ready = task.ready.unwrap_or_else(|| Box::new(|_| Ok(())));
                            let result = cancel.check().and_then(|()| ready(&cancel));
                            let result = result.and_then(|()| {
                                let pointer = *cursor_worker.lock();
                                deliver(&mut device, task.cmd, &cancel, pointer, &elements, &lands)
                            });
                            if cancel.control_ended() {
                                device.release_held_state();
                            }
                            let reply = task.reply;
                            hand_over(&mut device, result, leaves_held, reply, &cancel, &elements);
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

    /// Watch from now on for a Takeover, or anything else that cancels input.
    pub(crate) fn watch(&self) -> ControlWatch {
        ControlWatch {
            paused: self.paused.clone(),
            generation: self.generation.clone(),
            expected_gen: self.generation.load(Ordering::Acquire),
        }
    }

    /// Execute one agent input command on the worker thread asynchronously.
    /// Dropping the future or timing out cancels this command alone, queued or running, and
    /// releases what it pressed; Takeover cancels every command and releases everything.
    pub(crate) async fn send(&self, cmd: InputCommand) -> Result<()> {
        self.send_with_origin(None, cmd, InputOrigin::Agent).await
    }

    /// As [`Self::send`], once `ready` has run on the worker thread, where no
    /// other command comes between the two. Sends nothing when it fails.
    pub(crate) async fn send_when(&self, ready: Ready, cmd: InputCommand) -> Result<()> {
        self.send_with_origin(Some(ready), cmd, InputOrigin::Agent)
            .await
    }

    /// Execute one user Viewer Pointer Portal command while Takeover is active.
    pub(crate) async fn send_portal(&self, cmd: InputCommand) -> Result<()> {
        self.send_with_origin(None, cmd, InputOrigin::UserPortal)
            .await
    }

    async fn send_with_origin(
        &self,
        ready: Option<Ready>,
        cmd: InputCommand,
        origin: InputOrigin,
    ) -> Result<()> {
        let expected_gen = self.generation.load(Ordering::Acquire);
        let paused = self.paused.load(Ordering::Acquire);
        match origin {
            InputOrigin::Agent if paused => {
                anyhow::bail!("display is in Takeover; call wait_for_control");
            }
            InputOrigin::UserPortal if !paused => {
                anyhow::bail!("Viewer Pointer Portal requires active Takeover");
            }
            _ => {}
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
                ready,
                cmd,
                reply: reply_tx,
                cancelled,
                expected_gen,
                origin,
            }))
            .map_err(|_| anyhow::anyhow!("virtual input worker stopped"))?;
        match tokio::time::timeout(timeout, reply_rx).await {
            Ok(Ok((result, take))) => {
                guard.disarmed = true;
                take.send(()).ok();
                result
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
    held: Held,
    held_key: Option<u32>,
    /// Whether the command now running put any event out.
    sent_any: bool,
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

impl Device for WaylandInputWorker {
    fn execute(&mut self, cmd: InputCommand, cancel: &TaskCancel<'_>) -> Result<()> {
        self.sent_any = false;
        self.held.begin();
        cancel.check()?;
        match cmd {
            InputCommand::Click {
                x,
                y,
                button,
                count,
                modifiers,
            } => self.do_click(x, y, button, count, modifiers, cancel),
            InputCommand::GuardedClick { .. } => {
                anyhow::bail!("a click on an element must be aimed before it goes out")
            }
            InputCommand::Move { x, y, modifiers } => {
                self.set_mods(modifiers)?;
                cancel.check()?;
                self.move_to(x, y)?;
                self.restore_mods()
            }
            InputCommand::MouseDown { x, y, modifiers } => {
                self.do_button(x, y, MouseButton::Left, true, modifiers, cancel)
            }
            InputCommand::MouseUp { x, y, modifiers } => {
                self.do_button(x, y, MouseButton::Left, false, modifiers, cancel)
            }
            InputCommand::PortalButton {
                x,
                y,
                button,
                pressed,
                modifiers,
            } => self.do_button(Some(x), Some(y), button, pressed, modifiers, cancel),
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
            InputCommand::HoldKey { chord, seconds } => {
                let hold = Duration::from_secs_f64(clamped_hold_seconds(seconds));
                self.do_chord(chord, hold, cancel)
            }
            InputCommand::TypeText { text } => self.do_type_text(&text, cancel),
        }
    }

    fn sent_any(&self) -> bool {
        self.sent_any
    }

    fn roll_back(&mut self) {
        if let Some(evdev) = self.held_key {
            self.press_key(evdev, None, false).ok();
        }
        for button in self.held.own() {
            self.press_button(button, false).ok();
        }
        self.restore_mods().ok();
    }

    fn release_held_state(&mut self) {
        self.held.keep_nothing();
        self.roll_back();
    }
}

/// Wait, or fail once cancelled. What the command holds is then rolled back.
fn pause(duration: Duration, cancel: &TaskCancel<'_>) -> Result<()> {
    if sleep_cancellable(duration, cancel) {
        anyhow::bail!("input command cancelled");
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
            held: Held::default(),
            held_key: None,
            sent_any: false,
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
        // Some compositors keep the modifiers under a new keymap, some do not.
        self.keyboard.modifiers(0, 0, 0, 0);
        self.held.mods = 0;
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
        let (px, py) = (cx.round() as u32, cy.round() as u32);
        self.sent_any = true;
        self.pointer
            .motion_absolute(self.time_ms(), px, py, self.width, self.height);
        self.pointer.frame();
        *self.cursor.lock() = Some((cx, cy));
        self.flush()
    }

    fn put_mods(&mut self, mask: u32) -> Result<()> {
        self.sent_any = true;
        self.keyboard.modifiers(mask, 0, 0, 0);
        self.held.mods = mask;
        self.flush()
    }

    /// Hold `mods`, if any, until [`Self::restore_mods`].
    fn set_mods(&mut self, mods: Modifiers) -> Result<()> {
        let mask = xkb_mod_mask(mods);
        if mask == 0 {
            return Ok(());
        }
        self.ensure_us_keymap()?;
        self.put_mods(mask)
    }

    /// Hold again only the modifiers that an earlier command left held.
    fn restore_mods(&mut self) -> Result<()> {
        match self.held.mods_to_restore() {
            Some(mask) => self.put_mods(mask),
            None => Ok(()),
        }
    }

    fn press_button(&mut self, button: MouseButton, pressed: bool) -> Result<()> {
        let state = if pressed {
            wl_pointer::ButtonState::Pressed
        } else {
            wl_pointer::ButtonState::Released
        };
        self.sent_any = true;
        self.pointer.button(self.time_ms(), button.evdev(), state);
        self.pointer.frame();
        self.held.button(button, pressed);
        self.flush()
    }

    fn press_key(&mut self, evdev: u32, mask: Option<u32>, pressed: bool) -> Result<()> {
        self.sent_any = true;
        if pressed {
            if let Some(m) = mask {
                self.keyboard.modifiers(m, 0, 0, 0);
                self.held.mods = m;
            }
            self.keyboard.key(self.time_ms(), evdev, 1);
            self.held_key = Some(evdev);
            return self.flush();
        }
        self.keyboard.key(self.time_ms(), evdev, 0);
        self.held_key = None;
        match mask.and_then(|_| self.held.mods_to_restore()) {
            Some(earlier) => self.put_mods(earlier),
            None => self.flush(),
        }
    }

    fn do_button(
        &mut self,
        x: Option<f64>,
        y: Option<f64>,
        button: MouseButton,
        pressed: bool,
        modifiers: Modifiers,
        cancel: &TaskCancel<'_>,
    ) -> Result<()> {
        if let (Some(px), Some(py)) = (x, y) {
            self.move_to(px, py)?;
        }
        cancel.check()?;
        if pressed {
            self.set_mods(modifiers)?;
            cancel.check()?;
            return self.press_button(button, true);
        }
        let released = self.press_button(button, false);
        // The modifiers went down with the button.
        self.held.kept_mods = 0;
        if self.held.mods != 0 || xkb_mod_mask(modifiers) != 0 {
            self.put_mods(0)?;
        }
        released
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
        self.set_mods(modifiers)?;
        cancel.check()?;
        self.move_to(x, y)?;
        for i in 0..count.max(1) {
            if i > 0 {
                pause(Duration::from_millis(35), cancel)?;
            }
            cancel.check()?;
            self.press_button(button, true)?;
            pause(Duration::from_millis(18), cancel)?;
            self.press_button(button, false)?;
        }
        self.restore_mods()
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
        self.set_mods(modifiers)?;
        cancel.check()?;
        self.move_to(from_x, from_y)?;
        cancel.check()?;
        self.press_button(MouseButton::Left, true)?;
        let steps = 12_u32;
        for step in 1..=steps {
            pause(Duration::from_millis(12), cancel)?;
            let t = f64::from(step) / f64::from(steps);
            let nx = from_x + (to_x - from_x) * t;
            let ny = from_y + (to_y - from_y) * t;
            self.move_to(nx, ny)?;
        }
        self.press_button(MouseButton::Left, false)?;
        self.restore_mods()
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
        self.set_mods(modifiers)?;
        cancel.check()?;
        self.move_to(x, y)?;
        cancel.check()?;
        let t = self.time_ms();
        self.sent_any = true;
        self.pointer.axis_source(wl_pointer::AxisSource::Wheel);
        // MCP uses positive delta_y for up and positive delta_x for left;
        // Wayland uses positive vertical for down and positive horizontal for right.
        for (axis, delta) in [
            (wl_pointer::Axis::VerticalScroll, -delta_y),
            (wl_pointer::Axis::HorizontalScroll, -delta_x),
        ] {
            if delta.abs() > f64::EPSILON {
                #[expect(
                    clippy::cast_possible_truncation,
                    reason = "wheel detent counts are small integers"
                )]
                let discrete = delta.round() as i32;
                self.pointer.axis_discrete(t, axis, delta * 15.0, discrete);
            }
        }
        self.pointer.frame();
        self.flush()?;
        self.restore_mods()
    }

    fn do_keys(&mut self, chords: &[KeyChord], cancel: &TaskCancel<'_>) -> Result<()> {
        for (idx, &chord) in chords.iter().enumerate() {
            if idx > 0 {
                pause(Duration::from_millis(20), cancel)?;
            }
            self.do_chord(chord, Duration::from_millis(18), cancel)?;
        }
        Ok(())
    }

    fn do_chord(&mut self, chord: KeyChord, hold: Duration, cancel: &TaskCancel<'_>) -> Result<()> {
        self.ensure_us_keymap()?;
        cancel.check()?;
        let (evdev, mask) = chord_to_evdev(chord)?;
        self.press_key(evdev, Some(mask), true)?;
        pause(hold, cancel)?;
        self.press_key(evdev, Some(mask), false)
    }

    fn do_type_text(&mut self, text: &str, cancel: &TaskCancel<'_>) -> Result<()> {
        let batches = build_unicode_batches(text);
        if batches.is_empty() {
            return Ok(());
        }
        let typed = self.type_batches(batches, cancel);
        if typed.is_err() {
            // A key comes up under the keymap it went down in.
            self.roll_back();
        }
        let restored = self.ensure_us_keymap();
        typed?;
        restored?;
        self.restore_mods()
    }

    fn type_batches(&mut self, batches: Vec<UnicodeBatch>, cancel: &TaskCancel<'_>) -> Result<()> {
        for batch in batches {
            cancel.check()?;
            self.us_keymap_active = false;
            self.install_keymap(&batch.keymap)?;
            for evdev in batch.evdev_keys {
                cancel.check()?;
                self.press_key(evdev, None, true)?;
                pause(Duration::from_millis(4), cancel)?;
                self.press_key(evdev, None, false)?;
                pause(Duration::from_millis(4), cancel)?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "input_tests.rs"]
mod tests;
