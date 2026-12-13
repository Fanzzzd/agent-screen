//! User-visible reasons an iOS stream is degraded or unavailable. Only the
//! `IosWda` route (`CoreMediaIO`, then WDA MJPEG) raises them.

use super::tiers::StreamFault;

/// User-visible reason why an iOS stream is degraded or unavailable (for
/// example macOS Camera permission denied/restricted, `CoreMediaIO` falling back
/// to slower WDA MJPEG, or WDA MJPEG port 9100 unavailable).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum PhoneStreamNotice {
    CameraPermissionDenied,
    CameraPermissionRestricted,
    CameraPermissionPending,
    CmioInUseByOtherApp,
    CmioAmbiguousDevice,
    CmioNoFramesTimeout,
    CmioUnavailable(String),
    /// Both `CoreMediaIO` (when local USB) and WDA MJPEG (port 9100) are
    /// unavailable; no HTTP `/screenshot` polling is run.
    StreamUnavailable {
        detail: String,
        needs_camera: bool,
    },
}

impl PhoneStreamNotice {
    /// Whether the notice points the user to macOS Camera permission settings.
    pub(crate) fn is_camera_permission(&self) -> bool {
        matches!(
            self,
            Self::CameraPermissionDenied
                | Self::CameraPermissionRestricted
                | Self::CameraPermissionPending
                | Self::StreamUnavailable {
                    needs_camera: true,
                    ..
                }
        )
    }

    /// Machine-readable code exposed via `debugPhones` (`phoneStreams[id].notice`).
    pub(crate) fn code(&self) -> &'static str {
        match self {
            Self::CameraPermissionDenied => "camera_denied",
            Self::CameraPermissionRestricted => "camera_restricted",
            Self::CameraPermissionPending => "camera_pending",
            Self::CmioInUseByOtherApp => "cmio_in_use",
            Self::CmioAmbiguousDevice => "cmio_ambiguous",
            Self::CmioNoFramesTimeout => "cmio_no_frames",
            Self::CmioUnavailable(_) => "cmio_unavailable",
            Self::StreamUnavailable { .. } => "stream_unavailable",
        }
    }

    /// Bilingual action button label `(English, Chinese)` for this notice.
    ///
    /// Camera-permission notices open System Settings; `CoreMediaIO` fallback
    /// notices offer `"Retry 60 FPS"` / `"重试 60 FPS"`; stream-unavailable
    /// notices without a Camera-TCC cause (including remote TCP iPhones that
    /// have no 60 FPS `CoreMediaIO` tier) offer `"Retry"` / `"重试"`.
    pub(crate) fn retry_label_en_zh(&self) -> (&'static str, &'static str) {
        if self.is_camera_permission() {
            return ("Open Camera Settings", "打开相机设置");
        }
        match self {
            Self::CmioInUseByOtherApp
            | Self::CmioAmbiguousDevice
            | Self::CmioNoFramesTimeout
            | Self::CmioUnavailable(_) => ("Retry 60 FPS", "重试 60 FPS"),
            Self::StreamUnavailable { .. } => ("Retry", "重试"),
            Self::CameraPermissionDenied
            | Self::CameraPermissionRestricted
            | Self::CameraPermissionPending => ("Open Camera Settings", "打开相机设置"),
        }
    }

    /// Localized action button label for this notice via [`crate::i18n::t`].
    pub(crate) fn retry_label(&self) -> &'static str {
        let (en, zh) = self.retry_label_en_zh();
        crate::i18n::t(en, zh)
    }
}

/// Combine a tier-0 degraded notice with the final tier's fault when every tier
/// fails, preserving `needs_camera: true` if tier 0 failed on Camera TCC.
pub(super) fn combine_unavailable_notice(
    degraded_notice: Option<&PhoneStreamNotice>,
    last_fault: Option<&StreamFault>,
) -> Option<PhoneStreamNotice> {
    let needs_camera = degraded_notice.is_some_and(PhoneStreamNotice::is_camera_permission);
    match last_fault.and_then(|f| f.notice.clone()) {
        Some(PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: nc,
        }) => Some(PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: nc || needs_camera,
        }),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unavailable(detail: &str, needs_camera: bool) -> PhoneStreamNotice {
        PhoneStreamNotice::StreamUnavailable {
            detail: detail.into(),
            needs_camera,
        }
    }

    #[test]
    fn stream_notice_retry_labels_distinguish_camera_cmio_and_remote_unavailable() {
        let camera = ("Open Camera Settings", "打开相机设置");
        let cmio = ("Retry 60 FPS", "重试 60 FPS");
        assert_eq!(
            PhoneStreamNotice::CameraPermissionDenied.retry_label_en_zh(),
            camera
        );
        assert_eq!(
            PhoneStreamNotice::CmioInUseByOtherApp.retry_label_en_zh(),
            cmio
        );
        assert_eq!(
            PhoneStreamNotice::CmioNoFramesTimeout.retry_label_en_zh(),
            cmio
        );
        assert_eq!(
            unavailable("port 9100 refused", true).retry_label_en_zh(),
            camera
        );
        assert_eq!(
            unavailable("connection refused", false).retry_label_en_zh(),
            ("Retry", "重试")
        );
    }

    #[test]
    fn combine_unavailable_notice_preserves_camera_tcc_requirement_only_when_relevant() {
        let mjpeg_fault = StreamFault {
            notice: Some(unavailable("port 9100 refused", false)),
            detail: "port 9100 refused".into(),
        };
        assert_eq!(
            combine_unavailable_notice(
                Some(&PhoneStreamNotice::CameraPermissionDenied),
                Some(&mjpeg_fault)
            ),
            Some(unavailable("port 9100 refused", true))
        );
        assert_eq!(
            combine_unavailable_notice(None, Some(&mjpeg_fault)),
            Some(unavailable("port 9100 refused", false))
        );
        let cd_fault = StreamFault {
            notice: None,
            detail: "CoreDevice stream not connected yet (Phase 3a)".into(),
        };
        assert_eq!(combine_unavailable_notice(None, Some(&cd_fault)), None);
    }
}
