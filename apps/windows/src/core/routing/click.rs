use super::{
    CdpAction, CoreError, InputRoute, ManagedDisplay, MouseButton, Sent, WindowInfo, WindowsCore,
    cdp_modifiers_mask, choose_input_route, delivered, display_point_to_screen, modifier_vks_key,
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
        let cdp_port = self.lookup_cdp_port(target.hwnd, target.pid);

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
        let route = choose_input_route(cdp_port.is_some(), real_input, !modifier_vks.is_empty());
        let cdp_sent = if route == InputRoute::Cdp
            && let Some(port) = cdp_port
        {
            let (lx, ly) = screen_to_window_local_f64(&target, screen_x, screen_y);
            let action = CdpAction::Click {
                x: lx,
                y: ly,
                button,
                count: count.max(1),
                modifiers: cdp_modifiers_mask(modifiers),
            };
            self.try_dispatch_cdp(port, &target.title, &action, Some(going()?))?
        } else {
            false
        };
        let actual_route = if cdp_sent {
            InputRoute::Cdp
        } else {
            match choose_input_route(false, real_input, !modifier_vks.is_empty()) {
                InputRoute::PostMessage => {
                    let going = Some(going()?);
                    delivered(
                        going,
                        self.backend.post_click_screen(
                            target.hwnd,
                            screen_x,
                            screen_y,
                            button,
                            count.max(1),
                        ),
                    )?;
                    InputRoute::PostMessage
                }
                InputRoute::SendInput => {
                    let mods_key = modifier_vks_key(&modifier_vks);
                    self.with_foreground_loan(
                        managed,
                        target.pid,
                        None,
                        &format!(
                            "click:{}:{button:?}:{}:{mods_key}:{screen_x},{screen_y}",
                            target.hwnd,
                            count.max(1)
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
                                    count.max(1),
                                    &modifier_vks,
                                ),
                            )
                        },
                    )?;
                    InputRoute::SendInput
                }
                InputRoute::Cdp => unreachable!("CDP disabled in fallback route"),
            }
        };

        self.record_pointer_and_focus(managed.display_id, x, y, Some(target.hwnd));
        Ok((actual_route, target))
    }
}
