use super::*;
use agent_screen_model::ios_coredevice::{CdFailure, CdStage};
use agent_screen_model::phone::PhonePlatform;

fn phone(route: PhoneRoute, available: bool) -> PhoneInfo {
    PhoneInfo {
        id: "ios-usb:test".into(),
        platform: PhonePlatform::IosUsb,
        route,
        name: "Test iPhone".into(),
        serial: "test".into(),
        os_version: None,
        screen_size: (0, 0),
        available,
        status_note: None,
        is_physical: true,
    }
}

#[test]
fn an_available_phone_needs_no_setup() {
    for route in [
        PhoneRoute::IosUsbUnsupported,
        PhoneRoute::IphoneMirroring,
        PhoneRoute::IosSimulator,
        PhoneRoute::IosCoreDevice,
        PhoneRoute::Synthetic,
    ] {
        assert!(plan_for_route(route, &phone(route, true), false).is_none());
    }
}

#[test]
fn each_route_picks_its_own_plan() {
    let code = |route| {
        plan_for_route(route, &phone(PhoneRoute::Synthetic, false), false).map(|plan| plan.code)
    };
    assert_eq!(
        code(PhoneRoute::IphoneMirroring),
        Some("ios-mirroring-closed")
    );
    assert_eq!(
        code(PhoneRoute::IosSimulator),
        Some("ios-simulator-stopped")
    );
    assert_eq!(
        code(PhoneRoute::IosUsbUnsupported),
        Some("ios-usb-needs-27")
    );
    assert_eq!(code(PhoneRoute::IosUsbPending), Some("ios-trust"));
    assert_eq!(code(PhoneRoute::IosCoreDevice), Some("ios-ddi"));
    assert_eq!(code(PhoneRoute::Synthetic), None);
}

#[test]
fn every_preview_code_renders_the_plan_it_names() {
    for code in [
        "ios-trust",
        "ios-locked",
        "ios-devmode",
        "ios-ddi",
        "ios-ddi-download",
        "ios-ddi-hash",
        "ios-ddi-tss-offline",
        "ios-ddi-tss-rejected",
        "ios-ddi-install",
        "ios-ddi-cache",
        "ios-ddi-xcode-loop",
        "ios-no-services",
        "ios-usb-lost",
        "ios-usb-needs-27",
    ] {
        let plan = preview_plan(code).unwrap_or_else(|| panic!("no preview for {code}"));
        assert_eq!(plan.code, code);
        assert!(!plan.title.is_empty(), "{code} has no title");
        let device = phone(PhoneRoute::IosCoreDevice, false);
        let prompt = plan.agent_prompt(&device);
        assert!(prompt.contains(code) && prompt.contains("CoreDevice"));
        assert!(prompt.contains("get_diagnostics"));
        assert!(!prompt.contains("WebDriverAgent") && !prompt.contains("XCTest"));
    }
    assert!(preview_plan("nope").is_none());
}

#[test]
fn the_agent_gets_the_build_and_stage_without_device_or_network_data() {
    let mut device = phone(PhoneRoute::AdbEndpoint, false);
    device.serial = "private.example:5555".into();
    device.os_version = Some("Android 15\nsecret".into());
    device.status_note = Some("untrusted device output".into());
    let plan = plan_for_android(&device, false).unwrap();
    let diagnostics = plan.diagnostics(&device);
    let prompt = plan.agent_prompt(&device);
    assert!(prompt.contains("adb_endpoint"));
    assert!(prompt.contains("android-remote-unreachable"));
    for private in [
        "private.example",
        "secret",
        "untrusted",
        &device.name,
        &device.id,
    ] {
        assert!(!prompt.contains(private));
    }
    let details = plan.details(&diagnostics);
    assert!(details.contains("private.example:5555"));
    assert!(details.contains("untrusted device output"));
    for invalid in [
        "Android 192.168.1.42",
        "10.0.0.1",
        "iOS 123456789012345",
        "1234567890",
        "iOS 27..2",
        "Android 14.123456",
        "iOS 27.2\n",
    ] {
        device.os_version = Some(invalid.into());
        assert!(
            plan.agent_prompt(&device).contains("OS=unknown"),
            "{invalid:?}"
        );
    }
    for valid in ["iOS 27.2", "iPadOS 27.2.1", "Android 15"] {
        device.os_version = Some(valid.into());
        assert!(plan.agent_prompt(&device).contains(valid));
    }
}

#[test]
fn signing_does_not_show_the_download_note() {
    let plan = plan_for_coredevice_stage(&CdStage::Signing, false).unwrap();
    assert!(plan.note.is_none());
}

#[test]
fn a_ready_session_has_no_setup_screen() {
    assert!(plan_for_coredevice_stage(&CdStage::Ready, false).is_none());
}

#[test]
fn failures_offer_try_again_except_when_ios_lacks_the_services() {
    let ids = |failure| {
        plan_for_coredevice_stage(&CdStage::Failed(failure), false)
            .map(|plan| plan.actions.iter().map(|b| b.id).collect::<Vec<_>>())
            .unwrap_or_default()
    };
    assert_eq!(
        ids(CdFailure::UsbLost {
            detail: String::new()
        }),
        ["setup-reconnect"]
    );
    assert!(
        !ids(CdFailure::NoServices {
            ios_build: "27A1".into(),
            ddi_build: "27A1".into(),
            missing: Vec::new(),
        })
        .contains(&"setup-reconnect")
    );
}

#[test]
fn needs_27_names_the_phones_version_and_offers_no_usb_start() {
    let plan = usb_needs_27_plan(Some("iOS 18.4"), false);
    assert!(plan.steps[0].contains("iOS 18.4"));
    assert!(plan.actions.is_empty());
    let plan = usb_needs_27_plan(Some("iOS 26.1"), true);
    assert_eq!(plan.actions.len(), 1);
    assert_eq!(plan.actions[0].action, SetupAction::OpenMirroring);
    assert!(
        usb_needs_27_plan(Some("iPadOS 26.1"), true)
            .actions
            .is_empty()
    );
}
