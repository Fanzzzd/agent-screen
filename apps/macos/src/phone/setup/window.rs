//! Setup plans for routes that drive a Mac window: iPhone Mirroring and the
//! iOS Simulator.

use super::{SetupPlan, mirroring_button, reconnect_button};
use crate::i18n::t;
use crate::phone::ios_mirroring;
use agent_screen_model::phone::PhoneInfo;

pub(crate) fn plan_for_mirroring(info: &PhoneInfo, retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let mut plan = SetupPlan::new(
        "ios-mirroring-closed",
        t("iPhone Mirroring isn’t open", "“iPhone 镜像”未打开"),
    );
    plan.steps = vec![
        t(
            "Click Open iPhone Mirroring below",
            "点击下方“打开 iPhone 镜像”",
        )
        .into(),
        t(
            "Unlock it once with your Mac password or Touch ID",
            "用 Mac 密码或触控 ID 解锁一次",
        )
        .into(),
    ];
    if ios_mirroring::is_installed() {
        plan.actions.push(mirroring_button(
            t("Open iPhone Mirroring", "打开“iPhone 镜像”"),
            true,
        ));
    }
    plan.actions.push(reconnect_button(retrying));
    Some(plan)
}

pub(crate) fn plan_for_simulator(info: &PhoneInfo, _retrying: bool) -> Option<SetupPlan> {
    if info.available {
        return None;
    }
    let mut plan = SetupPlan::new(
        "ios-simulator-stopped",
        t("This simulator isn’t running", "这个模拟器未运行"),
    );
    plan.steps = vec![t("Boot it in Xcode’s Simulator", "在 Xcode 的模拟器中启动它").into()];
    Some(plan)
}
