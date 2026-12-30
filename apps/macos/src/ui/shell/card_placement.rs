//! Native callbacks belong to the request that scheduled them. The Help
//! Card reuses one window, even after the original request has ended.
use objc2_foundation::NSRect;
use std::rc::Rc;

#[must_use]
pub(super) struct CardPlacement {
    pub(super) frame: NSRect,
    lifetime: Rc<()>,
}

impl CardPlacement {
    pub(super) fn new(frame: NSRect) -> Self {
        Self {
            frame,
            lifetime: Rc::new(()),
        }
    }

    pub(super) fn guard<F: FnOnce() + 'static>(&self, action: F) -> impl FnOnce() + use<F> {
        let current = Rc::downgrade(&self.lifetime);
        move || {
            if current.upgrade().is_some() {
                action();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CardPlacement, NSRect};
    use std::cell::Cell;
    use std::rc::Rc;

    #[test]
    fn only_the_current_card_can_show_or_resize_the_shared_window() {
        let effects = Rc::new(Cell::new(0));
        let schedule = |card: &CardPlacement, effect| {
            let effects = effects.clone();
            card.guard(move || effects.set(effects.get() + effect))
        };
        let old = CardPlacement::new(NSRect::ZERO);
        let show = schedule(&old, 1);
        let resize = schedule(&old, 2);
        drop(old);
        show();
        assert_eq!(effects.get(), 0);
        let next = CardPlacement::new(NSRect::ZERO);
        schedule(&next, 4)();
        resize();
        assert_eq!(effects.get(), 4);
    }
}
