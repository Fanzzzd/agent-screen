//! The input method composes in the Viewer (ADR 0008).

use super::Viewer;
use crate::mac::viewer_input;
use gpui::{Bounds, Context, EntityInputHandler, Pixels, UTF16Selection, Window, point, px, size};
use std::ops::Range;

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The input method composes in the Viewer: its text stays here, marked,
/// until the user picks, and only the finished text goes to the target
/// (ADR 0008, issue #117). The document is the marked text alone, since
/// the target's text is the target's.
impl EntityInputHandler for Viewer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self
            .marked
            .as_ref()
            .map(|(text, _)| text.encode_utf16().collect())
            .unwrap_or_default();
        let end = range.end.min(units.len());
        let start = range.start.min(end);
        *adjusted = Some(start..end);
        Some(String::from_utf16_lossy(&units[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = match &self.marked {
            Some((text, selected)) => selected.clone().unwrap_or_else(|| {
                let end = utf16_len(text);
                end..end
            }),
            None => 0..0,
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|(text, _)| 0..utf16_len(text))
    }

    /// AppKit's unmark accepts the marked text as typed.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((text, _)) = self.marked.take() {
            viewer_input::commit(&text);
            cx.notify();
        }
    }

    /// The target gets the text. A range outside the marked text names
    /// text already sent, which the Viewer can't take back: sending the
    /// correction too would type it twice, so it is left out.
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.marked.take().is_some();
        cx.notify();
        if !composing && range.is_some_and(|r| !r.is_empty()) {
            tracing::warn!("viewer: input method replaced text already sent; left out");
            viewer_input::ignored();
            return;
        }
        viewer_input::commit(text);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| (text.to_string(), selected));
        viewer_input::set_marked((!text.is_empty()).then_some(text));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        #[expect(clippy::cast_possible_truncation, reason = "window points fit f32")]
        let [x, y, width, height] = viewer_input::caret_in_window()?.map(|v| v as f32);
        Some(Bounds::new(
            point(px(x), px(y)),
            size(px(width.max(1.)), px(height.max(1.))),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}
