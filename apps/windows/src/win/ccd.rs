//! Windows CCD (Connecting & Configuring Displays) topology query and parking layout.
//!
//! Queries active display paths via `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)`,
//! resolves a `SudoVDA` `(AdapterLuid, TargetId)` to its active GDI device name
//! (`\\.\DISPLAYx`) and desktop rectangle, and computes non-overlapping off-side
//! parking positions for Agent Displays so user cursor travel stays undisturbed.

use crate::win::sudovda::AdapterLuid;
use agent_screen_model::arrangement::{Role, Screen, Side, plan};
use agent_screen_model::model::Rect;
use serde::{Deserialize, Serialize};
use std::io;
use thiserror::Error;

/// Axis-aligned pixel rectangle in Windows virtual-screen coordinates
/// (primary monitor top-left is `(0, 0)`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenRect {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
}

impl ScreenRect {
    pub const fn new(x: i32, y: i32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.width.cast_signed())
    }

    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.height.cast_signed())
    }

    pub const fn contains_point(self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }

    /// This area with the part of `frame` outside `shown` added on each side.
    #[must_use]
    pub fn grown_by_border(self, frame: Self, shown: Self) -> Self {
        let left = (shown.x - frame.x).max(0);
        let top = (shown.y - frame.y).max(0);
        let right = (frame.right() - shown.right()).max(0);
        let bottom = (frame.bottom() - shown.bottom()).max(0);
        Self::new(
            self.x - left,
            self.y - top,
            self.width + (left + right).unsigned_abs(),
            self.height + (top + bottom).unsigned_abs(),
        )
    }

    pub const fn contains(self, other: Self) -> bool {
        other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }
}

/// Active Windows display described by CCD (`QueryDisplayConfig`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveDisplay {
    pub adapter_luid: AdapterLuid,
    pub source_id: u32,
    pub target_id: u32,
    /// GDI device name such as `\\.\DISPLAY1`.
    pub device_name: String,
    /// Friendly monitor name from EDID / driver if available.
    pub friendly_name: String,
    pub bounds: ScreenRect,
    pub primary: bool,
    pub refresh_hz: u32,
}

/// Compute a corner-parked virtual-screen origin for an Agent Display of size
/// `(width, height)` beside `existing` user monitors, reusing the shared
/// `agent_screen_model::arrangement::plan` rule so displays touch only at a
/// corner and never along an edge.
pub fn compute_park_origin(
    existing: &[ScreenRect],
    width: u32,
    height: u32,
    side: Side,
) -> (i32, i32) {
    if existing.is_empty() {
        return (0, 0);
    }
    let mut screens: Vec<Screen> = existing
        .iter()
        .enumerate()
        .map(|(idx, r)| Screen {
            id: u32::try_from(idx + 1).unwrap_or(u32::MAX),
            rect: Rect::new(
                f64::from(r.x),
                f64::from(r.y),
                f64::from(r.width),
                f64::from(r.height),
            ),
            role: Role::User,
        })
        .collect();
    let new_id = u32::try_from(screens.len() + 1).unwrap_or(u32::MAX);
    screens.push(Screen {
        id: new_id,
        rect: Rect::new(0.0, 0.0, f64::from(width), f64::from(height)),
        role: Role::Ours { order: 1 },
    });
    if let Some((x, y)) = plan(&screens, side)
        .into_iter()
        .find(|(id, _)| *id == new_id)
        .map(|(_, (x, y))| (f64_to_i32(x), f64_to_i32(y)))
    {
        return (x, y);
    }
    let min_x = existing.iter().map(|r| r.x).min().unwrap_or(0);
    let max_x = existing.iter().map(|r| r.right()).max().unwrap_or(0);
    let min_y = existing.iter().map(|r| r.y).min().unwrap_or(0);
    let x = match side {
        Side::Right => max_x,
        Side::Left => min_x.saturating_sub(width.cast_signed()),
    };
    (x, min_y.saturating_sub(height.cast_signed()))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "screen coordinates are bounded to i32 pixel space"
)]
fn f64_to_i32(v: f64) -> i32 {
    v.round().clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

/// Find the active display matching a `SudoVDA` `(AdapterLuid, TargetId)` pair.
pub fn find_by_target(
    displays: &[ActiveDisplay],
    adapter_luid: AdapterLuid,
    target_id: u32,
) -> Option<&ActiveDisplay> {
    displays
        .iter()
        .find(|d| d.adapter_luid == adapter_luid && d.target_id == target_id)
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum CcdError {
    #[error("CCD API failed: {0}")]
    Io(String),
    #[error("display ({adapter_luid:?}, target {target_id}) was not found in active CCD paths")]
    NotFound {
        adapter_luid: AdapterLuid,
        target_id: u32,
    },
    #[error(
        "display ({adapter_luid:?}, target {target_id}) shares source {source_id} with another active display (cloned topology)"
    )]
    SharedSource {
        adapter_luid: AdapterLuid,
        target_id: u32,
        source_id: u32,
    },
    #[error("refusing to move primary display ({adapter_luid:?}, target {target_id})")]
    PrimaryDisplayRefused {
        adapter_luid: AdapterLuid,
        target_id: u32,
    },
    #[error("SetDisplayConfig verification failed: {0}")]
    VerificationFailed(String),
    #[error("CCD display topology APIs are only available on Windows")]
    UnsupportedPlatform,
}

impl From<io::Error> for CcdError {
    fn from(err: io::Error) -> Self {
        Self::Io(err.to_string())
    }
}

/// Pure topology view of one active CCD path used to validate non-destructive
/// source-mode position updates before calling `SetDisplayConfig`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathTopology {
    pub target_adapter: AdapterLuid,
    pub target_id: u32,
    pub source_adapter: AdapterLuid,
    pub source_id: u32,
    pub source_mode_idx: usize,
    pub is_primary: bool,
}

/// Validate that `(adapter_luid, target_id)` has an independent, non-primary
/// source mode before mutating its position, returning its `source_mode_idx`.
pub fn validate_position_update(
    paths: &[PathTopology],
    adapter_luid: AdapterLuid,
    target_id: u32,
) -> Result<usize, CcdError> {
    let target = paths
        .iter()
        .find(|p| p.target_adapter == adapter_luid && p.target_id == target_id)
        .ok_or(CcdError::NotFound {
            adapter_luid,
            target_id,
        })?;
    if target.is_primary {
        return Err(CcdError::PrimaryDisplayRefused {
            adapter_luid,
            target_id,
        });
    }
    let shared_count = paths
        .iter()
        .filter(|p| {
            (p.source_adapter == target.source_adapter && p.source_id == target.source_id)
                || p.source_mode_idx == target.source_mode_idx
        })
        .count();
    if shared_count > 1 {
        return Err(CcdError::SharedSource {
            adapter_luid,
            target_id,
            source_id: target.source_id,
        });
    }
    Ok(target.source_mode_idx)
}

/// Query all active displays from Windows CCD.
pub fn query_active_displays() -> Result<Vec<ActiveDisplay>, CcdError> {
    #[cfg(windows)]
    {
        win_impl::query_active_displays()
    }
    #[cfg(not(windows))]
    {
        Err(CcdError::UnsupportedPlatform)
    }
}

/// Move an active display source `(adapter_luid, target_id)` to `(x, y)` using `SetDisplayConfig`.
pub fn set_display_position(
    adapter_luid: AdapterLuid,
    target_id: u32,
    x: i32,
    y: i32,
) -> Result<(), CcdError> {
    #[cfg(windows)]
    {
        win_impl::set_display_position(adapter_luid, target_id, x, y)
    }
    #[cfg(not(windows))]
    {
        let _ = (adapter_luid, target_id, x, y);
        Err(CcdError::UnsupportedPlatform)
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{ActiveDisplay, CcdError, PathTopology, ScreenRect, validate_position_update};
    use crate::win::sudovda::AdapterLuid;
    use std::io;
    use std::ptr::null_mut;
    use windows_sys::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS,
        QueryDisplayConfig, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_USE_SUPPLIED_DISPLAY_CONFIG,
        SetDisplayConfig,
    };
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, LUID};

    fn from_luid(luid: LUID) -> AdapterLuid {
        AdapterLuid {
            low_part: luid.LowPart,
            high_part: luid.HighPart,
        }
    }

    fn utf16_z_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        String::from_utf16_lossy(&buf[..len])
    }

    fn query_raw() -> Result<(Vec<DISPLAYCONFIG_PATH_INFO>, Vec<DISPLAYCONFIG_MODE_INFO>), CcdError>
    {
        // Display topology can change between GetDisplayConfigBufferSizes and QueryDisplayConfig.
        for _ in 0..4 {
            let mut path_count = 0u32;
            let mut mode_count = 0u32;
            // SAFETY: Standard Win32 query writing into two `u32` out-parameters.
            let status = unsafe {
                GetDisplayConfigBufferSizes(
                    QDC_ONLY_ACTIVE_PATHS,
                    &raw mut path_count,
                    &raw mut mode_count,
                )
            };
            if status != ERROR_SUCCESS {
                return Err(CcdError::from(io::Error::from_raw_os_error(
                    status.cast_signed(),
                )));
            }
            // SAFETY: `DISPLAYCONFIG_PATH_INFO` is a plain Win32 C struct safe to zero-initialize.
            let zero_path: DISPLAYCONFIG_PATH_INFO = unsafe { std::mem::zeroed() };
            let mut paths = vec![zero_path; path_count as usize];
            // SAFETY: `DISPLAYCONFIG_MODE_INFO` is a plain Win32 C struct safe to zero-initialize.
            let zero_mode: DISPLAYCONFIG_MODE_INFO = unsafe { std::mem::zeroed() };
            let mut modes = vec![zero_mode; mode_count as usize];
            // SAFETY: Buffers have exact capacities matching `path_count` and `mode_count`.
            let status = unsafe {
                QueryDisplayConfig(
                    QDC_ONLY_ACTIVE_PATHS,
                    &raw mut path_count,
                    paths.as_mut_ptr(),
                    &raw mut mode_count,
                    modes.as_mut_ptr(),
                    null_mut(),
                )
            };
            if status == ERROR_INSUFFICIENT_BUFFER {
                continue;
            }
            if status != ERROR_SUCCESS {
                return Err(CcdError::from(io::Error::from_raw_os_error(
                    status.cast_signed(),
                )));
            }
            paths.truncate(path_count as usize);
            modes.truncate(mode_count as usize);
            return Ok((paths, modes));
        }
        Err(CcdError::from(io::Error::new(
            io::ErrorKind::Interrupted,
            "display configuration changed repeatedly during QueryDisplayConfig",
        )))
    }

    fn source_device_name(adapter: LUID, source_id: u32) -> String {
        // SAFETY: `DISPLAYCONFIG_SOURCE_DEVICE_NAME` is a plain C struct safe to zero-initialize.
        let mut req: DISPLAYCONFIG_SOURCE_DEVICE_NAME = unsafe { std::mem::zeroed() };
        req.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
        req.header.size = u32::try_from(size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>()).unwrap_or(0);
        req.header.adapterId = adapter;
        req.header.id = source_id;
        // SAFETY: `req.header` matches the exact struct type and size.
        let status = unsafe { DisplayConfigGetDeviceInfo(&raw mut req.header) };
        if status == ERROR_SUCCESS.cast_signed() {
            utf16_z_to_string(&req.viewGdiDeviceName)
        } else {
            String::new()
        }
    }

    fn target_friendly_name(adapter: LUID, target_id: u32) -> String {
        // SAFETY: `DISPLAYCONFIG_TARGET_DEVICE_NAME` is a plain C struct safe to zero-initialize.
        let mut req: DISPLAYCONFIG_TARGET_DEVICE_NAME = unsafe { std::mem::zeroed() };
        req.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        req.header.size = u32::try_from(size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>()).unwrap_or(0);
        req.header.adapterId = adapter;
        req.header.id = target_id;
        // SAFETY: `req.header` matches the exact struct type and size.
        let status = unsafe { DisplayConfigGetDeviceInfo(&raw mut req.header) };
        if status == ERROR_SUCCESS.cast_signed() {
            utf16_z_to_string(&req.monitorFriendlyDeviceName)
        } else {
            String::new()
        }
    }

    pub(super) fn query_active_displays() -> Result<Vec<ActiveDisplay>, CcdError> {
        let (paths, modes) = query_raw()?;
        let mut out = Vec::with_capacity(paths.len());
        for path in &paths {
            let adapter = path.targetInfo.adapterId;
            let source_id = path.sourceInfo.id;
            let target_id = path.targetInfo.id;

            // SAFETY: Accessing the union field `modeInfoIdx` is valid for standard CCD paths
            // returned by `QueryDisplayConfig(QDC_ONLY_ACTIVE_PATHS)`.
            let source_idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            let bounds = modes
                .get(source_idx)
                .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
                .map(|m| {
                    // SAFETY: `infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE` selects `sourceMode`.
                    let sm = unsafe { m.Anonymous.sourceMode };
                    ScreenRect::new(sm.position.x, sm.position.y, sm.width, sm.height)
                })
                .unwrap_or_default();

            let den = path.targetInfo.refreshRate.Denominator;
            let refresh_hz = path
                .targetInfo
                .refreshRate
                .Numerator
                .saturating_add(den / 2)
                .checked_div(den)
                .unwrap_or(60);

            let device_name = source_device_name(path.sourceInfo.adapterId, source_id);
            let friendly_name = target_friendly_name(adapter, target_id);
            let primary = bounds.x == 0 && bounds.y == 0 && bounds.width > 0 && bounds.height > 0;

            out.push(ActiveDisplay {
                adapter_luid: from_luid(adapter),
                source_id,
                target_id,
                device_name,
                friendly_name,
                bounds,
                primary,
                refresh_hz,
            });
        }
        Ok(out)
    }

    pub(super) fn set_display_position(
        adapter_luid: AdapterLuid,
        target_id: u32,
        x: i32,
        y: i32,
    ) -> Result<(), CcdError> {
        let (paths, mut modes) = query_raw()?;
        let mut topology = Vec::with_capacity(paths.len());
        let mut primary_before: Option<(AdapterLuid, u32)> = None;
        for path in &paths {
            // SAFETY: Reading `modeInfoIdx` on an active path returned by `QueryDisplayConfig`.
            let source_idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
            let is_primary = modes
                .get(source_idx)
                .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
                .is_some_and(|m| {
                    // SAFETY: `infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE` selects `sourceMode`.
                    let sm = unsafe { m.Anonymous.sourceMode };
                    sm.position.x == 0 && sm.position.y == 0 && sm.width > 0 && sm.height > 0
                });
            let target_adapter = from_luid(path.targetInfo.adapterId);
            if is_primary && primary_before.is_none() {
                primary_before = Some((target_adapter, path.targetInfo.id));
            }
            topology.push(PathTopology {
                target_adapter,
                target_id: path.targetInfo.id,
                source_adapter: from_luid(path.sourceInfo.adapterId),
                source_id: path.sourceInfo.id,
                source_mode_idx: source_idx,
                is_primary,
            });
        }

        let source_idx = validate_position_update(&topology, adapter_luid, target_id)?;
        let Some(mode) = modes
            .get_mut(source_idx)
            .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        else {
            return Err(CcdError::NotFound {
                adapter_luid,
                target_id,
            });
        };
        mode.Anonymous.sourceMode.position.x = x;
        mode.Anonymous.sourceMode.position.y = y;

        let path_count = u32::try_from(paths.len()).unwrap_or(0);
        let mode_count = u32::try_from(modes.len()).unwrap_or(0);
        // SAFETY: `paths` and `modes` came from `QueryDisplayConfig` with only one
        // verified independent non-primary source position updated.
        let status = unsafe {
            SetDisplayConfig(
                path_count,
                paths.as_ptr(),
                mode_count,
                modes.as_ptr(),
                SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_ALLOW_CHANGES,
            )
        };
        if status != ERROR_SUCCESS.cast_signed() {
            return Err(CcdError::from(io::Error::from_raw_os_error(status)));
        }

        // Verify applied coordinates and primary monitor preservation.
        let after = query_active_displays()?;
        let Some(applied) = super::find_by_target(&after, adapter_luid, target_id) else {
            return Err(CcdError::VerificationFailed(
                "target display disappeared after SetDisplayConfig".into(),
            ));
        };
        if applied.bounds.x != x || applied.bounds.y != y {
            return Err(CcdError::VerificationFailed(format!(
                "expected origin ({x}, {y}), got ({}, {})",
                applied.bounds.x, applied.bounds.y
            )));
        }
        if let Some((prim_luid, prim_target)) = primary_before {
            let still_primary = super::find_by_target(&after, prim_luid, prim_target)
                .is_some_and(|d| d.primary && d.bounds.x == 0 && d.bounds.y == 0);
            if !still_primary {
                return Err(CcdError::VerificationFailed(
                    "primary display origin changed after SetDisplayConfig".into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn park_origin_places_display_at_corner_outside_existing_monitors() {
        let primary = ScreenRect::new(0, 0, 2560, 1440);
        let left_user = ScreenRect::new(-1920, 100, 1920, 1080);

        // Off the top-right corner of the rightmost display (2560, 0) -> (2560, -900).
        assert_eq!(
            compute_park_origin(&[primary, left_user], 1440, 900, Side::Right),
            (2560, -900)
        );
        // Off the top-left corner of the leftmost display (-1920, 100) -> (-3360, -800).
        assert_eq!(
            compute_park_origin(&[primary, left_user], 1440, 900, Side::Left),
            (-3360, -800)
        );
    }

    #[test]
    fn find_by_target_matches_both_adapter_luid_and_target_id() {
        let a = AdapterLuid {
            low_part: 100,
            high_part: 0,
        };
        let b = AdapterLuid {
            low_part: 200,
            high_part: 0,
        };
        let displays = vec![
            ActiveDisplay {
                adapter_luid: a,
                source_id: 0,
                target_id: 7,
                device_name: r"\\.\DISPLAY1".into(),
                friendly_name: "Primary".into(),
                bounds: ScreenRect::new(0, 0, 1920, 1080),
                primary: true,
                refresh_hz: 60,
            },
            ActiveDisplay {
                adapter_luid: b,
                source_id: 1,
                target_id: 7,
                device_name: r"\\.\DISPLAY2".into(),
                friendly_name: "Agent".into(),
                bounds: ScreenRect::new(1920, 0, 1440, 900),
                primary: false,
                refresh_hz: 60,
            },
        ];
        assert_eq!(
            find_by_target(&displays, b, 7).map(|d| d.device_name.as_str()),
            Some(r"\\.\DISPLAY2")
        );
        assert!(find_by_target(&displays, a, 9).is_none());
    }

    #[test]
    fn validate_position_update_rejects_cloned_and_primary_sources() {
        let a = AdapterLuid {
            low_part: 1,
            high_part: 0,
        };
        let b = AdapterLuid {
            low_part: 2,
            high_part: 0,
        };
        // Cloned virtual target sharing source_id 0 with primary monitor.
        let cloned = vec![
            PathTopology {
                target_adapter: a,
                target_id: 10,
                source_adapter: a,
                source_id: 0,
                source_mode_idx: 0,
                is_primary: true,
            },
            PathTopology {
                target_adapter: a,
                target_id: 11,
                source_adapter: a,
                source_id: 0,
                source_mode_idx: 0,
                is_primary: false,
            },
        ];
        assert_eq!(
            validate_position_update(&cloned, a, 10),
            Err(CcdError::PrimaryDisplayRefused {
                adapter_luid: a,
                target_id: 10,
            })
        );
        assert_eq!(
            validate_position_update(&cloned, a, 11),
            Err(CcdError::SharedSource {
                adapter_luid: a,
                target_id: 11,
                source_id: 0,
            })
        );

        // Independent extended virtual target passes and returns its source mode index.
        let extended = vec![
            PathTopology {
                target_adapter: a,
                target_id: 10,
                source_adapter: a,
                source_id: 0,
                source_mode_idx: 0,
                is_primary: true,
            },
            PathTopology {
                target_adapter: b,
                target_id: 20,
                source_adapter: b,
                source_id: 1,
                source_mode_idx: 3,
                is_primary: false,
            },
        ];
        assert_eq!(validate_position_update(&extended, b, 20), Ok(3));
    }

    #[cfg(windows)]
    #[test]
    fn query_active_displays_runs_on_windows_runner() {
        // GitHub Windows runners may be headless (0 paths) or have a virtual display;
        // either way QueryDisplayConfig must succeed cleanly.
        let displays = query_active_displays().expect("QueryDisplayConfig");
        for d in &displays {
            assert!(d.refresh_hz > 0);
        }
    }
}
