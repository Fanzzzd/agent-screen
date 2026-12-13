//! Web Preview feeds: one shared encoded-frame feed per display, its client leases and `/frame.jpg` grace period (ADR 0019).

use super::encode::{Source, encode_off_main};
use super::{
    Event, FRAME_LEASE_GRACE, INITIAL_FRAME_WAIT, MIN_FRAME_INTERVAL, STREAM_FPS, ServerState,
};
use crate::mac::capture::{Frame, Latest};
use crate::model::DisplayId;
use agent_screen_model::web_preview::{PreviewToken, PreviewTokens, Route, preview_size};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use tokio::sync::{Notify, oneshot, watch};

#[derive(Clone)]
pub(super) struct EncodedFrame {
    pub(super) seq: u64,
    pub(super) data: Arc<[u8]>,
}

pub(super) struct FeedHandle {
    pub(super) generation: u64,
    pub(super) display: DisplayId,
    target_pixels: (u32, u32),
    /// Total leases holding this feed alive, including any `/frame.jpg` grace
    /// lease.
    pub(super) leases: AtomicUsize,
    /// Connected HTTP clients (`/stream` + in-flight `/frame.jpg`), excluding
    /// the idle grace timer.
    pub(super) active_clients: AtomicUsize,
    /// Connected `/stream` clients.
    pub(super) stream_clients: AtomicUsize,
    /// Deadline for an idle `/frame.jpg` grace lease, mutated only while
    /// holding `ServerState::registry`.
    pub(super) grace_until: Mutex<Option<tokio::time::Instant>>,
    pub(super) expired: AtomicBool,
    pub(super) stop: Notify,
    pub(super) frames_rx: watch::Receiver<Option<EncodedFrame>>,
}

impl FeedHandle {
    /// A feed with its first client already counted.
    pub(super) fn new(
        generation: u64,
        display: DisplayId,
        target_pixels: (u32, u32),
        first_is_stream: bool,
        frames_rx: watch::Receiver<Option<EncodedFrame>>,
    ) -> Self {
        Self {
            generation,
            display,
            target_pixels,
            leases: AtomicUsize::new(1),
            active_clients: AtomicUsize::new(1),
            stream_clients: AtomicUsize::new(usize::from(first_is_stream)),
            grace_until: Mutex::new(None),
            expired: AtomicBool::new(false),
            stop: Notify::new(),
            frames_rx,
        }
    }

    pub(super) fn stopped(&self) -> bool {
        self.expired.load(Ordering::Acquire) || self.leases.load(Ordering::Acquire) == 0
    }

    /// End the feed now: its token expired or a newer feed replaced it.
    pub(super) fn expire(&self) {
        self.expired.store(true, Ordering::Release);
        self.stop.notify_waiters();
    }
}

#[derive(Default)]
pub(super) struct Registry {
    pub(super) tokens: PreviewTokens,
    pub(super) feeds: HashMap<DisplayId, Arc<FeedHandle>>,
    pub(super) next_gen: u64,
}

pub(super) struct ClientLease {
    state: Arc<ServerState>,
    display: DisplayId,
    pub(super) feed: Arc<FeedHandle>,
    is_stream: bool,
    released: bool,
}

fn release_feed_lease(
    state: &ServerState,
    reg: &mut Registry,
    display: DisplayId,
    feed: &FeedHandle,
) {
    let prev = feed.leases.fetch_sub(1, Ordering::AcqRel);
    if prev == 1 {
        feed.stop.notify_waiters();
        if reg
            .feeds
            .get(&display)
            .is_some_and(|cur| cur.generation == feed.generation)
        {
            reg.feeds.remove(&display);
            state
                .events
                .unbounded_send(Event::Unsubscribe { display })
                .ok();
        }
    }
}

impl ClientLease {
    fn new(
        state: &Arc<ServerState>,
        display: DisplayId,
        feed: Arc<FeedHandle>,
        is_stream: bool,
    ) -> Self {
        Self {
            state: state.clone(),
            display,
            feed,
            is_stream,
            released: false,
        }
    }

    /// Drop the client counts and the lease, with the registry already locked.
    fn release(&mut self, reg: &mut Registry) {
        self.released = true;
        self.feed.active_clients.fetch_sub(1, Ordering::AcqRel);
        if self.is_stream {
            self.feed.stream_clients.fetch_sub(1, Ordering::AcqRel);
        }
        release_feed_lease(&self.state, reg, self.display, &self.feed);
    }

    /// Release, keeping an idle `/frame.jpg` feed alive for the grace period.
    pub(super) fn finish_with_grace(mut self) {
        let state = self.state.clone();
        let mut reg = state
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        extend_frame_grace(&state, &mut reg, self.display, &self.feed);
        self.release(&mut reg);
    }
}

impl Drop for ClientLease {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        let state = self.state.clone();
        let mut reg = state
            .registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.release(&mut reg);
    }
}

pub(super) enum Resolved {
    Page { token: PreviewToken, label: String },
    Stream(ClientLease),
    FrameInstant(Arc<[u8]>),
    FrameWait(ClientLease),
}

/// Route `target` and take the lease its response needs.
pub(super) fn resolve_target(state: &Arc<ServerState>, target: &str) -> Option<Resolved> {
    let mut reg = state
        .registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (entry, token, route) = reg.tokens.resolve(target)?;
    let display = entry.display;
    let label = entry.label.clone();
    let size = entry.size;
    match route {
        Route::Page => Some(Resolved::Page { token, label }),
        Route::Stream => Some(Resolved::Stream(acquire_stream_lease(
            state, &mut reg, display, size,
        ))),
        Route::Frame => Some(acquire_frame_target(state, &mut reg, display, size)),
    }
}

fn spawn_feed(
    state: &Arc<ServerState>,
    reg: &mut Registry,
    display: DisplayId,
    pixels: (u32, u32),
    is_stream: bool,
) -> Arc<FeedHandle> {
    reg.next_gen += 1;
    let generation = reg.next_gen;
    let target_pixels = preview_size(pixels);
    let (frames_tx, frames_rx) = watch::channel(None);
    let feed = Arc::new(FeedHandle::new(
        generation,
        display,
        target_pixels,
        is_stream,
        frames_rx,
    ));
    reg.feeds.insert(display, feed.clone());
    let (reply_tx, reply_rx) = oneshot::channel();
    state
        .events
        .unbounded_send(Event::Subscribe {
            display,
            fps: STREAM_FPS,
            pixels: target_pixels,
            reply: reply_tx,
        })
        .ok();
    let state_for_task = state.clone();
    let feed_for_task = feed.clone();
    state.runtime.spawn(async move {
        run_feed(state_for_task, feed_for_task, reply_rx, frames_tx).await;
    });
    feed
}

fn abort_failed_feed(state: &ServerState, feed: &FeedHandle) {
    let mut reg = state
        .registry
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    feed.expired.store(true, Ordering::Release);
    let _ = feed
        .grace_until
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take();
    if reg
        .feeds
        .get(&feed.display)
        .is_some_and(|cur| cur.generation == feed.generation)
    {
        reg.feeds.remove(&feed.display);
        state
            .events
            .unbounded_send(Event::Unsubscribe {
                display: feed.display,
            })
            .ok();
    }
    feed.stop.notify_waiters();
}

fn extend_frame_grace(
    state: &Arc<ServerState>,
    reg: &mut Registry,
    display: DisplayId,
    feed: &Arc<FeedHandle>,
) {
    if feed.expired.load(Ordering::Acquire) || feed.stream_clients.load(Ordering::Acquire) > 0 {
        return;
    }
    if reg
        .feeds
        .get(&display)
        .is_none_or(|cur| cur.generation != feed.generation)
    {
        return;
    }
    let deadline = tokio::time::Instant::now() + FRAME_LEASE_GRACE;
    let mut guard = feed
        .grace_until
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let was_none = guard.is_none();
    *guard = Some(deadline);
    drop(guard);
    if was_none {
        feed.leases.fetch_add(1, Ordering::AcqRel);
        spawn_grace_task(state.clone(), display, feed.clone());
    }
}

fn spawn_grace_task(state: Arc<ServerState>, display: DisplayId, feed: Arc<FeedHandle>) {
    let runtime = state.runtime.clone();
    runtime.spawn(async move {
        run_grace_task(state, display, feed).await;
    });
}

async fn run_grace_task(state: Arc<ServerState>, display: DisplayId, feed: Arc<FeedHandle>) {
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        let deadline = {
            let mut reg = state
                .registry
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut guard = feed
                .grace_until
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match *guard {
                None => return,
                Some(_) if feed.expired.load(Ordering::Acquire) => {
                    *guard = None;
                    drop(guard);
                    release_feed_lease(&state, &mut reg, display, &feed);
                    return;
                }
                Some(d) if tokio::time::Instant::now() >= d => {
                    *guard = None;
                    drop(guard);
                    release_feed_lease(&state, &mut reg, display, &feed);
                    return;
                }
                Some(d) => d,
            }
        };
        tokio::select! {
            () = &mut stop => {}
            () = tokio::time::sleep_until(deadline) => {}
        }
    }
}

fn acquire_stream_lease(
    state: &Arc<ServerState>,
    reg: &mut Registry,
    display: DisplayId,
    pixels: (u32, u32),
) -> ClientLease {
    if let Some(existing) = reg.feeds.get(&display).cloned() {
        existing.leases.fetch_add(1, Ordering::AcqRel);
        existing.active_clients.fetch_add(1, Ordering::AcqRel);
        existing.stream_clients.fetch_add(1, Ordering::AcqRel);
        if existing
            .grace_until
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .is_some()
        {
            existing.leases.fetch_sub(1, Ordering::AcqRel);
            existing.stop.notify_waiters();
        }
        return ClientLease::new(state, display, existing, true);
    }
    let feed = spawn_feed(state, reg, display, pixels, true);
    ClientLease::new(state, display, feed, true)
}

fn acquire_frame_target(
    state: &Arc<ServerState>,
    reg: &mut Registry,
    display: DisplayId,
    pixels: (u32, u32),
) -> Resolved {
    if let Some(existing) = reg.feeds.get(&display).cloned() {
        if let Some(encoded) = existing.frames_rx.borrow().clone() {
            extend_frame_grace(state, reg, display, &existing);
            return Resolved::FrameInstant(encoded.data);
        }
        existing.leases.fetch_add(1, Ordering::AcqRel);
        existing.active_clients.fetch_add(1, Ordering::AcqRel);
        return Resolved::FrameWait(ClientLease::new(state, display, existing, false));
    }

    let feed = spawn_feed(state, reg, display, pixels, false);
    Resolved::FrameWait(ClientLease::new(state, display, feed, false))
}

/// The stream the main thread answered the subscription with, or `None`
/// when the feed stopped first, or the subscription failed and the feed
/// ended.
async fn await_latest(
    state: &ServerState,
    feed: &FeedHandle,
    reply_rx: oneshot::Receiver<Option<Arc<Latest>>>,
) -> Option<Arc<Latest>> {
    tokio::pin!(reply_rx);
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.stopped() {
            return None;
        }
        tokio::select! {
            () = &mut stop => {
                if feed.stopped() {
                    return None;
                }
            }
            res = &mut reply_rx => {
                if let Ok(Some(latest)) = res {
                    return Some(latest);
                }
                abort_failed_feed(state, feed);
                return None;
            }
        }
    }
}

/// The newest frame not yet delivered, waiting for one; `None` when the
/// feed stopped.
async fn next_new_frame(
    feed: &FeedHandle,
    latest: &Latest,
    last_delivered: u64,
) -> Option<(Frame, u64)> {
    loop {
        let stop = feed.stop.notified();
        let frame_wake = latest.notify.notified();
        tokio::pin!(stop);
        tokio::pin!(frame_wake);
        stop.as_mut().enable();
        frame_wake.as_mut().enable();
        if feed.stopped() {
            return None;
        }
        let candidate = latest
            .current()
            .filter(|(_, delivered)| *delivered != last_delivered);
        if candidate.is_some() {
            return candidate;
        }
        tokio::select! {
            () = &mut stop => {
                if feed.stopped() {
                    return None;
                }
            }
            () = &mut frame_wake => {}
        }
    }
}

/// Sleep `remaining`, cut short when the feed stops. Returns whether the
/// feed is still running.
async fn pace(feed: &FeedHandle, remaining: std::time::Duration) -> bool {
    let sleep_fut = tokio::time::sleep(remaining);
    tokio::pin!(sleep_fut);
    loop {
        let stop = feed.stop.notified();
        tokio::pin!(stop);
        stop.as_mut().enable();
        if feed.stopped() {
            return false;
        }
        tokio::select! {
            () = &mut stop => {
                if feed.stopped() {
                    return false;
                }
            }
            () = &mut sleep_fut => return !feed.stopped(),
        }
    }
}

async fn run_feed(
    state: Arc<ServerState>,
    feed: Arc<FeedHandle>,
    reply_rx: oneshot::Receiver<Option<Arc<Latest>>>,
    frames_tx: watch::Sender<Option<EncodedFrame>>,
) {
    let Some(latest) = await_latest(&state, &feed, reply_rx).await else {
        return;
    };

    let mut seq = 0u64;
    let mut last_delivered;

    let initial_frame = wait_for_initial_buffer(&feed, &latest).await;
    if feed.stopped() {
        return;
    }

    let first_jpeg = if let Some((frame, delivered)) = initial_frame {
        last_delivered = delivered;
        encode_off_main(Source::Buffer(frame)).await
    } else {
        last_delivered = latest.delivered.load(Ordering::Acquire);
        let source = Source::Display {
            display: feed.display,
            pixels: feed.target_pixels,
        };
        encode_off_main(source).await
    };

    let bytes = match first_jpeg {
        Ok(bytes) => bytes,
        Err(error) => {
            log::warn!(
                "web preview: first frame of display {} failed to encode: {error}",
                feed.display
            );
            abort_failed_feed(&state, &feed);
            return;
        }
    };
    if feed.stopped() {
        return;
    }
    seq += 1;
    frames_tx
        .send(Some(EncodedFrame {
            seq,
            data: Arc::from(bytes),
        }))
        .ok();
    let mut last_encoded_at = Instant::now();

    loop {
        let Some(next_frame) = next_new_frame(&feed, &latest, last_delivered).await else {
            return;
        };

        let elapsed = last_encoded_at.elapsed();
        if elapsed < MIN_FRAME_INTERVAL
            && !pace(&feed, MIN_FRAME_INTERVAL.saturating_sub(elapsed)).await
        {
            return;
        }
        if feed.stopped() {
            return;
        }

        // Re-read the freshest frame after pacing so rapid deliveries coalesce.
        let (frame, delivered) = latest.current().unwrap_or(next_frame);
        if delivered == last_delivered {
            continue;
        }
        let encoded = encode_off_main(Source::Buffer(frame)).await;
        if feed.stopped() {
            return;
        }
        last_encoded_at = Instant::now();
        match encoded {
            Ok(bytes) => {
                last_delivered = delivered;
                seq += 1;
                frames_tx
                    .send(Some(EncodedFrame {
                        seq,
                        data: Arc::from(bytes),
                    }))
                    .ok();
            }
            // The next delivery is retried, paced like any other frame.
            Err(error) => log::warn!(
                "web preview: a frame of display {} failed to encode: {error}",
                feed.display
            ),
        }
    }
}

async fn wait_for_initial_buffer(feed: &FeedHandle, latest: &Latest) -> Option<(Frame, u64)> {
    let deadline = tokio::time::Instant::now() + INITIAL_FRAME_WAIT;
    loop {
        let stop = feed.stop.notified();
        let frame_wake = latest.notify.notified();
        tokio::pin!(stop);
        tokio::pin!(frame_wake);
        stop.as_mut().enable();
        frame_wake.as_mut().enable();
        if feed.stopped() {
            return None;
        }
        if let Some((frame, delivered)) = latest.current()
            && frame.size().0 >= feed.target_pixels.0 as usize
        {
            return Some((frame, delivered));
        }
        if tokio::time::Instant::now() >= deadline {
            return latest.current();
        }
        tokio::select! {
            () = &mut stop => {
                if feed.stopped() {
                    return None;
                }
            }
            () = &mut frame_wake => {}
            () = tokio::time::sleep_until(deadline) => return latest.current(),
        }
    }
}
