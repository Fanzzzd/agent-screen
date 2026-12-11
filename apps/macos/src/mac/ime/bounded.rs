use std::thread;
use std::time::Instant;

/// Runs a synchronous OS/AX operation on a lazy helper thread bounded strictly
/// by an absolute `Instant` deadline (`deadline.checked_duration_since`), so
/// thread/channel setup plus a hung 1 s system-wide AX query can never stall
/// hand-back or drain past `MAX_HOLD_MS`. Once a call times out, the worker
/// closes its channel and never starts another blocked call.
pub(super) struct BoundedOp<T, F> {
    op: Option<F>,
    worker: Option<(
        std::sync::mpsc::SyncSender<()>,
        std::sync::mpsc::Receiver<T>,
    )>,
    timed_out: bool,
}

impl<T: Send + 'static, F: FnMut() -> T + Send + 'static> BoundedOp<T, F> {
    pub(super) fn new(op: F) -> Self {
        Self {
            op: Some(op),
            worker: None,
            timed_out: false,
        }
    }

    pub(super) fn run_until(&mut self, deadline: Instant) -> Option<T> {
        if self.timed_out || Instant::now() >= deadline {
            return None;
        }
        if self.worker.is_none() {
            let mut op = self.op.take()?;
            let (req_tx, req_rx) = std::sync::mpsc::sync_channel::<()>(1);
            let (resp_tx, resp_rx) = std::sync::mpsc::sync_channel::<T>(1);
            if thread::Builder::new()
                .name("ime-handback-check".into())
                .spawn(move || {
                    while req_rx.recv().is_ok() {
                        let out = op();
                        if resp_tx.send(out).is_err() {
                            break;
                        }
                    }
                })
                .is_err()
            {
                return None;
            }
            self.worker = Some((req_tx, resp_rx));
        }
        let (req_tx, resp_rx) = self.worker.as_ref()?;
        if req_tx.send(()).is_err() {
            self.timed_out = true;
            self.worker = None;
            return None;
        }
        // Compute remaining wait AFTER worker setup and dispatch so setup time
        // cannot push `recv_timeout` past the absolute `deadline`.
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            self.timed_out = true;
            self.worker = None;
            return None;
        };
        match resp_rx.recv_timeout(remaining) {
            Ok(out) => Some(out),
            Err(_) => {
                self.timed_out = true;
                self.worker = None;
                None
            }
        }
    }
}

pub(super) struct BoundedCheck<F>(BoundedOp<bool, F>);

impl<F: FnMut() -> bool + Send + 'static> BoundedCheck<F> {
    pub(super) fn new(check: F) -> Self {
        Self(BoundedOp::new(check))
    }

    pub(super) fn run_until(&mut self, deadline: Instant) -> bool {
        self.0.run_until(deadline).unwrap_or(false)
    }
}
