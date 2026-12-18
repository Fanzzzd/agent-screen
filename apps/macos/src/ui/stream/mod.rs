//! Live frames of Agent Displays for any number of views. Each display gets
//! at most one capture stream, running at the highest frame rate any view
//! asked for, and only while some view wants it.

mod capture;
mod plan;
#[cfg(test)]
mod tests;
mod wake_gate;

use crate::mac::capture::Latest;
use crate::model::DisplayId;
use capture::Wake;
use futures::StreamExt;
use futures::channel::mpsc;
use gpui::{App, AppContext, AsyncApp, Context, Entity, EventEmitter};
use objc2_core_foundation::CFRetained;
use objc2_core_video::CVPixelBuffer;
use plan::{Stream, WantPlan, backoff, grows, is_ui_subscriber};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// A display has a new frame.
pub(crate) struct NewFrame(pub DisplayId);

thread_local! {
    static GLOBAL: std::cell::RefCell<Option<gpui::WeakEntity<Streams>>> =
        const { std::cell::RefCell::new(None) };
}

/// The app's streams, for the control socket's settle wait.
pub(crate) fn global() -> Option<Entity<Streams>> {
    GLOBAL.with(|g| g.borrow().as_ref().and_then(gpui::WeakEntity::upgrade))
}

pub(crate) struct Streams {
    active: HashMap<DisplayId, Stream>,
    frames: HashMap<DisplayId, CFRetained<CVPixelBuffer>>,
    wake: mpsc::UnboundedSender<DisplayId>,
    /// A capture, by display and serial, needs starting again.
    broken: mpsc::UnboundedSender<(DisplayId, u64)>,
}

impl EventEmitter<NewFrame> for Streams {}

impl Streams {
    pub(crate) fn new(cx: &mut App) -> Entity<Self> {
        let (wake, mut woken) = mpsc::unbounded::<DisplayId>();
        let (broken, mut breaks) = mpsc::unbounded::<(DisplayId, u64)>();
        let entity = cx.new(|_| Self {
            active: HashMap::new(),
            frames: HashMap::new(),
            wake,
            broken,
        });
        let weak = entity.downgrade();
        GLOBAL.with(|g| *g.borrow_mut() = Some(weak.clone()));
        // Frames arrive on ScreenCaptureKit's queue; hand the newest to views.
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Some(id) = woken.next().await {
                let Some(this) = weak.upgrade() else { break };
                this.update(cx, |streams, cx| {
                    let Some(stream) = streams.active.get_mut(&id) else {
                        return;
                    };
                    // Clear before `take()` so any frame arriving concurrently
                    // queues another wake rather than being missed.
                    stream.wake_pending.store(false, Ordering::SeqCst);
                    let from = stream.latest.from.load(Ordering::Relaxed);
                    if let Some(frame) = stream.latest.take() {
                        // Only the current capture's frame shows that it
                        // works: the one it replaced may still deliver.
                        if stream.capture.as_ref().is_some_and(|c| c.serial() == from) {
                            stream.breaks = 0;
                        }
                        streams.frames.insert(id, frame);
                        cx.emit(NewFrame(id));
                    }
                });
            }
        })
        .detach();
        // A stream that shows another screen keeps doing so: ScreenCaptureKit
        // can mix displays up after an unlock or another display change,
        // and the change notification may have come before its first wrong
        // frame. It starts again as soon as it says so.
        let weak = entity.downgrade();
        cx.spawn(async move |cx: &mut AsyncApp| {
            while let Some((id, serial)) = breaks.next().await {
                let Some(this) = weak.upgrade() else { break };
                this.update(cx, |streams, cx| streams.repair(id, serial, cx));
            }
        })
        .detach();
        entity
    }

    /// The display's latest frame and change count, to watch off the main
    /// thread.
    pub(crate) fn latest(&self, id: DisplayId) -> Option<Arc<Latest>> {
        self.active.get(&id).map(|s| s.latest.clone())
    }

    /// Leave out of every running capture the status items that appeared
    /// since it started. Lists shareable content off the main thread.
    pub(crate) fn refresh_filters(&self, cx: &mut Context<Self>) {
        for (&id, stream) in &self.active {
            if let Some(capture) = stream.capture.clone() {
                cx.background_spawn(async move { capture.refresh_filter(id) })
                    .detach();
            }
        }
    }

    /// Whether the display's stream showed another display last.
    pub(crate) fn misrouted(&self, id: DisplayId) -> bool {
        self.active
            .get(&id)
            .and_then(|s| s.capture.as_ref())
            .is_some_and(|c| c.misrouted())
    }

    /// The newest frame of a display.
    pub(crate) fn frame(&self, id: DisplayId) -> Option<CFRetained<CVPixelBuffer>> {
        self.frames.get(&id).cloned()
    }

    /// `who` wants frames of `id` at `fps` and `pixels`; 0 fps stops
    /// wanting them. The capture runs at the highest rate and the largest
    /// size anyone wants: a thumbnail alone needs a fraction of the pixels.
    pub(crate) fn want(
        &mut self,
        id: DisplayId,
        who: &'static str,
        fps: i32,
        pixels: (u32, u32),
        cx: &mut Context<Self>,
    ) {
        let has_frame = self.frames.contains_key(&id);
        let stream = self.active.entry(id).or_insert_with(Stream::new);
        let has_capture = stream.capture.is_some();
        let plan = stream.apply_want(
            who,
            fps,
            pixels,
            has_capture,
            has_frame,
            std::time::Instant::now(),
        );
        // When a UI view subscribes while a background stream was already
        // producing frames at a throttled UI rate, hand it the newest frame
        // immediately so opening Viewer/Peek shows no stale frame.
        if fps > 0
            && is_ui_subscriber(who)
            && let Some(frame) = stream.latest.take()
        {
            self.frames.insert(id, frame);
            cx.emit(NewFrame(id));
        }
        // Starting, stopping and reconfiguring a stream each block for
        // 100 ms or more, so they run off the main thread.
        match plan {
            WantPlan::NoOp => {}
            WantPlan::Start => self.start(id, cx),
            WantPlan::Stop => {
                if let Some(capture) = self.active.get_mut(&id).and_then(|s| s.capture.take()) {
                    cx.background_spawn(async move { drop(capture) }).detach();
                }
            }
            WantPlan::RestartFresh { start_now } => {
                // ScreenCaptureKit sends a frame only when the picture changes:
                // resized in place, or running with no cached frame yet, a still
                // display would keep showing the small or missing picture. A new
                // stream sends one at once.
                if let Some(capture) = self.active.get_mut(&id).and_then(|s| s.capture.take()) {
                    cx.background_spawn(async move { drop(capture) }).detach();
                }
                if start_now {
                    self.start(id, cx);
                }
            }
            WantPlan::Reconfigure => {
                if let Some(stream) = self.active.get(&id)
                    && let Some(capture) = stream.capture.clone()
                {
                    let target = stream.target.clone();
                    cx.background_spawn(async move {
                        if let Err(error) = capture.reconfigure(&target) {
                            tracing::warn!("capture for display {id} kept its old rate: {error}");
                        }
                    })
                    .detach();
                }
            }
        }
    }

    /// Start capturing at the rate the stream should run at. When the
    /// start lands, the stream may want another rate, or none.
    fn start(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        let Some(stream) = self.active.get_mut(&id) else {
            return;
        };
        if stream.latest.user_stopped() {
            return;
        }
        stream.starting = true;
        let (fps, pixels) = stream.running;
        let latest = stream.latest.clone();
        let wake = Wake {
            id,
            sender: self.wake.clone(),
            pending: stream.wake_pending.clone(),
            min_interval_ns: stream.ui_min_interval_ns.clone(),
        };
        let display = latest.clone();
        let broken = self.broken.clone();
        let bg = cx.background_executor().clone();
        cx.spawn(async move |this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { capture::start(id, pixels, fps, latest, wake, broken, bg) })
                .await;
            this.update(cx, |streams, cx| {
                let stream = streams
                    .active
                    .get_mut(&id)
                    .filter(|s| Arc::ptr_eq(&s.latest, &display));
                match (stream, result) {
                    (Some(stream), Ok(capture)) => {
                        stream.starting = false;
                        stream.failures = 0;
                        stream.retry_at = None;
                        let capture = Arc::new(capture);
                        let running = stream.running;
                        if running.0 == 0 || stream.latest.user_stopped() {
                            cx.background_spawn(async move { drop(capture) }).detach();
                            return;
                        }
                        // Wanted larger meanwhile: start again, as above.
                        if grows(pixels, running.1) {
                            cx.background_spawn(async move { drop(capture) }).detach();
                            streams.start(id, cx);
                            return;
                        }
                        stream.capture = Some(capture.clone());
                        // It broke before it was kept here, and said so to
                        // no one.
                        if capture.broken() {
                            streams.repair(id, capture.serial(), cx);
                            return;
                        }
                        if running != (fps, pixels) {
                            let target = stream.target.clone();
                            cx.background_spawn(async move {
                                capture.reconfigure(&target).ok();
                            })
                            .detach();
                        }
                    }
                    (Some(stream), Err(error)) => {
                        stream.starting = false;
                        if stream.latest.user_stopped() {
                            return;
                        }
                        if stream.failures == 0 {
                            tracing::warn!("capture for display {id} failed: {error}");
                        } else {
                            tracing::debug!("capture for display {id} failed again: {error}");
                        }
                        // A display macOS mixes up with another, or a stream
                        // that keeps failing to start, drops any old cached
                        // frame so the surfaces say they wait for a picture
                        // (`peek::waiting`) instead of showing a stale image.
                        if (stream.failures > 0 || crate::mac::cg::unit_twin(id).is_some())
                            && streams.frames.remove(&id).is_some()
                        {
                            cx.notify();
                        }
                        // A just-created display can take a moment to show
                        // up; without Screen Recording it never does, so the
                        // wait doubles up to 30 s.
                        let wait = backoff(stream.failures);
                        stream.failures += 1;
                        stream.retry_at = Some(std::time::Instant::now() + wait);
                        Self::start_after(id, wait, cx);
                    }
                    // The display went away meanwhile.
                    (None, Ok(capture)) => {
                        cx.background_spawn(async move { drop(capture) }).detach();
                    }
                    (None, Err(_)) => {}
                }
            })
            .ok();
        })
        .detach();
    }

    /// Start again every stream that shows another display or that macOS
    /// stopped, and every stream waiting out a restart: after a display
    /// change, an unlock or a wake, a new stream may get the right picture
    /// at once.
    pub(crate) fn restart_misrouted(&mut self, cx: &mut Context<Self>) {
        let broken: Vec<(DisplayId, u64)> = self
            .active
            .iter()
            .filter_map(|(&id, s)| {
                s.capture
                    .as_ref()
                    .filter(|c| c.broken())
                    .map(|c| (id, c.serial()))
            })
            .collect();
        for (id, serial) in broken {
            self.repair(id, serial, cx);
        }
        let waiting: Vec<DisplayId> = self
            .active
            .iter()
            .filter(|(_, s)| s.idle())
            .map(|(&id, _)| id)
            .collect();
        for id in waiting {
            if let Some(stream) = self.active.get_mut(&id) {
                stream.breaks = 0;
            }
            self.start(id, cx);
        }
    }

    /// Start a broken capture again, if it is still the display's. The
    /// first restart is at once; one that breaks again before showing the
    /// display waits, doubling up to 30 s. Its last frame stays up through
    /// the first restart, a moment old and of the right display; after
    /// that the surfaces say they wait for a picture.
    fn repair(&mut self, id: DisplayId, serial: u64, cx: &mut Context<Self>) {
        let Some(stream) = self.active.get_mut(&id) else {
            return;
        };
        // A user stop applies to this display even during resize or startup.
        if stream.latest.user_stopped() {
            if let Some(capture) = stream.capture.take() {
                cx.background_spawn(async move { drop(capture) }).detach();
            }
            stream.stop_sharing();
            // A feed can serve a cached JPEG or take its own first
            // screenshot even when the shared stream has no frame.
            crate::web::expire_display(id);
            self.frames.remove(&id);
            cx.emit(NewFrame(id));
            cx.notify();
            return;
        }
        if stream.capture.as_ref().map(|c| c.serial()) != Some(serial) {
            return;
        }
        if let Some(capture) = stream.capture.take() {
            cx.background_spawn(async move { drop(capture) }).detach();
        }
        let (drop_cached_frame, wait) = stream.plan_repair(serial);
        if drop_cached_frame && self.frames.remove(&id).is_some() {
            cx.notify();
        }
        tracing::info!(
            "display {id}: its stream starts again in {wait:?} ({} in a row)",
            stream.breaks
        );
        Self::start_after(id, wait, cx);
    }

    /// Start the display's stream after `wait`, if none runs or is
    /// starting then and it is still wanted.
    fn start_after(id: DisplayId, wait: std::time::Duration, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            if !wait.is_zero() {
                cx.background_executor().timer(wait).await;
            }
            this.update(cx, |streams, cx| {
                if streams.active.get(&id).is_some_and(Stream::idle) {
                    streams.start(id, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Each stream's state, for `debugStreams`: whether it runs, shows
    /// another screen, or needs starting again, its frames delivered, and
    /// how often it was started again.
    pub(crate) fn debug(&self) -> Vec<serde_json::Value> {
        let mut ids: Vec<_> = self.active.keys().copied().collect();
        ids.sort_unstable();
        ids.iter()
            .map(|id| {
                let s = &self.active[id];
                let mut wants: Vec<&str> = s.wants.keys().copied().collect();
                wants.sort_unstable();
                serde_json::json!({
                    "displayId": id,
                    "running": s.capture.is_some(),
                    "userStopped": s.latest.user_stopped(),
                    "starting": s.starting,
                    "misrouted": s.capture.as_ref().is_some_and(|c| c.misrouted()),
                    "broken": s.capture.as_ref().is_some_and(|c| c.broken()),
                    "delivered": s.latest.delivered.load(Ordering::Relaxed),
                    "hasFrame": self.frames.contains_key(id),
                    "breaks": s.breaks,
                    "repairs": s.repairs,
                    "fps": s.running.0,
                    "wants": wants,
                })
            })
            .collect()
    }

    /// Subscribe `"web"` to `id` at `fps` and `pixels`, returning the shared
    /// `Latest` handle for off-thread JPEG encoding.
    pub(crate) fn subscribe_web(
        &mut self,
        id: DisplayId,
        fps: i32,
        pixels: (u32, u32),
        cx: &mut Context<Self>,
    ) -> Arc<Latest> {
        self.want(id, "web", fps, pixels, cx);
        self.active
            .get(&id)
            .map(|s| s.latest.clone())
            .unwrap_or_default()
    }

    pub(crate) fn drop_display(&mut self, id: DisplayId, cx: &mut Context<Self>) {
        if let Some(stream) = self.active.remove(&id) {
            stream.latest.clear();
            if let Some(capture) = stream.capture {
                cx.background_spawn(async move { drop(capture) }).detach();
            }
        }
        self.frames.remove(&id);
    }
}
