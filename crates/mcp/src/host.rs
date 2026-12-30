//! The MCP host: Agent Screen's MCP server for one client connection, with
//! its tools and session detection. The app runs one per pipe (ADR 0021);
//! `AgentScreen mcp --v1` runs one over stdio, as MCP processes before the
//! pipe did.

mod transport;

use crate::control::{self, AbortOnDrop, AppLink, Control};
use crate::ledger::Ledger;
use crate::pipe::Hello;
use crate::protocol::{AgentReadyRequest, ControlMethod};
use crate::session::{self, ClientEnv};
use crate::tools::{self, Output, text, whole_i64};
use rmcp::model::{
    CacheScope, CallToolRequestParams, CallToolResponse, CallToolResult, InitializeResult,
    ListToolsResult, PaginatedRequestParams, ProtocolVersion, ResultType, ServerCapabilities,
};
use rmcp::service::{NotificationContext, RequestContext};
use rmcp::transport::async_rw::AsyncRwTransport;
use rmcp::{ErrorData, RoleServer, ServerHandler, ServiceExt};
use serde_json::{Value, json};
use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::io::{AsyncRead, AsyncWrite};
use tracing::Instrument as _;

const INSTRUCTIONS: &[&str] = &[
    "Agent Screen gives this session its own virtual display for operating GUI apps in the background.",
    "Use it whenever a task needs a screen: to open, operate or test a Mac app or a web page, click, type into or check something on screen, take a screenshot of an app, or log in to a site.",
    "Use launch_app where you would use open -a, and these tools where you would use AppleScript, System Events or screencapture, which act on the user's screen. Use open -a only to show the user something on their own screen when they ask for it.",
    "When a task needs an app, call launch_app without display_id: it makes your display, opens the app there and returns a screenshot. Call create_display first only for another size or to place_window.",
    "Only when a task must happen on the user's own screen (such as a macOS permission dialog or a window that cannot move), call use_display to attach to a physical screen; it requires the user's opt-in and sends real input through the Input Queue.",
    "For a connected phone, call use_display with phone. Use computer to operate it directly. On a USB iPhone, tap app icons using screenshot coordinates. If a dialog appears or the picture stalls, take a fresh screenshot and check the result before retrying.",
    "Use computer directly with screenshot pixels. No tree is required. Where controls are available, get_window_state and act_on_element also work.",
    "Use wait_for_change for tree updates. For visual changes, check the returned picture or take a fresh screenshot.",
    "On your own Mac display, not a phone or the user's screen, pass finish (keep or close) on the computer action you expect to be your last: the display then ends by itself after a minute, with no further call. Only when the windows differ, leave finish out: mark each with set_disposition, then call end_display.",
    "Sessions take turns at a window with no card: a reply carries turns only for a window another agent session wants, has, or just took or returned, and you say what you need of a window with turn (use, free or done) on a call that names it.",
    "If an action returns input_pending, use input_queue to inspect, wait or withdraw. Queue approval is not completion. Complete drags may use the user's pointer after they allow it; only completed means the drag ran. An action that waits for the user to leave their app's window runs only while a call of yours waits for it: once none does, as after input_pending, repeat it or call input_queue wait. Meanwhile keep reading, or work elsewhere; another action on that display replaces it.",
    "If the user takes over, tools fail with a takeover error: call wait_for_control, or request_control",
    "to ask them to hand the display back when you need it. For a login or",
    "two-factor code, call request_help. For a captcha, ask the user to confirm the current challenge",
    "immediately before you solve it, then solve it when you can. Call request_help if they prefer to",
    "do it or you cannot. Captcha consent is not approval to create an account.",
    "Prefer these tools over any built-in computer use: they leave the user's cursor and focus alone. The exceptions: real_input clicks and queued drags use the user's pointer only after they allow it, and via_input_method briefly uses their keyboard, for input-method tests only.",
    "The user picks an Autonomy Mode in Agent Screen (Ask, Auto or YOLO). You cannot change it or ask a tool to. In Auto a call may wait while the user uses the window or their mouse; in every mode keep using background input first and request_help for logins and captchas.",
    "When an Agent Screen tool fails with an internal error or does something other than its description says, report it with report_issue in that session, even when another way then works, and before restarting the client:",
    "it adds the version and diagnostics and redacts known patterns, and the user reviews it on a card in the menu bar before it is sent.",
    "Write the report in English, whatever language you are chatting in.",
    "Write only about Agent Screen's behavior, never what the user typed or what a window showed. get_diagnostics stays for a report a person files by hand.",
];

/// Who the host serves: the client's environment, and the pipe's hello when
/// a pipe connected it.
pub struct Client {
    pub env: ClientEnv,
    pub hello: Option<Hello>,
}

impl Client {
    /// A v1 process serving its own client.
    pub fn this_process() -> Self {
        Self {
            env: ClientEnv::current(),
            hello: None,
        }
    }

    pub fn piped(hello: Hello) -> Self {
        Self {
            env: hello.client.clone(),
            hello: Some(hello),
        }
    }
}

struct Host {
    control: Arc<Control>,
    client: Client,
    /// Whether the app has heard that this client loaded the tools.
    announced: AtomicBool,
    /// Aborts any in-flight `agentReady` greeting if `Host` drops early.
    announce_task: parking_lot::Mutex<Option<AbortOnDrop<tokio::task::AbortHandle>>>,
}

impl Host {
    /// The menu and setup window show that an agent loaded the tools. A
    /// running app hears it now, one that starts later when it connects.
    fn announce(&self, client_name: Option<&str>) {
        if self.announced.swap(true, Ordering::Relaxed) {
            return;
        }
        let client = session::pretty_client_name(client_name);
        let control = self.control.clone();
        let task = tokio::spawn(async move {
            control
                .greet(ControlMethod::AgentReady, &AgentReadyRequest { client })
                .await;
        });
        *self.announce_task.lock() = Some(AbortOnDrop(task.abort_handle()));
    }
}

impl ServerHandler for Host {
    fn get_info(&self) -> InitializeResult {
        let capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tool_list_changed()
            .build();
        let mut info = InitializeResult::new(capabilities);
        info.server_info = serde_json::from_value(
            json!({ "name": "agent-screen", "version": env!("CARGO_PKG_VERSION") }),
        )
        .expect("implementation info");
        info.instructions = Some(INSTRUCTIONS.join(" "));
        info
    }

    async fn on_initialized(&self, context: NotificationContext<RoleServer>) {
        // A pipe that reconnected replayed its client's handshake: the app
        // may be a newer build with other tools. Ask the client to list
        // them again, and say the agent is back.
        if self.client.hello.as_ref().is_some_and(|h| h.resumed) {
            let name = context
                .peer
                .peer_info()
                .map(|info| info.client_info.name.clone());
            self.announce(name.as_deref());
            // Best effort: a client that already left has nobody to refresh.
            context.peer.notify_tool_list_changed().await.ok();
        }
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, ErrorData>> + Send + '_ {
        std::future::ready(Ok(self.tool_list(&context)))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let meta = request
            .meta
            .as_ref()
            .map(|m| m.0.0.clone())
            .unwrap_or_else(|| context.meta.0.0.clone());
        let client = context.client_info().map(|info| info.name);
        let session = session::identify(&self.client.env, &meta, client.as_deref());
        let args = request.arguments.unwrap_or_default();

        let session_tag = agent_screen_model::ended::session_tag(Some(&session.key));
        if request.name == "report_issue" {
            let client = context.client_info().map(|info| crate::report::ClientInfo {
                name: Some(info.name),
                version: Some(info.version),
            });
            let ct = context.ct.clone();
            let span = tracing::info_span!(
                "mcp.tool",
                tool = "report_issue",
                session = %session_tag
            );
            let result = match tools::report_issue(
                &args,
                &session,
                &self.control,
                client.unwrap_or_default(),
                self.pipe_report(),
                ct,
            )
            .instrument(span)
            .await
            {
                Ok(object) => json!({
                    "content": [text(object.to_string())],
                    "structuredContent": object
                }),
                Err(error) => error_reply(&error),
            };
            let mut result = from_json::<CallToolResult>(result);
            result.result_type = Some(ResultType::COMPLETE);
            return Ok(result.into());
        }
        let ct = context.ct.clone();
        let whole = |name| args.get(name).and_then(|v| whole_i64(v).ok());
        let (display_id, window_id) = (whole("display_id"), whole("window_id"));
        let tool = tools::log_label(&request.name);
        let span = tracing::info_span!(
            "mcp.tool",
            tool,
            session = %session_tag,
            display_id,
            window_id
        );
        let run = tools::run(&request.name, &args, &session, &self.control, ct);
        let run = control::TURNS.scope(std::cell::RefCell::default(), async move {
            let outcome = run.await;
            if let Some(display) = display_id
                && (matches!(
                    tool,
                    "wait_for_control" | "request_control" | "request_help"
                ) || matches!(&outcome, Err(e) if e.code == "takeover" || e.code == "ended"))
            {
                self.control.invalidate_display_trees(display);
            }
            (outcome, control::TURNS.with(std::cell::RefCell::take))
        });
        let run = control::SESSION_KEY.scope(session.key.clone(), run);
        let asked = context.extensions.get().copied().unwrap_or_default();
        let ((outcome, turns), picture) = self
            .control
            .noting_pictures(context.id.clone(), &session.key, asked, run)
            .instrument(span.clone())
            .await;
        let outcome = tools::with_turns(outcome, &turns).map_err(|error| {
            map_ended_with_app(error, display_id, &session.key, self.control.ledger())
        });
        span.in_scope(|| {
            tracing::debug!(
                ok = outcome.is_ok(),
                error_code = outcome.as_ref().err().map(|e| e.code.as_str()),
                "mcp tool finished"
            );
        });
        let result = match outcome {
            Ok(Output::Object(mut object)) => {
                if request.name == "get_diagnostics" {
                    object["pipe"] = self.pipe_report();
                }
                json!({
                    "content": [text(object.to_string())],
                    "structuredContent": object
                })
            }
            Ok(Output::Content(content)) => json!({ "content": content }),
            Ok(Output::ObjectWithImage(object, image)) => json!({
                "content": [text(object.to_string()), image],
                "structuredContent": object
            }),
            // Domain failures go back to the model as tool errors it can act on.
            Err(error) => error_reply(&error),
        };
        let mut result = from_json::<CallToolResult>(result);
        result.result_type = Some(ResultType::COMPLETE);
        if let Some(picture) = picture
            && !context.ct.is_cancelled()
            && result.content.iter().any(|part| part.as_image().is_some())
        {
            self.control.pictures().lock().answered(picture);
        }
        Ok(result.into())
    }
}

impl Host {
    /// The process the client started: a pipe's build and protocol, or a
    /// v1 process, which is the MCP server itself.
    fn pipe_report(&self) -> Value {
        match &self.client.hello {
            Some(hello) => json!({
                "status": "collected",
                "control_protocol_version": hello.version,
                "build": hello.build,
            }),
            None => json!({ "status": "none", "control_protocol_version": 1 }),
        }
    }

    fn tool_list(&self, context: &RequestContext<RoleServer>) -> ListToolsResult {
        // From initialize, or from the request's own _meta for a client on
        // protocol 2026-07-28, which sends no initialize.
        let name = context.client_info().map(|info| info.name);
        self.announce(name.as_deref());
        let tools: ListToolsResult = from_json(json!({ "tools": tools::definitions() }));
        let list = ListToolsResult::with_all_items(tools.tools);
        // Protocol 2026-07-28 requires resultType on every result, which rmcp
        // strips for older clients, and ttlMs and cacheScope on lists, which
        // it doesn't: an older client gets the list as its version defines it.
        if !speaks_2026(context) {
            return list;
        }
        // The list is fixed for a build, the same for every user.
        list.with_ttl_ms(3_600_000)
            .with_cache_scope(CacheScope::Public)
    }
}

fn error_reply(error: &control::ControlError) -> Value {
    let mut structured = json!({
        "code": error.code,
        "message": error.message,
    });
    if let Some(queue) = &error.queue {
        structured["queue"] = json!(queue);
    }
    json!({
        "isError": true,
        "content": [text(error.to_string())],
        "structuredContent": structured,
    })
}

/// Rewrite an error naming a display that ended when the app quit.
///
/// The restarted app doesn't know a prior run's display ("`not_found`", or
/// "locked" before it looks), whereas `"ended"` means the current running app
/// explicitly knows the display lived and ended in this run (e.g. detached by
/// the user through another pipe) and already gave its authoritative reason.
/// `"unavailable"` means the app hasn't restarted yet.
fn map_ended_with_app(
    error: control::ControlError,
    display: Option<i64>,
    session_key: &str,
    ledger: &Ledger,
) -> control::ControlError {
    if let Some(id) = display
        && error.code_kind() != control::ErrorCode::Unavailable
        && !(error.code_kind() == control::ErrorCode::Ended && error.current_run)
        && let Some(kind) = ledger.ended_with_app(id.cast_unsigned(), session_key)
    {
        tools::ended_with_app(id, kind)
    } else {
        error
    }
}

/// Whether the request is on protocol 2026-07-28 or later, from its own
/// `_meta` or the version initialize settled on.
fn speaks_2026(context: &RequestContext<RoleServer>) -> bool {
    context
        .protocol_version()
        .is_some_and(|v| v.as_str() >= ProtocolVersion::V_2026_07_28.as_str())
}

/// rmcp's model types are non-exhaustive; build them from their wire form.
fn from_json<T: serde::de::DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).expect("valid MCP message")
}

/// Serve one client's MCP connection over `reader` and `writer` until it
/// closes, reaching the app through `link`. Sessions share `ledger` across
/// connections, so a display that ended when the app quit says so.
pub async fn serve<R, W>(
    reader: R,
    writer: W,
    client: Client,
    link: AppLink,
    ledger: Arc<Ledger>,
) -> anyhow::Result<()>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    let host = Host {
        control: Arc::new(Control::new(link, ledger)),
        client,
        announced: AtomicBool::new(false),
        announce_task: parking_lot::Mutex::default(),
    };
    let transport = transport::NotingPictures {
        inner: AsyncRwTransport::new(reader, writer),
        pictures: host.control.pictures(),
    };
    let service = host.serve(transport).await?;
    service.waiting().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_upfront_marker_reaches_the_wire() {
        let list: ListToolsResult = from_json(json!({ "tools": tools::definitions() }));
        let wire = serde_json::to_value(&list).unwrap();
        let create = wire["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "create_display")
            .unwrap();
        assert_eq!(create["_meta"]["anthropic/alwaysLoad"], true);
    }

    #[test]
    fn instructions_name_the_tasks_and_the_commands_they_replace() {
        let instructions = INSTRUCTIONS.join(" ");
        for words in [
            "web page",
            "screenshot",
            "open -a",
            "AppleScript",
            "screencapture",
        ] {
            assert!(instructions.contains(words), "{words}");
        }
    }

    #[test]
    fn ended_error_from_current_app_is_not_rewritten_as_app_quit() {
        use agent_screen_model::model::DisplayKind;

        let ledger = Ledger::default();
        ledger.connected();
        ledger.made_display(1, DisplayKind::User, "s", false);
        // App restarts; another pipe reattaches and the user detaches screen 1,
        // so this surviving v1 host never saw the reattachment in its ledger.
        ledger.connected();
        assert_eq!(ledger.ended_with_app(1, "s"), Some(DisplayKind::User));

        let detach_msg = "the user detached screen 1, so stop working on the user's screen; ask the user before you call use_display again";
        let ended = control::ControlError::new("ended", detach_msg).with_current_run(true);
        let mapped = map_ended_with_app(ended, Some(1), "s", &ledger);
        assert_eq!(mapped.code, "ended");
        assert_eq!(mapped.message, detach_msg);

        // Another session's reuse + end_display (`current_run: false`) must NOT
        // mask session `s`'s genuine app-quit error.
        let other_ended = control::ControlError::new(
            "ended",
            "screen 1 has ended: the session that attached to it called end_display",
        );
        let mapped_other = map_ended_with_app(other_ended, Some(1), "s", &ledger);
        assert!(mapped_other.message.contains("Agent Screen app quit"));

        // By contrast, "not_found" from the restarted app still maps to app quit.
        let missing = control::ControlError::new("not_found", "screen 1 is not attached");
        let mapped_missing = map_ended_with_app(missing, Some(1), "s", &ledger);
        assert!(mapped_missing.message.contains("Agent Screen app quit"));
    }

    #[test]
    fn all_control_errors_carry_structured_code_message_and_optional_queue() {
        for (code, message) in [
            ("ended", "display 7 has ended"),
            ("takeover", "the user is operating display 7"),
            ("blocked", "input blocked by protected app"),
            ("refused", "the user refused the request"),
            ("locked", "the Mac screen is locked"),
            ("not_found", "window 9 is not on display 7"),
            ("input_pending", "waiting in queue without summary"),
        ] {
            let error = control::ControlError::new(code, message);
            let call_result: CallToolResult = from_json(error_reply(&error));
            let wire = serde_json::to_value(&call_result).unwrap();
            assert_eq!(wire["isError"], true, "{code}");
            assert_eq!(wire["content"][0]["text"], format!("{code}: {message}"));
            assert_eq!(wire["structuredContent"]["code"], code);
            assert_eq!(wire["structuredContent"]["message"], message);
            assert!(
                wire["structuredContent"].get("queue").is_none(),
                "{code} without queue must omit queue field: {wire}"
            );
        }

        let queue = vec![json!({
            "id": 1,
            "peer": "Codex · Main",
            "purpose": "1 Dock click",
            "s": 3,
            "expectS": 5,
            "state": "waiting_for_app"
        })];
        let error = control::ControlError::new("input_pending", "waiting in queue")
            .with_queue(Some(queue.clone()));
        let call_result: CallToolResult = from_json(error_reply(&error));
        let wire = serde_json::to_value(&call_result).unwrap();
        assert_eq!(wire["isError"], true);
        assert_eq!(
            wire["content"][0]["text"],
            "input_pending: waiting in queue"
        );
        assert_eq!(wire["structuredContent"]["code"], "input_pending");
        assert_eq!(wire["structuredContent"]["message"], "waiting in queue");
        assert_eq!(wire["structuredContent"]["queue"], json!(queue));
    }
}
