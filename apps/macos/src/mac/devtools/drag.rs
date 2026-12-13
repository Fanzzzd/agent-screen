use super::{DragWire, Page, Pipe};
use serde_json::{Value, json};
use std::time::Duration;

// MARK: Drags

impl DragWire for Pipe {
    fn mouse(
        &self,
        kind: &str,
        at: (f64, f64),
        modifiers: i64,
        buttons: i64,
    ) -> Result<(), String> {
        let (x, y) = self.0.viewport.to_page(at);
        let mut params = json!({
            "type": kind, "x": x, "y": y, "modifiers": modifiers,
            "button": "left", "buttons": buttons, "pointerType": "mouse",
        });
        if kind != "mouseMoved" {
            params["clickCount"] = json!(1);
        }
        self.0
            .channel
            .call("Input.dispatchMouseEvent", params, Some(&self.0.session))
            .map(|_| ())
    }

    fn drag_event(
        &self,
        kind: &str,
        at: (f64, f64),
        modifiers: i64,
        data: &Value,
    ) -> Result<(), String> {
        let (x, y) = self.0.viewport.to_page(at);
        self.0
            .channel
            .call(
                "Input.dispatchDragEvent",
                json!({ "type": kind, "x": x, "y": y, "data": data, "modifiers": modifiers }),
                Some(&self.0.session),
            )
            .map(|_| ())
    }

    fn intercept_drags(&self, enabled: bool) -> Result<(), String> {
        self.0
            .channel
            .call(
                "Input.setInterceptDrags",
                json!({ "enabled": enabled }),
                Some(&self.0.session),
            )
            .map(|_| ())
    }

    fn take_intercepted(&self) -> Option<Value> {
        self.0.channel.intercepted(&self.0.session)
    }

    fn forget_intercepted(&self) {
        self.0.channel.forget_intercepted(&self.0.session);
    }
}

/// A drag held through the pipe, from the press to the release.
///
/// However it ends (`release`, `cancel`, an error the caller drops it on,
/// a panic), the page's button comes up and drag interception goes off,
/// once: `Drop` lets go for a drag that did neither.
pub(crate) struct Drag<W: DragWire = Pipe> {
    wire: W,
    /// What the page put in an HTML5 drag it started, once it has.
    data: Option<Value>,
    at: (f64, f64),
    modifiers: i64,
    /// The button is up and interception is off.
    finished: bool,
}

impl Drag {
    /// Press the left button at `at` in the page. An HTML5 drag the page
    /// starts from here is caught in the browser, not handed to macOS.
    pub(crate) fn press(page: Page, at: (f64, f64), modifiers: i64) -> Result<Self, String> {
        Self::begin(Pipe(page), at, modifiers)
    }

    pub(crate) fn window(&self) -> u32 {
        self.wire.0.window.window_id
    }
}

/// Cleanup steps run after an error that is already being returned, or when
/// the drag is dropped, so a failure here has no caller to tell: log it.
fn log_failure(step: &str, result: Result<(), String>) {
    if let Err(error) = result {
        log::debug!("devtools: {step} failed: {error}");
    }
}

impl<W: DragWire> Drag<W> {
    pub(super) fn begin(wire: W, at: (f64, f64), modifiers: i64) -> Result<Self, String> {
        wire.forget_intercepted();
        if let Err(e) = wire.intercept_drags(true) {
            // A call that timed out may have landed.
            log_failure("turning drag interception off", wire.intercept_drags(false));
            return Err(e);
        }
        let mut drag = Self {
            wire,
            data: None,
            at,
            modifiers,
            finished: false,
        };
        // A press that timed out may have landed: let go either way.
        if let Err(e) = drag.wire.mouse("mousePressed", at, modifiers, 1) {
            log_failure("letting go", drag.let_go());
            return Err(e);
        }
        Ok(drag)
    }

    fn mouse(&self, kind: &str, at: (f64, f64), buttons: i64) -> Result<(), String> {
        self.wire.mouse(kind, at, self.modifiers, buttons)
    }

    fn drag_event(&self, kind: &str, at: (f64, f64), data: &Value) -> Result<(), String> {
        self.wire.drag_event(kind, at, self.modifiers, data)
    }

    /// Move with the button held; once the page has started an HTML5 drag,
    /// the drag moves over its targets.
    pub(crate) fn move_to(&mut self, at: (f64, f64)) -> Result<(), String> {
        self.at = at;
        if self.data.is_none() {
            self.mouse("mouseMoved", at, 1)?;
            if let Some(data) = self.wire.take_intercepted() {
                log::debug!("devtools: the page started an HTML5 drag");
                // Kept before the first event, so a cancel after a failed
                // one still cancels the page's drag.
                self.data = Some(data.clone());
                self.drag_event("dragEnter", at, &data)?;
            }
            return Ok(());
        }
        let data = self.data.clone().unwrap_or_default();
        self.drag_event("dragOver", at, &data)
    }

    /// Release at `at`: an HTML5 drag drops there. The button comes up and
    /// interception goes off even when a drag event fails, which cancels
    /// the page's drag first.
    pub(crate) fn release(mut self, at: (f64, f64)) -> Result<(), String> {
        self.at = at;
        if self.data.is_none() {
            // A drag the page started on the last move.
            std::thread::sleep(Duration::from_millis(30));
            self.data = self.wire.take_intercepted();
            if let Some(data) = self.data.clone() {
                // Failing here leaves `data` for `let_go` to cancel.
                if let Err(e) = self.drag_event("dragEnter", at, &data) {
                    log_failure("letting go", self.let_go());
                    return Err(e);
                }
            }
        }
        let dropped = match self.data.clone() {
            Some(data) => self
                .drag_event("dragOver", at, &data)
                .and_then(|()| self.drag_event("drop", at, &data)),
            None => Ok(()),
        };
        if dropped.is_ok() {
            self.data = None;
        }
        let released = self.let_go();
        dropped.and(released)
    }

    /// Let go where the drag is, dropping nothing: the user took over.
    pub(crate) fn cancel(mut self) {
        log_failure("letting go", self.let_go());
    }

    /// Cancel the page's drag if it has one (including one intercepted during
    /// a timed-out move or racing cancellation), lift the button and stop
    /// intercepting, each step whatever the one before did. Runs once.
    fn let_go(&mut self) -> Result<(), String> {
        if std::mem::replace(&mut self.finished, true) {
            return Ok(());
        }
        if let Some(data) = self.data.take().or_else(|| self.wire.take_intercepted()) {
            log_failure(
                "cancelling the drag",
                self.drag_event("dragCancel", self.at, &data),
            );
        }
        let released = self.mouse("mouseReleased", self.at, 0);
        let intercept_off = self.wire.intercept_drags(false);
        released.and(intercept_off)
    }

    pub(crate) fn at(&self) -> (f64, f64) {
        self.at
    }
}

impl<W: DragWire> Drop for Drag<W> {
    fn drop(&mut self) {
        log_failure("letting go", self.let_go());
    }
}
