//! Phone stream notices: why a USB iPhone's picture runs degraded.

use super::{PHONE_INSET, Viewer, measure};
use crate::i18n::t;
use crate::phone::stream::PhoneStreamNotice;
use crate::ui::shell::{Shell, tell};
use crate::ui::theme::Theme;
use agent_screen_model::phone::PhoneId;
use gpui::{
    Context, InteractiveElement, IntoElement, MouseButton, ParentElement, Role,
    StatefulInteractiveElement, Styled, WeakEntity, div, px, svg,
};

/// Concise bilingual explanation for a degraded USB iPhone capture stream.
pub(crate) fn phone_stream_notice_text(notice: &PhoneStreamNotice) -> String {
    match notice {
        PhoneStreamNotice::CameraPermissionDenied => t(
            "Running in slower MJPEG mode. Allow Camera in System Settings -> Privacy & Security -> Camera for 60 FPS.",
            "当前为低帧率 MJPEG 模式。请在“系统设置 -> 隐私与安全性 -> 相机”中允许访问以启用 60 FPS。",
        )
        .to_string(),
        PhoneStreamNotice::CameraPermissionRestricted => t(
            "Running in slower MJPEG mode: Camera access is restricted in System Settings -> Privacy & Security -> Camera.",
            "当前为低帧率 MJPEG 模式：“系统设置 -> 隐私与安全性 -> 相机”访问受限。",
        )
        .to_string(),
        PhoneStreamNotice::CameraPermissionPending => t(
            "Running in slower MJPEG mode. Allow Camera permission to enable 60 FPS USB capture.",
            "当前为低帧率 MJPEG 模式，允许相机权限后即可启用 60 FPS USB 捕获。",
        )
        .to_string(),
        PhoneStreamNotice::CmioInUseByOtherApp => t(
            "Running in slower MJPEG mode: another app is using this iPhone’s USB video capture.",
            "当前为低帧率 MJPEG 模式：其他 app 正在占用这台 iPhone 的 USB 视频捕获。",
        )
        .to_string(),
        PhoneStreamNotice::CmioAmbiguousDevice => t(
            "Running in slower MJPEG mode: multiple USB iPhones share the same name in CoreMediaIO.",
            "当前为低帧率 MJPEG 模式：多台 USB iPhone 名称相同，CoreMediaIO 无法区分。",
        )
        .to_string(),
        PhoneStreamNotice::CmioNoFramesTimeout => t(
            "Running in slower MJPEG mode: 60 FPS USB capture got no frames (iPhone may be locked or idle).",
            "当前为低帧率 MJPEG 模式：60 FPS USB 捕获未收到画面（iPhone 可能已锁屏或息屏）。",
        )
        .to_string(),
        PhoneStreamNotice::CmioUnavailable(reason) => tf!(
            "Running in slower MJPEG mode: 60 FPS USB capture unavailable ({reason}).",
            "当前为低帧率 MJPEG 模式：60 FPS USB 捕获不可用（{reason}）。"
        ),
        PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: true,
        } => tf!(
            "Live stream unavailable ({detail}). Allow Camera in System Settings -> Privacy & Security -> Camera for 60 FPS USB capture.",
            "实时画面不可用（{detail}）。请在“系统设置 -> 隐私与安全性 -> 相机”中允许访问以启用 60 FPS USB 捕获。"
        ),
        PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: false,
        } => tf!(
            "Live stream unavailable: WDA MJPEG failed ({detail}).",
            "实时画面不可用：WDA MJPEG 连接失败（{detail}）。"
        ),
    }
}

/// Non-blocking inline banner between the phone Viewer header and screen
/// whenever a local USB iPhone cannot use 60 FPS `CoreMediaIO` capture.
pub(super) fn phone_stream_notice_banner(
    phone_id: PhoneId,
    notice: PhoneStreamNotice,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
    cx: &mut Context<Viewer>,
) -> impl IntoElement {
    let text = phone_stream_notice_text(&notice);
    let action = notice_action(phone_id.clone(), &notice, theme, shell);
    let dismiss = notice_dismiss(phone_id, notice, theme, cx);

    div()
        .id("phone-stream-notice")
        .relative()
        .flex_none()
        .mx(px(PHONE_INSET))
        .mb(px(6.))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(10.))
        .bg(theme.orange.opacity(0.11))
        .border_1()
        .border_color(theme.orange.opacity(0.28))
        .flex()
        .items_start()
        .gap(px(7.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            svg()
                .path("icons/alert.svg")
                .flex_none()
                .mt(px(1.))
                .size(px(13.))
                .text_color(theme.orange),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(14.5))
                        .text_color(theme.label)
                        .child(text),
                )
                .child(div().flex().items_center().gap(px(6.)).child(action)),
        )
        .child(dismiss)
        .child(measure("phone-stream-notice"))
}

/// The banner's action: open Camera settings, or reconnect the phone.
fn notice_action(
    phone_id: PhoneId,
    notice: &PhoneStreamNotice,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement + use<> {
    let is_camera = notice.is_camera_permission();
    let action_label = notice.retry_label();
    let action_shell = shell.clone();
    let action_pid = phone_id;
    div()
        .id("phone-stream-notice-action")
        .relative()
        .role(Role::Button)
        .aria_label(action_label)
        .h(px(22.))
        .px(px(9.))
        .rounded(px(6.))
        .bg(theme.orange.opacity(0.18))
        .hover(|s| s.bg(theme.orange.opacity(0.28)))
        .active(|s| s.opacity(0.75))
        .flex()
        .items_center()
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.label)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            if is_camera {
                tell(&action_shell, cx, |shell, cx| {
                    shell.open_camera_settings(cx);
                });
            } else {
                let pid = action_pid.clone();
                tell(&action_shell, cx, move |shell, cx| {
                    shell.reconnect_phone(&pid, cx);
                });
            }
        })
        .child(action_label)
        .child(measure("phone-stream-notice-action"))
}

/// The banner's close button, which hides this notice until it changes.
fn notice_dismiss(
    dismiss_pid: PhoneId,
    dismiss_notice: PhoneStreamNotice,
    theme: &Theme,
    cx: &mut Context<Viewer>,
) -> impl IntoElement + use<> {
    div()
        .id("phone-stream-notice-dismiss")
        .relative()
        .role(Role::Button)
        .aria_label(t("Dismiss", "关闭提示"))
        .tooltip(|_, cx| crate::ui::shell::hint(t("Dismiss", "关闭提示"), cx))
        .tooltip_show_delay(crate::ui::shell::HINT_DELAY)
        .flex_none()
        .size(px(20.))
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .hover(|s| s.bg(theme.control_hover))
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(cx.listener(move |viewer, _, _, cx| {
            cx.stop_propagation();
            viewer.phone_stream_notice_preview = None;
            viewer.phone_stream_notice_dismissed =
                Some((dismiss_pid.clone(), dismiss_notice.clone()));
            cx.notify();
        }))
        .child(
            svg()
                .path("icons/close.svg")
                .size(px(10.))
                .text_color(theme.secondary),
        )
        .child(measure("phone-stream-notice-dismiss"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phone_stream_notice_copy_explains_camera_permission_and_fallback_reason() {
        let denied = phone_stream_notice_text(&PhoneStreamNotice::CameraPermissionDenied);
        assert!(
            denied.contains("System Settings -> Privacy & Security -> Camera")
                || denied.contains("系统设置 -> 隐私与安全性 -> 相机"),
            "camera denied notice should direct user to Camera privacy settings: {denied}"
        );

        let fallback = phone_stream_notice_text(&PhoneStreamNotice::CmioUnavailable(
            "device disconnected".into(),
        ));
        assert!(
            fallback.contains("device disconnected"),
            "fallback notice must include concrete failure reason: {fallback}"
        );

        let unavailable_camera = phone_stream_notice_text(&PhoneStreamNotice::StreamUnavailable {
            detail: "port 9100 refused".into(),
            needs_camera: true,
        });
        assert!(
            unavailable_camera.contains("port 9100 refused")
                && (unavailable_camera.contains("System Settings -> Privacy & Security -> Camera")
                    || unavailable_camera.contains("系统设置 -> 隐私与安全性 -> 相机")),
            "stream unavailable notice with camera needed must include both reason and Camera settings: {unavailable_camera}"
        );

        let unavailable_mjpeg = phone_stream_notice_text(&PhoneStreamNotice::StreamUnavailable {
            detail: "port 9100 closed".into(),
            needs_camera: false,
        });
        assert!(
            unavailable_mjpeg.contains("port 9100 closed"),
            "stream unavailable notice must include concrete failure reason: {unavailable_mjpeg}"
        );
    }
}
