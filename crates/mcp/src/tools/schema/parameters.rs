//! Shared parameter types for `schemars`-derived MCP tool schemas.

use schemars::JsonSchema;
use serde::Deserialize;

/// A `[x, y]` coordinate in screenshot pixels from the display's top-left corner.
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "[x, y] in screenshot pixels, from the display's top-left corner.")]
pub(super) struct Coordinate(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(length(min = 2, max = 2))]
    Vec<f64>,
);

/// A `[x0, y0, x1, y1]` region in screenshot pixels, for `zoom`.
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "[x0, y0, x1, y1] in screenshot pixels, for zoom.")]
pub(super) struct Region(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(length(min = 4, max = 4))]
    Vec<f64>,
);

/// The display handle returned by `create_display` or `use_display`.
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "The display handle returned by create_display or use_display.")]
pub(super) struct DisplayIdParam(#[expect(dead_code, reason = "schema-only field")] i64);

/// A window on your display, from `list_windows` or `launch_app`.
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "A window on your display, from list_windows or launch_app.")]
pub(super) struct WindowIdParam(#[expect(dead_code, reason = "schema-only field")] i64);

/// Levels to read below root in an accessibility tree.
#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Levels to read below root; 0 reads root-level elements only, and unnamed containers don't count. Default: all."
)]
pub(super) struct MaxDepthParam(#[expect(dead_code, reason = "schema-only field")] u32);

/// A bracketed element number used as the returned tree's root.
#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "A bracketed element number to use as the returned tree's root. Omit for the whole window. A stale number fails."
)]
pub(super) struct TreeRootParam(#[expect(dead_code, reason = "schema-only field")] u32);

/// Seconds to wait before giving up, 1 to 600 (default 100).
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "Seconds to wait before giving up, 1 to 600. Default 100.")]
pub(super) struct TimeoutSecondsParam(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(range(min = 1.0, max = 600.0))]
    f64,
);

/// Short intent tag (at most 40 chars) shown to waiting peer sessions and in the Input Queue UI.
#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Short intent tag (at most 40 chars) shown to waiting peer sessions and in the Input Queue UI."
)]
pub(super) struct PurposeParam(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(length(max = 40))]
    String,
);

/// Expected seconds needed (`1..=3600`).
#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "Expected seconds needed (1..=3600; <=30 marks a short visit that may jump ahead of longer waiters)."
)]
pub(super) struct ExpectSecondsParam(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(range(min = 1, max = 3600))]
    i64,
);

/// With `turn: free`, promise to yield within this many seconds.
#[derive(Deserialize, JsonSchema)]
#[schemars(
    description = "With turn: free, promise to yield within this many seconds (shown as eta to waiting peers)."
)]
pub(super) struct InSecondsParam(
    #[expect(dead_code, reason = "schema-only field")]
    #[schemars(range(min = 1, max = 3600))]
    i64,
);

/// With `turn: free`, yield as soon as the current step finishes.
#[derive(Deserialize, JsonSchema)]
#[schemars(description = "With turn: free, yield as soon as the current step finishes.")]
pub(super) struct AtStepEndParam(#[expect(dead_code, reason = "schema-only field")] bool);

/// A window turn state (ADR 0030).
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub(super) enum TurnParam {
    Use,
    Free,
    Done,
}

/// Element matcher used by `wait_for_change`'s `appears` and `disappears`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(dead_code, reason = "fields exist to derive the MCP tool JSON schema")]
pub(super) struct ElementMatchParam {
    #[schemars(
        description = "A role as the tree writes it, such as button, statictext or row; also matches a subrole."
    )]
    role: Option<String>,
    #[schemars(description = "Part of the element's label or value, in any case.")]
    text: Option<String>,
}
