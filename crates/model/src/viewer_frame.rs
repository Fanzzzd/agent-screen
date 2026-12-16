//! Placement of an open Viewer when macOS rearranges the displays.

use crate::model::Rect;

/// The smallest correction to the card (without its shadow) that fits
/// it on one of the user's visible screens. Leave an on-screen card
/// alone, including one the user dragged to another screen.
pub fn after_screen_change(card: Rect, visible: impl Iterator<Item = Rect>) -> Option<Rect> {
    let distance = |r: &Rect| {
        let dx = r.x - card.x;
        let dy = r.y - card.y;
        let dw = r.width - card.width;
        let dh = r.height - card.height;
        dx * dx + dy * dy + dw * dw + dh * dh
    };
    visible
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .map(|area| card.kept_inside(&area))
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))
        .filter(|r| *r != card)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAIN: Rect = Rect::new(0.0, 54.0, 1280.0, 636.0);
    const CARD: Rect = Rect::new(854.0, 99.0, 794.0, 546.0);

    #[test]
    fn adding_a_display_pushed_the_right_controls_off_screen() {
        let corrected = Rect::new(486.0, 99.0, 794.0, 546.0);
        assert_eq!(
            after_screen_change(CARD, [MAIN].into_iter()),
            Some(corrected)
        );
        assert_eq!(after_screen_change(corrected, [MAIN].into_iter()), None);
    }

    #[test]
    fn a_viewer_on_another_screen_stays_there() {
        let left = MAIN.offset(-1280.0, 0.0);
        let screens = [MAIN, left];
        let dragged = CARD.offset(-1740.0, 0.0);
        assert_eq!(after_screen_change(dragged, screens.into_iter()), None);
        let past_left = dragged.offset(-500.0, 0.0);
        assert_eq!(
            after_screen_change(past_left, screens.into_iter()),
            Some(Rect {
                x: left.x,
                ..dragged
            })
        );
    }

    #[test]
    fn a_missing_screen_waits_and_a_smaller_screen_fits_the_card() {
        assert_eq!(after_screen_change(CARD, core::iter::empty()), None);
        let small = Rect::new(0.0, 0.0, 700.0, 500.0);
        assert_eq!(after_screen_change(CARD, [small].into_iter()), Some(small));
    }
}
