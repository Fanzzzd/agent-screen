//! Peek as the shell holds it: its panel, whether it shows, the hover and slide that move it, and its open and close intent.

use super::peek::{peek_activation, peek_outside_press, peek_timer_effect};
use crate::mac::native::Native;
use crate::ui::peek::Peek;
use agent_screen_model::peek::{self as intent, Effect, Intent, Pointer, Timer};
use gpui::WindowHandle;
use objc2::rc::Retained;
use objc2_app_kit::NSWindow;
use objc2_foundation::NSRect;
use std::cell::Cell;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// How long hover is ignored after displays moved the screens under the pointer.
const SETTLE: Duration = Duration::from_millis(1200);

pub(super) struct PeekState {
    window: Option<(WindowHandle<Peek>, Retained<NSWindow>)>,
    shown: bool,
    intent: Intent,
    clock: Instant,
    timer: Option<Timer>,
    /// Cancels a queued native show without cancelling a visible resize.
    native_generation: Rc<Cell<u64>>,
    /// Peek's card while it slides: where it ends, and which slide.
    slide_card: Option<NSRect>,
    slides: u64,
    /// Hover as AppKit and GPUI report it. An exit can go unreported (Peek
    /// ordered out under the pointer, a menu tracking), so Peek decides to
    /// stay by where the pointer is.
    over_icon: bool,
    over_card: bool,
    /// Which showing or hiding is the latest, and which pointer watch.
    generation: u64,
    watch_generation: u64,
    /// Counts Peek's reminders of where an app's windows are.
    remind_seq: u64,
    /// No hover Peek until then: the pointer is still on its way.
    settle_until: Option<Instant>,
}

impl PeekState {
    pub(super) fn new() -> Self {
        Self {
            window: None,
            shown: false,
            intent: Intent::default(),
            clock: Instant::now(),
            timer: None,
            native_generation: Rc::new(Cell::new(0)),
            slide_card: None,
            slides: 0,
            over_icon: false,
            over_card: false,
            generation: 0,
            watch_generation: 0,
            remind_seq: 0,
            settle_until: None,
        }
    }

    // The panel.

    pub(super) fn attach(&mut self, handle: WindowHandle<Peek>, panel: Retained<NSWindow>) {
        self.window = Some((handle, panel));
    }

    pub(super) fn handle(&self) -> Option<&WindowHandle<Peek>> {
        self.window.as_ref().map(|(handle, _)| handle)
    }

    pub(super) fn panel(&self) -> Option<&Retained<NSWindow>> {
        self.window.as_ref().map(|(_, panel)| panel)
    }

    pub(super) fn window(&self) -> Option<(WindowHandle<Peek>, Retained<NSWindow>)> {
        self.window.clone()
    }

    /// Peek's panel went with its window: nothing of it shows or waits now.
    pub(super) fn detach(&mut self) {
        self.cancel_intent();
        self.cancel_native_show();
        self.generation += 1;
        self.watch_generation += 1;
        self.shown = false;
        self.over_card = false;
        self.window = None;
    }

    pub(super) fn shown(&self) -> bool {
        self.shown
    }

    pub(super) fn mark_shown(&mut self) {
        self.shown = true;
    }

    /// Whether Peek was shown, which it no longer is.
    pub(super) fn mark_hidden(&mut self) -> bool {
        std::mem::replace(&mut self.shown, false)
    }

    /// A new showing or hiding: the number later checks use to see whether
    /// another came meanwhile.
    pub(super) fn bump(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub(super) fn is_latest(&self, generation: u64) -> bool {
        self.generation == generation
    }

    /// Arm a native show queued for later: the returned check says whether
    /// nothing cancelled it meanwhile.
    pub(super) fn arm_native_show(&self) -> impl Fn() -> bool + use<> {
        let guard = Rc::clone(&self.native_generation);
        guard.set(guard.get().wrapping_add(1));
        let armed = guard.get();
        move || guard.get() == armed
    }

    pub(super) fn cancel_native_show(&self) {
        self.native_generation
            .set(self.native_generation.get().wrapping_add(1));
    }

    pub(super) fn begin_watch(&mut self) -> u64 {
        self.watch_generation += 1;
        self.watch_generation
    }

    /// Whether pointer watch `generation` still has Peek on screen to watch.
    pub(super) fn is_watching(&self, generation: u64) -> bool {
        self.watch_generation == generation && self.shown
    }

    /// The next number for a reminder of where an app's windows are.
    pub(super) fn next_reminder(&mut self) -> u64 {
        self.remind_seq += 1;
        self.remind_seq
    }

    // The slide of the card when a tile grows in or shrinks out.

    /// A slide from `from` to `to` begins, taking up where a slide still
    /// going stands: its start and its number.
    pub(super) fn begin_slide(&mut self, from: NSRect, to: NSRect) -> (NSRect, u64) {
        let from = self.slide_card.unwrap_or(from);
        self.slides += 1;
        self.slide_card = Some(to);
        (from, self.slides)
    }

    /// Slide `generation` ends, if it is still the latest and Peek shows.
    pub(super) fn end_slide(&mut self, generation: u64) -> bool {
        let current = self.slides == generation && self.shown;
        if current {
            self.slide_card = None;
        }
        current
    }

    /// A slide going stops where it is.
    pub(super) fn cancel_slide(&mut self) {
        self.slides += 1;
        self.slide_card = None;
    }

    // Hover, and the intent that follows it.

    pub(super) fn now(&self) -> u64 {
        u64::try_from(self.clock.elapsed().as_millis()).unwrap_or(u64::MAX)
    }

    /// Whether the icon was newly entered.
    pub(super) fn hover_icon(&mut self, over: bool) -> bool {
        let entered = over && !self.over_icon;
        self.over_icon = over;
        entered
    }

    pub(super) fn hover_card(&mut self, over: bool) {
        self.over_card = over;
    }

    /// The hover as reported, for tests on a stage away from the real pointer.
    pub(super) fn reported_pointer(&self) -> Pointer {
        Pointer {
            icon: self.over_icon,
            peek: self.over_card,
        }
    }

    pub(super) fn settle(&mut self) {
        self.settle_until = Some(Instant::now() + SETTLE);
    }

    pub(super) fn settling(&self) -> bool {
        self.settle_until.is_some_and(|t| t > Instant::now())
    }

    pub(super) fn stop(&mut self) {
        self.intent.stop();
    }

    pub(super) fn stopped(&self) -> bool {
        self.intent.stopped()
    }

    pub(super) fn closed(&self) -> bool {
        self.intent.mode() == intent::Mode::Closed
    }

    /// Hold Peek open, as a click holds it.
    pub(super) fn pin(&mut self) -> Effect {
        self.intent.pin()
    }

    /// The button went up away from the icon.
    pub(super) fn release(&mut self) {
        self.intent.release(false);
    }

    pub(super) fn track(&mut self, pointer: Pointer) {
        self.intent
            .pointer(pointer, self.now(), intent::Timing::default());
    }

    pub(super) fn activate(&mut self, event: &Native, pointer: Pointer) -> Effect {
        let now = self.now();
        peek_activation(&mut self.intent, event, pointer, now)
    }

    pub(super) fn press_outside(&mut self, pointer: Pointer, hit: Pointer) -> Effect {
        let now = self.now();
        peek_outside_press(&mut self.intent, pointer, hit, now)
    }

    pub(super) fn remind(&mut self) -> Effect {
        self.intent.remind(self.now(), intent::REMIND_MS)
    }

    /// Peek would not show: forget the show and the timer that asked for it.
    pub(super) fn cancel_intent(&mut self) {
        self.intent.dismiss();
        self.timer = None;
    }

    pub(super) fn cancel_timer(&mut self) {
        self.intent.cancel_timer();
    }

    /// The timer the intent wants, when it is not the one already set.
    pub(super) fn next_timer(&mut self) -> Option<Timer> {
        let pending = self.intent.pending();
        if pending == self.timer {
            return None;
        }
        self.timer = pending;
        pending
    }

    /// How long until `timer` is due.
    pub(super) fn due_in(&self, timer: Timer) -> Duration {
        Duration::from_millis(timer.due_ms.saturating_sub(self.now()))
    }

    /// `timer` went off: it is no longer the one set.
    pub(super) fn expire(&mut self, timer: Timer) {
        if self.timer == Some(timer) {
            self.timer = None;
        }
    }

    pub(super) fn fire(&mut self, timer: Timer, pointer: Pointer, allowed: bool) -> Effect {
        let now = self.now();
        peek_timer_effect(&mut self.intent, timer, pointer, now, allowed)
    }
}
