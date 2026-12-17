//! Print a screen's edge outline as SVG path data, for checking it against
//! a bezel image (`tests/e2e/tools/edgefit.swift`).
//!
//! `cargo run -p agent-screen-model --example screen_edge -- WIDTH HEIGHT
//! SCALE PANEL_WIDTH PANEL_HEIGHT [NOTCH_LEFT NOTCH_RIGHT NOTCH_DEPTH]`
//!
//! Sizes in points, SCALE in panel pixels per point; the notch as `NSScreen`
//! reports it: where the top-left area ends and the top-right one starts.
//! With SCALE 1 and the panel's size, the path is in panel pixels.

use agent_screen_model::screen_edge::{Bezel, Notch, Screen, Segment, outline};
use std::fmt::Write as _;
use std::io::Write as _;
use std::process::ExitCode;

#[expect(
    clippy::disallowed_methods,
    reason = "CLI example reads command-line arguments"
)]
fn main() -> ExitCode {
    let args: Vec<f64> = std::env::args()
        .skip(1)
        .map(|a| a.parse().expect("numbers"))
        .collect();
    let [width, height, scale, panel_width, panel_height, ..] = args[..] else {
        let _ = writeln!(
            std::io::stderr(),
            "usage: screen_edge WIDTH HEIGHT SCALE PANEL_WIDTH PANEL_HEIGHT [NOTCH_LEFT NOTCH_RIGHT NOTCH_DEPTH]"
        )
        .ok();
        return ExitCode::from(2);
    };
    let notch = match args[5..] {
        [left, right, depth] => Some(Notch::from_areas(width, left, right, depth)),
        _ => None,
    };
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "CLI panel dimensions are positive whole pixels"
    )]
    let panel = (panel_width as u32, panel_height as u32);
    let path = outline(Screen {
        width,
        height,
        scale,
        bezel: Bezel::of_builtin(panel, notch.is_some()),
        notch,
    });
    let mut svg_path = format!("M {} {}", path.start.0, path.start.1);
    for seg in &path.segments {
        match *seg {
            Segment::Line((x, y)) => {
                let _ = write!(svg_path, " L {x} {y}").ok();
            }
            Segment::Curve(c1, c2, end) => {
                let _ = write!(
                    svg_path,
                    " C {} {} {} {} {} {}",
                    c1.0, c1.1, c2.0, c2.1, end.0, end.1
                )
                .ok();
            }
        }
    }
    let _ = writeln!(std::io::stdout(), "{svg_path} Z").ok();
    ExitCode::SUCCESS
}
