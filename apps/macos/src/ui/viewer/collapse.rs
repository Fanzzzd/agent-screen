//! The Viewer's collapse animation (into the menu bar icon on the same screen,
//! or shrinking in place on another display). `Shell::close_viewer` sets
//! `collapsing` for a display and a phone alike and clears it, with the
//! phone it showed, once the card has shrunk away. Meanwhile the card keeps
//! drawing what it showed under a mask that takes every click and scroll.

use super::Viewer;
use gpui::{
    Context, InteractiveElement, IntoElement, ParentElement, Render, Styled, Window, div,
    prelude::FluentBuilder,
};

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let content = self.content(window, cx);
        div()
            .size_full()
            .relative()
            .child(content)
            .when(self.collapsing, |d| {
                d.child(div().absolute().inset_0().occlude())
            })
    }
}

impl Viewer {
    /// Whether input from the Viewer may reach phone `id`: only while the card
    /// shows it and isn't collapsing. A lift always goes, so no press is left
    /// held on the phone.
    pub(crate) fn takes_input(&self, id: &str, lift: bool) -> bool {
        accepts(self.phone.as_deref() == Some(id), self.collapsing, lift)
    }
}

fn accepts(shows: bool, collapsing: bool, lift: bool) -> bool {
    lift || (shows && !collapsing)
}

#[cfg(test)]
mod tests {
    use super::accepts;

    #[test]
    fn a_collapsing_card_takes_only_the_lift() {
        assert!(accepts(true, false, false));
        assert!(!accepts(true, true, false));
        assert!(accepts(true, true, true));
    }

    #[test]
    fn input_for_a_phone_the_card_does_not_show_is_dropped_except_the_lift() {
        assert!(!accepts(false, false, false));
        assert!(accepts(false, false, true));
    }
}
