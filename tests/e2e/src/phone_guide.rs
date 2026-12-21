//! The action to take now, driven by the same steps that check the phone.

use crate::{countdown, input::send_guide, language};
use agent_screen_model::i18n::Lang;
use std::time::Duration;

#[derive(Clone, Copy)]
pub enum PhoneStep {
    Connect(Duration),
    Unlock(Duration),
    CheckVideo,
    Unplug(Duration),
    Disconnected,
    Reconnect(Duration),
    Recover,
    Restored,
    Video,
    Gesture,
    Snapshot,
    Release,
}

impl PhoneStep {
    pub fn show(self) {
        countdown();
        let message = self.message(language());
        if let Some((_, instruction)) = self.message(Lang::En).split_once('\t') {
            crate::e2e_println!("{}", instruction.replace('\t', "  "));
        }
        send_guide(&message);
    }

    fn instruction(self, lang: Lang) -> (&'static str, &'static str, &'static str) {
        let t = |en, zh| lang.t(en, zh);
        match self {
            Self::Connect(_) => (
                "cable.connector",
                t("Connect your iPhone", "请接上 iPhone"),
                t(
                    "Use a USB cable, then unlock your phone and leave it on the Home Screen.",
                    "用 USB 线连接这台 Mac，解锁后停在主屏幕。",
                ),
            ),
            Self::Unlock(_) => (
                "lock.open",
                t("Keep your iPhone unlocked", "已接线，请保持解锁"),
                t(
                    "If your iPhone asks whether to trust this Mac, tap Trust.",
                    "正在识别手机。若手机询问是否信任这台 Mac，请点「信任」。",
                ),
            ),
            Self::CheckVideo => (
                "iphone",
                t("Checking live video", "正在检查实时画面"),
                t(
                    "Leave the cable connected. Wait for the next prompt before unplugging.",
                    "请保持接线。看到拔线提示后再拔。",
                ),
            ),
            Self::Unplug(_) => (
                "cable.connector.slash",
                t("Unplug the USB cable", "现在拔掉 USB 线"),
                t(
                    "Leave it unplugged until you see the reconnect prompt.",
                    "拔掉后先别插回，等这里提示。",
                ),
            ),
            Self::Disconnected => (
                "iphone.slash",
                t("Keep the cable unplugged", "已拔线，先别插回"),
                t(
                    "Checking that the disconnected phone no longer returns screenshots.",
                    "正在确认断线后不会返回旧画面。",
                ),
            ),
            Self::Reconnect(_) => (
                "cable.connector",
                t("Reconnect your iPhone", "现在插回 USB 线并解锁"),
                t(
                    "Plug the same iPhone back in, unlock it and leave it on the Home Screen.",
                    "请接回同一部 iPhone，解锁后停在主屏幕。",
                ),
            ),
            Self::Recover => (
                "arrow.triangle.2.circlepath",
                t("Restoring the session", "已插回，正在恢复连接"),
                t(
                    "Keep your iPhone unlocked. Let the session reconnect on its own.",
                    "请保持手机解锁，等待自动恢复，无需点重试。",
                ),
            ),
            Self::Restored => (
                "checkmark",
                t("Live video restored", "实时画面已恢复"),
                t(
                    "Finishing the test. Keep the cable connected for a moment.",
                    "正在结束测试，请稍后再拔线。",
                ),
            ),
            Self::Video => (
                "iphone",
                t("Connecting to your iPhone", "正在连接 iPhone"),
                t(
                    "Keep the cable connected. Unlock your phone if prompted.",
                    "请保持接线。若手机提示需要解锁，请解锁并停在主屏幕。",
                ),
            ),
            Self::Gesture => (
                "hand.draw",
                t("Testing swipes", "正在测试滑动"),
                t(
                    "Leave the phone, mouse and keyboard untouched while the test runs.",
                    "请暂时不要操作手机、鼠标或键盘。",
                ),
            ),
            Self::Snapshot => (
                "viewfinder",
                t("Checking screenshots", "正在验证截屏"),
                t(
                    "Keep the cable connected and leave the phone and Mac idle.",
                    "请保持接线，暂时不要操作手机和 Mac。",
                ),
            ),
            Self::Release => (
                "power",
                t("Closing the session", "正在释放连接"),
                t(
                    "Keep the cable connected until the video stream stops.",
                    "请先别拔线。画面停止传输后会提示你。",
                ),
            ),
        }
    }

    fn message(self, lang: Lang) -> String {
        let (symbol, title, detail) = self.instruction(lang);
        let (step, total) = match self {
            Self::Connect(_) | Self::Unlock(_) => (1, 6),
            Self::CheckVideo => (2, 6),
            Self::Unplug(_) => (3, 6),
            Self::Disconnected => (4, 6),
            Self::Reconnect(_) => (5, 6),
            Self::Recover | Self::Restored => (6, 6),
            Self::Video => (1, 4),
            Self::Gesture => (2, 4),
            Self::Snapshot => (3, 4),
            Self::Release => (4, 4),
        };
        let seconds = match self {
            Self::Connect(d) | Self::Unlock(d) | Self::Unplug(d) | Self::Reconnect(d) => {
                d.as_secs()
            }
            _ => 0,
        };
        let label = if total == 6 {
            lang.t("USB reconnection", "USB 重连测试")
        } else {
            lang.t("iPhone controls", "iPhone 操控测试")
        };
        format!("phone {step} {total} {seconds} {symbol}\t{label}\t{title}\t{detail}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_phone_steps_render_in_either_language() {
        let wait = Duration::from_secs(180);
        for step in [
            PhoneStep::Connect(wait),
            PhoneStep::Unlock(wait),
            PhoneStep::CheckVideo,
            PhoneStep::Unplug(wait),
            PhoneStep::Disconnected,
            PhoneStep::Reconnect(wait),
            PhoneStep::Recover,
            PhoneStep::Restored,
            PhoneStep::Video,
            PhoneStep::Gesture,
            PhoneStep::Snapshot,
            PhoneStep::Release,
        ] {
            let en = step.message(Lang::En);
            let zh = step.message(Lang::ZhHans);
            let en: Vec<_> = en.split('\t').collect();
            let zh: Vec<_> = zh.split('\t').collect();
            assert_eq!(en.len(), 4);
            assert_eq!(zh.len(), 4);
            assert_eq!(en[0], zh[0]);
            for (english, chinese) in en[1..].iter().zip(&zh[1..]) {
                assert!(english.is_ascii() && !english.is_empty());
                assert!(!chinese.is_ascii());
            }
        }
    }
}
