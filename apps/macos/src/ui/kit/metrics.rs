use agent_screen_model::continuous_corner::ContinuousCorner;
use agent_screen_ui::ButtonSize;
use gpui::{StyleRefinement, Styled, px};

#[test]
fn settings_and_cards_use_their_appkit_sizes() {
    use crate::ui::{kit, theme};
    let theme = theme::palette(false);
    let mut row = kit::small_key_button("row", "Continue", None, &theme, |_| {});
    let mut action = kit::key_button("action", "Continue", Some(theme.accent), &theme, |_| {});
    let mut card = kit::card_button("card", "Hand Over", kit::Tone::Orange, &theme);
    for (button, size) in [
        (&mut row, ButtonSize::Regular),
        (&mut action, ButtonSize::Large),
        (&mut card, ButtonSize::Large),
    ] {
        let style = button.style();
        assert_eq!(
            style.size.height,
            Some(px(size.height()).into()),
            "{size:?}"
        );
        assert_eq!(
            style.corner_radii.top_left,
            Some(px(size.radius()).into()),
            "{size:?}"
        );
    }
    assert_eq!(
        kit::button_row().style().size.height,
        card.style().size.height
    );
}

fn compare(reference: &str) {
    let mut rows = reference.lines();
    for size in [ButtonSize::Small, ButtonSize::Regular, ButtonSize::Large] {
        let row = rows.next().expect("missing AppKit size");
        let mut values = row.split_whitespace().map(|n| n.parse::<f32>().unwrap());
        let [height, font, inset, diagonal] =
            std::array::from_fn(|_| values.next().expect("incomplete AppKit size"));
        let style = size.style(StyleRefinement::default());
        assert_eq!(style.size.height, Some(px(height).into()));
        assert_eq!(style.text.font_size, Some(px(font).into()));
        let padding = Some(px(inset.round()).into());
        assert_eq!(style.padding.left, padding);
        assert_eq!(style.padding.right, padding);
        let r = Some(px(size.radius()).into());
        let corners = style.corner_radii;
        assert_eq!(
            [
                corners.top_left,
                corners.top_right,
                corners.bottom_left,
                corners.bottom_right
            ],
            [r; 4]
        );
        let corner = ContinuousCorner::fit(size.radius(), height).unwrap();
        let (edge, _) = corner.point(0.5);
        assert!(
            (edge - diagonal).abs() <= 0.25,
            "height {height}: edge {edge}, AppKit {diagonal}"
        );
    }
    assert!(rows.next().is_none());
}

#[test]
fn appkit_26_2_button_metrics() {
    compare("20 11 10.429 1.5\n24 13 12.253 1.75\n28 13 14.253 4");
}

#[test]
#[ignore = "requires the macOS 26 SDK and a WindowServer session"]
fn live_appkit_button_metrics() {
    let output = std::process::Command::new("swift")
        .arg(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../tests/e2e/tools/button-metrics.swift"
        ))
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    compare(std::str::from_utf8(&output.stdout).unwrap());
}
