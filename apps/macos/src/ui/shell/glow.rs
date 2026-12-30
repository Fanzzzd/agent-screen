//! The Red Glow as the shell shows it: its state, previews, Auto's Armed lead and the timings `debugGlow` reports.

use crate::mac::native::{self, GlowShown};
use agent_screen_model::glow::{self, Glow};
use std::time::{Duration, Instant};

pub(super) struct GlowState {
    /// The state as last shown.
    shown: Glow,
    /// A preview `debugShow` or Settings asked for, with its number: its
    /// timer ends it unless a newer one came.
    preview: Option<(Glow, u64)>,
    previews: u64,
    /// Settings' preview shows its caption.
    caption: bool,
    /// The menu bar icon's red, as last drawn.
    icon_yolo: bool,
    /// Auto's `LEAD_MS` warning, from the moment the Armed glow is
    /// confirmed visible on every user screen.
    lead: glow::ArmedLead,
    /// When `debugShow input-bar-stop` pressed Stop, and how long the glow
    /// then took to go.
    stop_at: Option<Instant>,
    stop_to_off: Option<Duration>,
    /// How long the last cleanup took to put the pointer and front back.
    restore: Option<Duration>,
}

impl GlowState {
    pub(super) fn new(icon_yolo: bool) -> Self {
        Self {
            shown: Glow::Off,
            preview: None,
            previews: 0,
            caption: false,
            icon_yolo,
            lead: glow::ArmedLead::default(),
            stop_at: None,
            stop_to_off: None,
            restore: None,
        }
    }

    /// The preview in force, for the glow's facts.
    pub(super) fn previewing(&self) -> Option<Glow> {
        self.preview.map(|(glow, _)| glow)
    }

    /// Show the glow `facts` call for on every user screen, and log a change.
    pub(super) fn show(&mut self, facts: glow::Facts) -> GlowShown {
        let state = glow::state(&facts);
        if state != self.shown {
            tracing::info!(
                "red glow: {} -> {} ({facts:?})",
                self.shown.name(),
                state.name()
            );
            if state == Glow::Off
                && let Some(at) = self.stop_at.take()
            {
                self.stop_to_off = Some(at.elapsed());
            }
            self.shown = state;
        }
        let shown = native::show_glow(state);
        self.lead
            .sync(state, shown.covered(), shown.fresh, Instant::now());
        shown
    }

    /// Start previewing `glow` (Off ends the preview); its number tells
    /// `end_preview` which timer is the latest.
    pub(super) fn start_preview(&mut self, glow: Glow) -> u64 {
        self.previews += 1;
        self.preview = (glow != Glow::Off).then_some((glow, self.previews));
        self.previews
    }

    /// End preview `number` and its caption, unless a newer one came.
    pub(super) fn end_preview(&mut self, number: u64) -> bool {
        let current = self.preview.is_some_and(|(_, n)| n == number);
        if current {
            self.preview = None;
            self.caption = false;
        }
        current
    }

    /// Settings asked for the preview's caption.
    pub(super) fn caption_preview(&mut self) {
        self.caption = true;
    }

    pub(super) fn caption_shown(&self) -> bool {
        self.caption && self.preview.is_some()
    }

    /// Whether the icon's red changes with `yolo`, so it wants repainting.
    pub(super) fn icon_yolo_changed(&mut self, yolo: bool) -> bool {
        let changed = yolo != self.icon_yolo;
        self.icon_yolo = yolo;
        changed
    }

    /// Auto's Armed wait is over for the grant that ended or began.
    pub(super) fn reset_lead(&mut self) {
        self.lead.reset();
    }

    pub(super) fn loan_started(&mut self) {
        self.lead.loan_started();
    }

    /// How much of Auto's `lead` is left, or `None` once it is served.
    pub(super) fn lead_remaining(&self, lead: Duration) -> Option<Duration> {
        self.lead.remaining(Instant::now(), lead)
    }

    /// Stop was pressed: time how long the glow takes to go, and the cleanup.
    pub(super) fn stop_pressed(&mut self) {
        self.stop_at = Some(Instant::now());
        self.stop_to_off = None;
        self.restore = None;
    }

    pub(super) fn restored(&mut self, took: Option<Duration>) {
        self.restore = took;
    }

    /// What `debugGlow` reports: the state, the preview, how long the last
    /// Stop took to turn the glow off, and how long the last cleanup took.
    pub(super) fn report(&self) -> (Glow, Option<Glow>, Option<Duration>, Option<Duration>) {
        (
            self.shown,
            self.previewing(),
            self.stop_to_off,
            self.restore,
        )
    }
}
