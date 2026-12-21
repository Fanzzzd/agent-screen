use super::SetupPlan;
use agent_screen_model::phone::{PhoneInfo, PhoneRoute};

impl SetupPlan {
    pub(crate) fn diagnostics(&self, phone: &PhoneInfo) -> String {
        let build = agent_screen_mcp::diagnostics::build_identity(env!("CARGO_PKG_VERSION"));
        let revision = build
            .git_revision
            .as_deref()
            .and_then(|s| s.get(..8))
            .unwrap_or("unknown");
        let profile = build.profile.as_deref().unwrap_or("unknown");
        let modified = if build.dirty == Some(true) {
            " (modified)"
        } else {
            ""
        };
        let instance = match agent_screen_mcp::endpoint::instance().as_deref() {
            None => "default",
            Some("dev") => "dev",
            Some("e2e") => "e2e",
            Some(_) => "custom",
        };
        let os = phone
            .os_version
            .as_deref()
            .and_then(os_version)
            .unwrap_or("unknown");
        format!(
            "Agent Screen {} · {profile} · {revision}{modified}\ninstance={instance} · route={}\nOS={os} · stage={}",
            build.package_version,
            phone.route.as_str(),
            self.code
        )
    }

    pub(crate) fn details(&self, diagnostics: &str) -> String {
        let mut lines = vec![diagnostics, self.title.as_ref()];
        lines.extend(self.status.as_deref());
        lines.extend(self.steps.iter().map(AsRef::as_ref));
        lines.extend(self.note.as_deref());
        lines.extend(self.detail.as_deref());
        lines.join("\n")
    }

    pub(crate) fn agent_prompt(&self, phone: &PhoneInfo) -> String {
        let diagnostics = self.diagnostics(phone);
        let route = match phone.route {
            PhoneRoute::IosCoreDevice | PhoneRoute::IosUsbPending => {
                "This build uses CoreDevice for USB."
            }
            PhoneRoute::IosUsbUnsupported => {
                "USB control requires iOS or iPadOS 27 or later. Check whether iPhone Mirroring is available for this device."
            }
            PhoneRoute::IphoneMirroring => {
                "Check iPhone Mirroring on the Mac and this app's Screen Recording and Accessibility permissions."
            }
            PhoneRoute::IosSimulator => "Check whether the iOS Simulator is running.",
            PhoneRoute::Adb => "Check Android USB debugging and the device state in ADB.",
            PhoneRoute::AdbEndpoint => "Check the remote ADB connection and port forwarding.",
            PhoneRoute::Synthetic => "Check the simulated device state.",
        };
        format!(
            "{diagnostics}\nHelp me diagnose this phone connection. Compare get_diagnostics from the affected session with this build, including its revision. {route} \
             Check this stage first and explain what I need to do. Ask before making changes or accessing the screen. Leave unlocking, trust and approvals to me. Never request my passcode."
        )
    }
}

fn os_version(input: &str) -> Option<&str> {
    let ("iOS" | "iPadOS" | "Android", number) = input.split_once(' ')? else {
        return None;
    };
    number
        .split('.')
        .enumerate()
        .all(|(i, part)| {
            i < 3 && (1..=2).contains(&part.len()) && part.bytes().all(|c| c.is_ascii_digit())
        })
        .then_some(input)
}
