//! Shared parameter types for `schemars`-derived MCP tool schemas and live deserialization.

use super::super::args::{whole_i64, whole_u32};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// [x, y] in screenshot pixels, from the display's top-left corner.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct Coordinate(
    #[schemars(with = "Vec<f64>", length(min = 2, max = 2))] pub(crate) [f64; 2],
);

/// [x0, y0, x1, y1] in screenshot pixels, for zoom.
#[derive(Clone, Copy, Serialize, Deserialize, JsonSchema)]
pub(crate) struct Region(
    #[schemars(with = "Vec<f64>", length(min = 4, max = 4))] pub(crate) [f64; 4],
);

/// The display handle returned by create_display or use_display.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct DisplayIdParam(#[serde(deserialize_with = "whole_i64")] pub(crate) i64);

/// A window on your display, from list_windows or launch_app.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct WindowIdParam(#[serde(deserialize_with = "whole_i64")] pub(crate) i64);

/// Levels to read below root; 0 reads root-level elements only, and unnamed containers don't count. Default: all.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct MaxDepthParam(#[serde(deserialize_with = "whole_u32")] pub(crate) u32);

/// A bracketed element number to use as the returned tree's root. Omit for the whole window. A stale number fails.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct TreeRootParam(#[serde(deserialize_with = "whole_u32")] pub(crate) u32);

/// Seconds to wait before giving up, 1 to 600. Default 100.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct TimeoutSecondsParam(#[schemars(range(min = 1.0, max = 600.0))] pub(crate) f64);

/// Short intent tag (at most 40 chars) shown to waiting peer sessions and in the Input Queue UI.
#[derive(Clone, Deserialize, JsonSchema)]
pub(crate) struct PurposeParam(#[schemars(length(max = 40))] pub(crate) String);

/// Expected seconds needed (1..=3600; <=30 marks a short visit that may jump ahead of longer waiters).
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct ExpectSecondsParam(
    #[serde(deserialize_with = "whole_i64")]
    #[schemars(range(min = 1, max = 3600))]
    pub(crate) i64,
);

/// With turn: free, promise to yield within this many seconds (shown as eta to waiting peers).
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct InSecondsParam(
    #[serde(deserialize_with = "whole_i64")]
    #[schemars(range(min = 1, max = 3600))]
    pub(crate) i64,
);

/// With turn: free, yield as soon as the current step finishes.
#[derive(Clone, Copy, Deserialize, JsonSchema)]
pub(crate) struct AtStepEndParam(pub(crate) bool);

/// Your state for this window (or every window on the display for computer / without window_id) once the call ends: use, free or done. See set_disposition.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, strum::AsRefStr)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub(crate) enum TurnParam {
    Use,
    Free,
    Done,
}

pub(crate) fn tree_scope(
    root: Option<TreeRootParam>,
    max_depth: Option<MaxDepthParam>,
) -> agent_screen_model::tree::Scope {
    agent_screen_model::tree::Scope {
        root: root.map(|r| r.0 as usize),
        max_depth: max_depth.map(|d| d.0 as usize),
    }
}

#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ElementMatchParam {
    /// A role as the tree writes it, such as button, statictext or row; also matches a subrole.
    pub(crate) role: Option<String>,
    /// Part of the element's label, value or help, in any case.
    pub(crate) text: Option<String>,
}
