//! Tools for the Input Queue and for taking turns with the user.

use super::parameters::{
    display_id, expect_seconds_schema, object, purpose_schema, timeout, user_instruction,
};
use super::{PLAIN, READ_ONLY, tool};
use serde_json::{Value, json};

pub(super) fn tools() -> Vec<Value> {
    vec![
        tool(
            "input_queue",
            "Inspect or withdraw an input request",
            &[
                "A drag or click that needs the user's pointer enters the shared Input Queue and reports its request_id.",
                "wait waits for approval and then for the drag or click to finish; status lists your requests and the shared queue summary;",
                "withdraw cancels one; defer with request_id and after moves your queued request behind a peer label from queue;",
                "done withdraws and clears this session's requests on all its displays, once you need no more input.",
                "request asks for approval ahead, with a reason and a stable operation token (repeating the token returns its newest request),",
                "but runs nothing: once approved, send the complete drag or click with real_input.",
                "approved means allowed, not run: only completed means it ran. approval_lapsed means the approval ended with nothing run,",
                "and the user won't be asked again. waiting_for_app is a click, key or type that only the user's focused window",
                "of its app blocks: it needs no approval, runs once that window loses focus or the user presses Let the agent continue,",
                "for up to 10 minutes, and wait returns its result.",
                "After input_pending, don't continue a split drag or assume success;",
                "use a background alternative or request_help.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "action": { "type": "string", "enum": ["request", "wait", "status", "withdraw", "defer", "done"] },
                    "request_id": { "type": "integer", "minimum": 1, "description": "The request_id reported by the blocked action or input_queue." },
                    "operation": { "type": "string", "minLength": 1, "maxLength": 2048, "description": "For request: a stable token for this intended action. Reuse it when retrying the same request." },
                    "reason": { "type": "string", "minLength": 1, "maxLength": 300, "description": "For request: what the user is being asked to approve." },
                    "after": { "type": "string", "minLength": 1, "maxLength": 80, "description": "For defer: peer label from queue to move this request behind." },
                    "purpose": purpose_schema(),
                    "expect_seconds": expect_seconds_schema(),
                    "timeout_seconds": { "type": "number", "minimum": 0, "maximum": 60, "description": "For request or wait: seconds to wait. Default 60. Timeout keeps the request queued." },
                }),
                &["display_id", "action"],
            ),
            PLAIN,
        ),
        tool(
            "wait_for_control",
            "Wait for the user to hand the display back",
            &[
                "Block until the user stops operating your display (a Takeover) and hands it back, or until the timeout.",
                "Call it after any tool fails with a takeover error. Returns at once if you already have control.",
                "When the user collapses the Viewer, Agent Screen asks them at once whether you may continue; their answer",
                "returns here. When they collapse it or stop touching the display, it also returns state: user_may_be_done",
                "with a screenshot: check your step, then call request_control with resume if it is done, or wait again.",
            ],
            object(
                json!({ "display_id": display_id(), "timeout_seconds": timeout() }),
                &["display_id"],
            ),
            READ_ONLY,
        ),
        tool(
            "request_help",
            "Ask the user to step in",
            &[
                "Ask the user to step in on your display for something you cannot do, such as a login, a two-factor code,",
                "or a captcha they prefer to do. They get a card and a notification with your reason, and the call waits",
                "for their answer: tookOver (they took over and handed the display back), continue (go on without them),",
                "handedOver (one of their windows, named in window), or instructions (user_reply holds their words: follow",
                "them for this step). Take a screenshot before you go on. On a timeout the request stays open; call",
                "wait_for_control to keep waiting. If you got past it yourself, call it with withdraw: true. When the user",
                "answers in this chat instead (\"done, go on\"), pass their words as user_instruction to close the request;",
                "use it only for an explicit answer the user gave in this chat. After a Takeover it can return",
                "state: user_may_be_done; see request_control's resume.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "reason": { "type": "string", "description": "What you need the user to do, in one short sentence." },
                    "steps": { "type": "array", "items": { "type": "string" }, "maxItems": 5, "description": "Up to 5 short steps, when the reason alone can't say how. The Viewer lists them while the user is in control." },
                    "withdraw": { "type": "boolean", "description": "Take back the open request instead; reason is then not needed." },
                    "user_instruction": user_instruction("go on without them stepping in"),
                    "timeout_seconds": timeout()
                }),
                &["display_id"],
            ),
            PLAIN,
        ),
        tool(
            "request_control",
            "Ask the user to hand the display back",
            &[
                "While the user is operating your display (a Takeover) and you need it to go on, ask them to hand it",
                "back, with a short reason. They get a card with Let <agent> Continue and Keep Control, and the call",
                "waits like wait_for_control. control: user with kept: true means they chose to keep control: don't ask",
                "again right away. One request per display: asking again while one is open waits on. On a timeout the request stays open;",
                "call wait_for_control, or withdraw: true when you no longer need the display.",
                "When the user tells you in this chat to continue (\"go ahead\"), pass their words as user_instruction:",
                "the Takeover ends at once. When they tell you to stop and let them take over, pass their words with",
                "control: user. Use user_instruction only for an explicit instruction from the user, never on your own judgment.",
                "After a wait returns state: user_may_be_done, and only once you see your step done on screen, pass resume",
                "with what you saw and that reply's signal_id: the Takeover ends, and the user sees a notice with Take Over. It is refused while the",
                "user is still touching the display, after they chose Keep Control, and with no sign they are done; a refusal asks them nothing.",
            ],
            object(
                json!({
                    "display_id": display_id(),
                    "reason": { "type": "string", "description": "Why you need the display back, in one short sentence." },
                    "withdraw": { "type": "boolean", "description": "Take back the open request instead; reason is then not needed." },
                    "resume": { "type": "string", "description": "After state: user_may_be_done, what you saw that shows your step is done, in one short sentence. Ends the Takeover; reason is then not needed." },
                    "signal_id": { "type": "integer", "description": "With resume: the signal_id from the user_may_be_done reply." },
                    "user_instruction": user_instruction("continue, or to stop and let them take over"),
                    "control": { "type": "string", "enum": ["agent", "user"], "description": "With user_instruction: agent (default) hands the display back to you; user starts a Takeover." },
                    "timeout_seconds": timeout()
                }),
                &["display_id"],
            ),
            PLAIN,
        ),
    ]
}
