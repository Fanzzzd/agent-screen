//! The Help Card: drops from the menu bar icon while a Help Request is open.
//!
//! It shows the display's picture, the agent's reason, and its answers:
//! Take Over, Continue, Reply, Give a Window, or Later (ADR 0015). An agent
//! whose MCP server predates those answers gets Take Over and Later only.
//! Reply opens a one-line field in the card, the only time the card takes
//! the keyboard; it gives the keyboard back whenever the field closes. For a
//! Window Request it names the window the agent asks for, with Hand Over or
//! Keep. For a Control Request, during a Takeover, it gives the agent's
//! reason, or, when the user left the Viewer, asks whether they are done
//! (ADR 0027), with Let … Continue or Keep Control. For the Input Queue
//! (ADR 0013) it asks to use the user's mouse, with the path of each waiting
//! drag, or the point of each click, drawn on its display's picture and what
//! approval covers, then shows the step that runs, or the idle grant, with
//! Stop.

mod answers;
mod body;
mod phone;
pub(crate) mod queue;

use crate::core::Core;
use crate::i18n::t;
use crate::mac::native;
use crate::model::DisplayId;
use crate::num::to_f32;
use crate::phone::stream::{PhoneFrame, PhoneStreams};
use crate::ui::kit::{self, BUTTONS, GAP, LABEL, PADDING, RADIUS, REASON, TITLE};
use crate::ui::reply_field::{ReplyEvent, ReplyField};
use crate::ui::shell::Shell;
use crate::ui::stream::{NewFrame, Streams};
use crate::ui::theme;
use agent_screen_model::phone::PhoneCard;
use agent_screen_model::request::{Answer, Kind as RequestKind, RequestId, Unanswered};
use gpui::{AppContext, Context, Entity, IntoElement, Render, WeakEntity, Window, div};
use queue::{Phase, queue_view};

pub(crate) use queue::{preview_running, preview_steps, queue_height, request_text};

pub(crate) const WIDTH: f32 = 320.;
const MAX_PICTURE: f32 = 184.;

/// The card's height for a Window Request, which has no picture.
pub(crate) const REQUEST_HEIGHT: f32 = PADDING * 2. + TITLE + REASON + LABEL + BUTTONS + GAP * 3.;

/// The card's height for a display of `size`: everything but the picture is
/// fixed, so the panel can be placed before it paints. A Help Request's
/// answers take two rows of buttons, or one, Take Over and Later, for an
/// agent that understands no others.
pub(crate) fn height(size: (f64, f64), answers: bool) -> f32 {
    let rows = if answers { 2. } else { 1. };
    PADDING * 2. + TITLE + REASON + LABEL + BUTTONS * rows + GAP * (3. + rows) + picture(size).1
}

/// The picture's size inside the card, aspect-fit.
fn picture(size: (f64, f64)) -> (f32, f32) {
    let width = WIDTH - PADDING * 2.;
    let fit = (width / to_f32(size.0)).min(MAX_PICTURE / to_f32(size.1));
    (to_f32(size.0) * fit, to_f32(size.1) * fit)
}

/// The card's width and its buttons as last painted, with the queue card's
/// reason (`input-request`): id and `[x, y, w, h]` in points from the card's
/// corner.
pub(crate) fn painted_buttons() -> (f32, Vec<(&'static str, [f32; 4])>) {
    (WIDTH, kit::painted_buttons())
}

pub(crate) struct HelpCard {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    streams: Entity<Streams>,
    /// The display whose Help Request the card shows.
    pub display: Option<DisplayId>,
    phone_streams: Entity<PhoneStreams>,
    /// What the card shows for a connected phone, if anything: its access
    /// request, Control Request or Help Request (ADR 0033).
    pub phone: Option<PhoneCard>,
    pub input_queue: bool,
    /// The reply field, while the user types an answer.
    reply: Option<Reply>,
}

/// A reply being typed, for one Help Request: a request the agent replaced
/// since takes the draft with it.
struct Reply {
    display: DisplayId,
    request: RequestId,
    field: Entity<ReplyField>,
}

impl HelpCard {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        core: Entity<Core>,
        streams: Entity<Streams>,
        phone_streams: Entity<PhoneStreams>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&core, |_, _, cx| cx.notify()).detach();
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        cx.subscribe(&streams, |card: &mut Self, _, frame: &NewFrame, cx| {
            if card.display == Some(frame.0) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(
            &phone_streams,
            |card: &mut Self, _, frame: &PhoneFrame, cx| {
                if matches!(&card.phone, Some(PhoneCard::Help(id)) if *id == frame.0) {
                    cx.notify();
                }
            },
        )
        .detach();
        Self {
            shell,
            core,
            streams,
            phone_streams,
            display: None,
            phone: None,
            input_queue: false,
            reply: None,
        }
    }

    /// Reply: open the field for display `id`'s Help Request, with the
    /// `draft` the user already typed, if any. With `keys` the card takes
    /// the keyboard, as the user's click on Reply or the field does; test
    /// hooks and a draft from a notification leave it with the user's app.
    /// False when that request is gone or offers no Reply.
    pub(crate) fn open_reply(
        &mut self,
        id: DisplayId,
        draft: Option<String>,
        keys: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(request) = help_request(&self.core, id, cx) else {
            return false;
        };
        let field = match &self.reply {
            Some(reply) if reply.display == id && reply.request == request => reply.field.clone(),
            _ => {
                self.close_reply(window, cx);
                let theme = theme::theme(window);
                let field = cx.new(|cx| {
                    ReplyField::new(
                        t("Tell it what to do", "告诉它怎么做").into(),
                        (theme.label, theme.secondary, theme.accent),
                        cx,
                    )
                });
                cx.subscribe_in(
                    &field,
                    window,
                    move |card, _, event, window, cx| match event {
                        ReplyEvent::Send(text) => card.send(text.clone(), window, cx),
                        ReplyEvent::Cancel => card.close_reply(window, cx),
                        ReplyEvent::Focus => {
                            card.open_reply(id, None, true, window, cx);
                        }
                    },
                )
                .detach();
                // The count past the limit follows the typing.
                cx.observe(&field, |_, _, cx| cx.notify()).detach();
                self.reply = Some(Reply {
                    display: id,
                    request,
                    field: field.clone(),
                });
                field
            }
        };
        if let Some(draft) = draft {
            field.update(cx, |field, cx| field.set_text(&draft, cx));
        }
        if keys {
            if let Some(ns) = native::ns_window(window) {
                native::card_keys_for(&ns, true);
                native::make_key(&ns);
            }
            window.focus(&field.read(cx).focus.clone(), cx);
        }
        cx.notify();
        true
    }

    /// Invalidate button bounds even when the window hides without another paint.
    pub(crate) fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        kit::forget_painted();
        self.display = None;
        self.phone = None;
        self.input_queue = false;
        self.close_reply(window, cx);
        cx.notify();
    }

    /// Put the field away, draft and all, and give the keyboard back to
    /// the user's app.
    pub(crate) fn close_reply(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ns) = native::ns_window(window) {
            native::card_keys_for(&ns, false);
            native::give_up_keys(&ns);
        }
        if self.reply.take().is_some() {
            cx.notify();
        }
    }

    /// Send or Return: what the user typed goes to the agent. A blank or
    /// too long reply keeps the field for another try; one for a request
    /// the agent replaced since goes nowhere, and its draft goes too.
    fn send(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(why) = self.send_reply(text, window, cx) {
            window.play_system_bell();
            if why == Unanswered::NotOpen {
                self.close_reply(window, cx);
            }
        }
    }

    fn send_reply(
        &mut self,
        text: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<(), Unanswered> {
        let Some((display, request)) = self.reply.as_ref().map(|r| (r.display, r.request)) else {
            return Err(Unanswered::NotOpen);
        };
        let shell = self.shell.clone();
        let answered = shell
            .update(cx, |shell, cx| {
                shell.answer_help(display, Some(request), Answer::Reply(text), cx)
            })
            .unwrap_or(Err(Unanswered::NotOpen));
        if answered.is_ok() {
            self.close_reply(window, cx);
        }
        answered
    }

    /// Test hook: open the field, type `text` into it and press Send.
    pub(crate) fn debug_reply(
        &mut self,
        id: DisplayId,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.open_reply(id, Some(text.to_string()), false, window, cx) {
            return false;
        }
        self.send_reply(text.to_string(), window, cx).is_ok()
    }

    /// Whether this card currently displays an unanswered user approval (#206).
    pub(crate) fn is_highlighted(&self, cx: &Context<Self>) -> bool {
        let core = self.core.read(cx);
        match &self.phone {
            Some(PhoneCard::Access(id)) => {
                return core.phones.requests.iter().any(|r| r.id == *id);
            }
            Some(PhoneCard::Control(id)) => {
                return core
                    .phones
                    .get(id)
                    .is_some_and(|p| p.takeover && p.control_request.is_some());
            }
            Some(PhoneCard::Help(id)) => {
                return core.phones.get(id).is_some_and(|p| p.help_reason.is_some());
            }
            None => {}
        }
        if self.input_queue {
            matches!(queue_view(core, self.display).phase, Phase::Asking { .. })
        } else {
            self.display
                .and_then(|id| core.displays.get(id))
                .is_some_and(|d| d.requests.any_open())
        }
    }

    /// Test hook: the reply field's state, and whether the card has the
    /// keyboard or may take it.
    pub(crate) fn debug_state(&self, window: &Window, cx: &Context<Self>) -> serde_json::Value {
        let key = native::ns_window(window).is_some_and(|ns| native::is_key(&ns));
        serde_json::json!({
            "key": key,
            "cardKeys": native::ns_window(window).is_some_and(|ns| native::card_keys_on(&ns)),
            "highlighted": self.is_highlighted(cx),
            "reply": self.reply.as_ref().map(|r| serde_json::json!({
                "displayId": r.display,
                "requestId": r.request,
                "chars": r.field.read(cx).content.chars().count(),
            })),
        })
    }
}

/// The open Help Request of display `id` the card would ask about, if its
/// agent understands Reply.
fn help_request(core: &Entity<Core>, id: DisplayId, cx: &Context<HelpCard>) -> Option<RequestId> {
    let d = core.read(cx).displays.get(id)?;
    d.asking()
        .filter(|r| r.kind() == RequestKind::Help && d.requests.help_answers())
        .map(|r| r.id)
}

impl Render for HelpCard {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`). The queue card's shadow follows its
        // height as it paints, so it draws its own.
        let queue = self.input_queue;
        let card = self.card(window, cx);
        if queue {
            theme::in_margin(card)
        } else {
            theme::shadowed(kit::Panel::Floating, RADIUS, card)
        }
    }
}

impl HelpCard {
    /// What the card shows now: the queue, a phone, or the asking display's
    /// Window, Control or Help Request.
    fn card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let theme = theme::theme(window);
        // Only what this render draws reports its bounds.
        kit::forget_painted();
        // The field goes with the Help Request it answers.
        let stale = self.reply.as_ref().is_some_and(|r| {
            self.input_queue
                || Some(r.display) != self.display
                || help_request(&self.core, r.display, cx) != Some(r.request)
        });
        if stale {
            // Not during the render: closing gives up the keyboard, which
            // orders the card's own window out and in.
            cx.defer_in(window, Self::close_reply);
        }
        if self.input_queue {
            return self.render_queue(&theme, cx);
        }
        if let Some(phone) = self.phone.clone() {
            return self.render_phone(phone, &theme, cx);
        }
        let reply = self
            .reply
            .as_ref()
            .filter(|_| !stale)
            .map(|r| r.field.clone());
        let core = self.core.read(cx);
        let Some(display) = self.display.and_then(|id| core.displays.get(id)) else {
            return div().into_any_element();
        };
        if let Some(request) = display.requests.window() {
            return self.window_request(core, display, request, &theme);
        }
        if let Some((reason, left)) = display.requests.control() {
            return self.control_request(display, reason, left, &theme);
        }
        self.help_request(display, reply, &theme, cx)
    }
}
