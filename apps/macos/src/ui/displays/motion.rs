use super::map::{CANVAS, Fit};
use super::parking;
use crate::model::DisplayId;
use crate::num::to_f32;
use agent_screen_model::display_drag::Draft;
use std::time::{Duration, Instant};

const SETTLE: Duration = Duration::from_millis(160);
pub(super) type Frame = (f32, f32, f32, f32);

struct Track {
    id: DisplayId,
    shown: Frame,
    from: Frame,
    to: Frame,
    start: Instant,
}

impl Track {
    fn set(&mut self, to: Frame, now: Instant, immediate: bool) -> bool {
        if immediate || self.shown == to {
            self.shown = to;
            self.from = to;
            self.to = to;
            return false;
        }
        if self.to != to {
            self.from = self.shown;
            self.to = to;
            self.start = now;
        }
        let elapsed = now.saturating_duration_since(self.start);
        if elapsed >= SETTLE || self.from == to {
            self.shown = to;
            return false;
        }
        let t = 1. - (1. - elapsed.as_secs_f32() / SETTLE.as_secs_f32()).powi(3);
        let mix = |a: f32, b: f32| a + (b - a) * t;
        let from = self.from;
        self.shown = (
            mix(from.0, to.0),
            mix(from.1, to.1),
            mix(from.2, to.2),
            mix(from.3, to.3),
        );
        true
    }
}

#[derive(Default)]
pub(super) struct Motion {
    tracks: Vec<Track>,
    held: Option<DisplayId>,
    pan: (f32, f32),
}

fn pan_axis(start: f32, delta: f32, size: f32, lower: f32, upper: f32) -> f32 {
    let position = start + delta;
    position.clamp(lower.min(start), (upper - size).max(start)) - position
}

impl Motion {
    pub(super) fn release(&mut self) {
        self.held = None;
        self.pan = (0., 0.);
    }

    pub(super) fn projected(&self, (x, y, w, h): Frame) -> Frame {
        (x + self.pan.0, y + self.pan.1, w, h)
    }

    pub(super) fn frame(&self, id: DisplayId) -> Option<Frame> {
        self.tracks
            .iter()
            .find(|track| track.id == id)
            .map(|track| track.shown)
    }

    pub(super) fn settle(&mut self, draft: &Draft, fit: Fit, now: Instant) {
        let drag = draft.drag();
        self.tracks = draft
            .tiles()
            .iter()
            .map(|tile| {
                let rect = match drag {
                    Some(d) if d.id == tile.id => d.from,
                    _ => tile.rect,
                };
                let target = fit.place(&rect);
                Track {
                    id: tile.id,
                    shown: target,
                    from: target,
                    to: target,
                    start: now,
                }
            })
            .collect();
    }

    pub(super) fn advance(&mut self, draft: &Draft, fit: Fit, now: Instant, reduced: bool) -> bool {
        let drag = draft.drag();
        self.tracks.retain(|track| draft.rect(track.id).is_some());
        if let Some(d) = drag {
            if self.held != Some(d.id) {
                self.held = Some(d.id);
                self.settle(draft, fit, now);
            }
            let dx = to_f32((d.free.x - d.from.x) * fit.scale);
            let dy = to_f32((d.free.y - d.from.y) * fit.scale);
            if let Some(tile) = self.tracks.iter().find(|t| t.id == d.id) {
                let (x, y, w, h) = tile.from;
                self.pan = (
                    pan_axis(x, dx, w, 4., CANVAS.0 - 4.),
                    pan_axis(y, dy, h, parking::HEIGHT + 4., CANVAS.1 - 4.),
                );
                for track in &mut self.tracks {
                    let (x, y, w, h) = track.from;
                    let (x, y) = if track.id == d.id {
                        (x + dx, y + dy)
                    } else {
                        (x, y)
                    };
                    track.shown = (x + self.pan.0, y + self.pan.1, w, h);
                    track.to = track.shown;
                }
                return false;
            }
        }
        self.release();
        let mut animating = false;
        for tile in draft.tiles() {
            let id = tile.id;
            let target = fit.place(&tile.rect);
            let Some(track) = self.tracks.iter_mut().find(|track| track.id == id) else {
                self.tracks.push(Track {
                    id,
                    shown: target,
                    from: target,
                    to: target,
                    start: now,
                });
                continue;
            };
            animating |= track.set(target, now, reduced);
        }
        animating
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui::displays::{live_tiles, previews::made_up};

    fn setup() -> (Draft, Fit, Motion, Instant) {
        let (tiles, main) = live_tiles(&made_up("displays-multi").unwrap().inventory);
        let fit = Fit::for_screens(&tiles.iter().map(|t| t.rect).collect::<Vec<_>>());
        let mut motion = Motion::default();
        let now = Instant::now();
        let draft = Draft::new(tiles, main);
        assert!(!motion.advance(&draft, fit, now, false));
        (draft, fit, motion, now)
    }

    #[test]
    fn drag_follows_each_sample_across_snap_boundaries_then_settles() {
        let (mut draft, fit, mut motion, now) = setup();
        let initial = motion.frame(3).unwrap();
        let main = motion.frame(1);
        assert!(draft.begin(3));
        for i in 0..=240 {
            let dx = 7. * f64::from(i);
            let dy = 1.5 * f64::from(i);
            draft.drag_to((1728. - dx, dy)).unwrap();
            assert!(!motion.advance(&draft, fit, now, false));
            let frame = motion.frame(3).unwrap();
            assert!((frame.0 - initial.0 + to_f32(dx * fit.scale)).abs() < 0.001);
            assert!((frame.1 - initial.1 - to_f32(dy * fit.scale)).abs() < 0.001);
            assert_eq!(motion.frame(1), main);
            assert!(agent_screen_model::display_drag::valid(draft.tiles()));
        }
        let last = motion.frame(3);
        draft.end();
        assert!(motion.advance(&draft, fit, now, false));
        assert_eq!(motion.frame(3), last);
        assert!(motion.advance(&draft, fit, now + SETTLE / 2, false));
        assert_ne!(motion.frame(3), last);
        assert!(!motion.advance(&draft, fit, now + SETTLE, false));
        assert_eq!(motion.frame(3), Some(fit.place(&draft.rect(3).unwrap())));
    }

    #[test]
    fn releasing_on_the_snap_point_never_replays_the_drag() {
        let (mut draft, fit, mut motion, now) = setup();
        draft.begin(3);
        draft.drag_to((1728., 100.));
        motion.advance(&draft, fit, now, false);
        let held = motion.frame(3).unwrap();
        draft.end();
        let target = fit.place(&draft.rect(3).unwrap());
        assert!((held.1 - target.1).abs() < 0.001);
        motion.advance(&draft, fit, now + SETTLE / 4, false);
        assert!((motion.frame(3).unwrap().1 - held.1).abs() < 0.001);
    }

    #[test]
    fn moving_below_the_laptop_pans_without_clipping_or_rescaling() {
        let (mut draft, fit, mut motion, now) = setup();
        let first = motion.frame(3).unwrap();
        let anchor = motion.frame(1).unwrap();
        draft.begin(3);
        for i in 0..=120 {
            let progress = f64::from(i) / 120.;
            draft.drag_to((1728. * (1. - progress), 1117. * progress));
            motion.advance(&draft, fit, now, false);
            let (x, y, width, height) = motion.frame(3).unwrap();
            assert!(y >= parking::HEIGHT && y + height <= CANVAS.1);
            assert!(x >= 0. && x + width <= CANVAS.0);
            assert_eq!((width, height), (first.2, first.3));
            let relative = y - motion.frame(1).unwrap().1;
            assert!(
                (relative - (first.1 - anchor.1) - to_f32(1117. * progress * fit.scale)).abs()
                    < 0.001
            );
        }
        assert!(motion.pan.1 < 0.);
        let actual = motion.frame(3).unwrap();
        let expected = motion.projected(fit.place(&draft.rect(3).unwrap()));
        assert!((actual.0 - expected.0).hypot(actual.1 - expected.1) < 0.001);
    }

    #[test]
    fn dragging_during_settle_transition_settles_tiles_to_match_snap_fit() {
        let (mut draft, fit, mut motion, now) = setup();
        assert!(draft.begin(3));
        draft.drag_to((0., 1117.)).unwrap();
        draft.end();
        let fit_after = Fit::for_screens(&draft.tiles().iter().map(|t| t.rect).collect::<Vec<_>>());
        assert_ne!(fit_after.scale, fit.scale);
        assert!(motion.advance(&draft, fit_after, now, false));
        let half = now + SETTLE / 2;
        assert!(motion.advance(&draft, fit_after, half, false));
        assert_ne!(
            motion.frame(3),
            Some(fit_after.place(&draft.rect(3).unwrap()))
        );
        assert_ne!(
            motion.frame(1),
            Some(fit_after.place(&draft.rect(1).unwrap()))
        );

        assert!(draft.begin(3));
        draft.drag_to((1728., 0.)).unwrap();
        assert!(!motion.advance(&draft, fit_after, half, false));
        for id in [1, 2] {
            let expected = motion.projected(fit_after.place(&draft.rect(id).unwrap()));
            assert_eq!(motion.frame(id), Some(expected));
        }
        let actual = motion.frame(3).unwrap();
        let outline = motion.projected(fit_after.place(&draft.rect(3).unwrap()));
        assert!((actual.0 - outline.0).hypot(actual.1 - outline.1) < 0.001);
        assert_eq!((actual.2, actual.3), (outline.2, outline.3));

        draft.end();
        assert!(!motion.advance(&draft, fit_after, half, true));
        assert_eq!(
            motion.frame(3),
            Some(fit_after.place(&draft.rect(3).unwrap()))
        );
    }
}
