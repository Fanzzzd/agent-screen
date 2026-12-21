//! UI-facing snapshots, Takeover control, frame capture, Viewer Pointer Portal
//! forwarding, and Takeover-gated clipboard bridge methods on `Core`.

use super::Core;
use crate::linux::RawFrame;
use crate::linux::atspi;
use crate::linux::clipboard;
use crate::linux::input::InputCommand;
use agent_screen_model::model::{DisplayId, EndReason};
use anyhow::{Context, Result};
use std::sync::Arc;

/// Immutable UI snapshot of one active Linux Agent Display.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct UiDisplaySnapshot {
    pub id: DisplayId,
    pub label: String,
    pub client: String,
    pub width: u32,
    pub height: u32,
    pub in_takeover: bool,
    pub user_takeover: bool,
    pub help_reason: Option<String>,
    pub preview_url: Option<String>,
}

impl Core {
    /// Snapshot every active display sorted by `DisplayId` for the Viewer, Peek overlay, and tray.
    pub(crate) fn ui_snapshots(&self) -> Vec<UiDisplaySnapshot> {
        let displays: Vec<_> = {
            let state = self.inner.lock();
            state.displays.values().cloned().collect()
        };
        let mut out: Vec<UiDisplaySnapshot> = displays
            .into_iter()
            .map(|d| {
                let (in_takeover, user_takeover, help_reason) = d.ui_takeover_state();
                UiDisplaySnapshot {
                    id: d.id,
                    label: d.label.clone(),
                    client: d.client_name(),
                    width: d.width,
                    height: d.height,
                    in_takeover,
                    user_takeover,
                    help_reason,
                    preview_url: d.preview_url(),
                }
            })
            .collect();
        out.sort_by_key(|d| d.id);
        out
    }

    /// Enter explicit user Takeover on `id`, cancelling any in-flight agent input immediately.
    /// Returns the active Takeover generation.
    pub(crate) fn ui_take_over(&self, id: DisplayId) -> Result<u64> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        display.set_user_control(true);
        let generation = display
            .takeover_generation_if_active()
            .with_context(|| format!("display {id} failed to enter Takeover"))?;
        self.persist_display_ownership();
        Ok(generation)
    }

    /// Hand control back to the agent (resolving any open Help Request as well).
    pub(crate) fn ui_hand_back(&self, id: DisplayId) -> Result<()> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        display.set_user_control(false);
        self.persist_display_ownership();
        Ok(())
    }

    /// End an Agent Display on explicit user action from the Viewer or tray.
    pub(crate) fn ui_end_display(&self, id: DisplayId) -> Result<()> {
        self.end_display(id, EndReason::ClosedByUser)
            .with_context(|| format!("display {id} not found"))?;
        Ok(())
    }

    /// Capture a live frame synchronously from `id`'s headless Wayland compositor.
    pub(crate) fn ui_capture_frame(&self, id: DisplayId) -> Result<Arc<RawFrame>> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        display.capture.capture_now()
    }

    /// Return the active Takeover generation for `id`, or `None` if Takeover is not active.
    pub(crate) fn ui_takeover_generation(&self, id: DisplayId) -> Option<u64> {
        self.get_display(id)
            .and_then(|d| d.takeover_generation_if_active())
    }

    /// Forward one user Viewer Pointer Portal input command bound to a specific Takeover generation.
    pub(crate) async fn ui_send_portal(
        &self,
        id: DisplayId,
        generation: u64,
        cmd: InputCommand,
    ) -> Result<()> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        if !display.is_same_takeover(generation) {
            anyhow::bail!("display {id} Takeover generation changed");
        }
        display.input.send_portal(cmd).await
    }

    /// Check whether `id` is still in the exact same Takeover generation.
    pub(crate) fn ui_is_same_takeover(&self, id: DisplayId, generation: u64) -> bool {
        self.get_display(id)
            .is_some_and(|d| d.is_same_takeover(generation))
    }

    /// Read text from an isolated display's Wayland clipboard bound to `generation`.
    ///
    /// Cancels immediately if Takeover ends or advances mid-flight.
    pub(crate) async fn ui_copy_from_display(
        &self,
        id: DisplayId,
        generation: u64,
    ) -> Result<Option<String>> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        if !display.is_same_takeover(generation) {
            anyhow::bail!("clipboard bridge is only allowed during the active user Takeover");
        }
        let env = display.display_env();
        let text =
            run_while_in_takeover(&display, generation, clipboard::read_display_text(&env)).await?;
        if !display.is_same_takeover(generation) {
            anyhow::bail!("Takeover ended before clipboard read completed");
        }
        Ok(text)
    }

    /// Write text into an isolated display's Wayland clipboard bound to `generation`.
    ///
    /// Cancels immediately if Takeover ends or advances mid-flight.
    pub(crate) async fn ui_paste_to_display(
        &self,
        id: DisplayId,
        generation: u64,
        text: &str,
    ) -> Result<()> {
        let display = self
            .get_display(id)
            .with_context(|| format!("display {id} not found"))?;
        if !display.is_same_takeover(generation) {
            anyhow::bail!("clipboard bridge is only allowed during the active user Takeover");
        }
        let env = display.display_env();
        run_while_in_takeover(
            &display,
            generation,
            clipboard::write_display_text(&env, text),
        )
        .await
    }

    /// Check whether the currently focused window on `id` has focus inside a password field.
    pub(crate) async fn ui_focused_is_password(&self, id: DisplayId) -> bool {
        let Some(display) = self.get_display(id) else {
            return false;
        };
        let env = display.display_env();
        let Ok(windows) = tokio::task::spawn_blocking(move || display.windows()).await else {
            return false;
        };
        let Ok(windows) = windows else {
            return false;
        };
        let Some(focused) = windows.into_iter().find(|w| w.focused) else {
            return false;
        };
        atspi::is_password_focused(&env.atspi_address, &focused).await
    }
}

async fn run_while_in_takeover<T, F>(
    display: &super::display::LinuxDisplay,
    generation: u64,
    fut: F,
) -> Result<T>
where
    F: Future<Output = Result<T>>,
{
    tokio::pin!(fut);
    loop {
        let notified = display.takeover_notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if !display.is_same_takeover(generation) {
            anyhow::bail!("Takeover ended before clipboard operation completed");
        }
        tokio::select! {
            biased;
            res = &mut fut => return res,
            () = &mut notified => {
                if !display.is_same_takeover(generation) {
                    anyhow::bail!("Takeover ended before clipboard operation completed");
                }
            }
        }
    }
}
