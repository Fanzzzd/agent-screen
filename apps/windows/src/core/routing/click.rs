use super::{
    CdpAction, CoreError, InputRoute, ManagedDisplay, MouseButton, Sent, Tiers, WindowInfo,
    WindowsCore, cdp_modifiers_mask, delivered, display_point_to_screen, modifier_vks_key,
    parse_modifiers, screen_to_window_local_f64,
};
use crate::core::elements;
impl WindowsCore {
    #[expect(
        clippy::too_many_arguments,
        reason = "internal pointer click dispatcher shared by computer and act_on_element"
    )]
    pub(in crate::core) fn execute_click_at(
        &self,
        element: Option<&elements::Target>,
        managed: &ManagedDisplay,
        x: f64,
        y: f64,
        button: MouseButton,
        count: u8,
        modifiers: &[String],
        real_input: bool,
        purpose: Option<&str>,
        expect_seconds: Option<u64>,
    ) -> Result<(InputRoute, WindowInfo), CoreError> {
        let modifier_vks = parse_modifiers(modifiers)?;
        let (screen_x, screen_y) = display_point_to_screen(managed.bounds, x, y)?;
        let target = self.resolve_window_at(managed, screen_x, screen_y, x, y)?;
        let policy = self.check_target_policy(target.pid)?;

        if policy.blocks_background() && !real_input {
            return Err(CoreError::forbidden(
                "target belongs to a Protected App; use real_input with user approval or enable unrestricted mode",
            ));
        }

        let what = Sent::Click((screen_x.into(), screen_y.into()));
        let going = || match element {
            Some(e) => e.pointer(self, target.hwnd, what),
            None => Ok(self.outgoing(managed.display_id, what, Some(target.hwnd))),
        };
        let count = count.max(1);
        let (local_x, local_y) = screen_to_window_local_f64(&target, screen_x, screen_y);
        let route = self.send_routed(
            &target,
            Tiers {
                cdp: true,
                real_input,
                foreground: !modifier_vks.is_empty(),
            },
            &CdpAction::Click {
                x: local_x,
                y: local_y,
                button,
                count,
                modifiers: cdp_modifiers_mask(modifiers),
            },
            || going().map(Some),
            || {
                self.backend
                    .post_click_screen(target.hwnd, screen_x, screen_y, button, count)
            },
            || {
                let mods_key = modifier_vks_key(&modifier_vks);
                self.with_foreground_loan(
                    managed,
                    target.pid,
                    None,
                    &format!(
                        "click:{}:{button:?}:{count}:{mods_key}:{screen_x},{screen_y}",
                        target.hwnd
                    ),
                    format!("foreground click on {}", target.title),
                    purpose,
                    expect_seconds,
                    |permit| {
                        let going = Some(going()?);
                        delivered(
                            going,
                            self.backend.send_input_click(
                                permit,
                                target.hwnd,
                                screen_x,
                                screen_y,
                                button,
                                count,
                                &modifier_vks,
                            ),
                        )
                    },
                )
            },
        )?;

        self.record_pointer_and_focus(managed.display_id, x, y, Some(target.hwnd));
        Ok((route, target))
    }
}
