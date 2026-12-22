//! An element action made again while it waits in the Input Queue.

use crate::control::agent::Args;
use crate::control::agent::queue::gestures::submitted_click;
use crate::control::agent::resolve_queue_intent;
use crate::control::agent::user_display::{DisplayBinding, submitted_direct_input};
use crate::control::agent::wire;
use crate::control::server::Reply;
use crate::core::Core;
use crate::model::{DisplayId, DisplayKind, WindowId};
use agent_screen_model::direct_input::element_operation_token;
use agent_screen_model::real_click;
use gpui::{AsyncApp, Entity};

pub(super) const RIGHT_CLICK: real_click::Click = real_click::Click {
    button: real_click::Button::Right,
    count: 1,
};

/// An element action as the Input Queue names it.
pub(super) struct Asked<'a> {
    pub(super) window: WindowId,
    pub(super) index: i64,
    pub(super) action: &'a str,
    pub(super) value: Option<&'a str>,
    pub(super) real_input: bool,
}

impl Asked<'_> {
    fn operation(&self, id: DisplayId, kind: DisplayKind) -> Option<String> {
        let element = u64::try_from(self.index).ok()?;
        if kind == DisplayKind::User {
            return Some(element_operation_token(
                id,
                self.window,
                self.action,
                element,
                self.value,
            ));
        }
        (self.action == "right_click" && self.real_input)
            .then(|| real_click::element_operation(id, self.window, element, RIGHT_CLICK))
    }

    /// The reply of the request the same call already waits as, or ran as
    /// with nobody told how it ended. The call asks for nothing new, so its
    /// element isn't looked at here: the request looks at the one it was
    /// asked with before it acts. None for every other call, which is new.
    pub(super) async fn rejoin(
        &self,
        core: &Entity<Core>,
        connection: u64,
        binding: &DisplayBinding,
        p: &Args<'_>,
        cx: &mut AsyncApp,
    ) -> Option<Reply> {
        let id = binding.id;
        let operation = self.operation(id, binding.kind)?;
        let (purpose, expect) = wire::turn_intent_arg(p).unwrap_or((None, None));
        let (owner, request) = core.update(cx, |c, cx| {
            if !c.displays.is_same_live_display(id, binding.lifetime) {
                return None;
            }
            let owner = c.input_queue.owner(id, connection).ok()?;
            let request = c.input_queue.join(&owner, &operation)?;
            if purpose.is_some() || expect.is_some() {
                let (purpose, expect) = resolve_queue_intent(c, id, purpose.as_deref(), expect);
                c.input_queue
                    .set_intent(&owner, request, purpose.as_deref(), expect);
            }
            cx.notify();
            Some((owner, request))
        })?;
        Some(if binding.kind == DisplayKind::User {
            submitted_direct_input(core, connection, id, (&owner, request), cx).await
        } else {
            submitted_click(core, connection, id, (&owner, request), None, p, cx).await
        })
    }
}

#[test]
fn only_the_same_call_on_the_same_element_joins_its_request() {
    let click = |index, real_input| Asked {
        window: 7,
        index,
        action: "right_click",
        value: None,
        real_input,
    };
    let own = |asked: Asked<'_>| asked.operation(10, DisplayKind::Virtual);
    let operation = own(click(3, true));
    assert_eq!(operation, own(click(3, true)));
    assert_ne!(operation, own(click(4, true)));
    // The same point clicked by coordinates is another request.
    let by_point = real_click::operation(7, (3.0, 1.0), RIGHT_CLICK, 0);
    assert_ne!(operation, Some(by_point));
    assert_eq!(own(click(3, false)), None);
    assert_eq!(own(click(-1, true)), None);
    let edit = |value| {
        let asked = Asked {
            action: "set_value",
            value,
            ..click(3, false)
        };
        asked.operation(10, DisplayKind::User)
    };
    assert_ne!(edit(Some("a")), edit(Some("b")));
}
