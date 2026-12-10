//! The Viewer: the large panel that mirrors one Agent Display and forwards
//! the user's input to it.

use super::pointer;
use super::shell::{Shell, tell};
use super::status::{AccessLine, Kind, Status, Wait};
use super::stream::{NewFrame, Streams};
use super::theme::{self, Theme};
use crate::core::Core;
use crate::dismissal::Item;
use crate::i18n::t;
use crate::mac::viewer_input;
use crate::model::{DisplayId, Fate};
use crate::phone::stream::{PhoneFrame, PhoneStreamNotice, PhoneStreams};
use crate::phone::{DirectInput, window_input::ScrollPhase};
use agent_screen_model::phone::{
    PhoneId, PhoneKey, PhonePlatform, PointerAction, ScrollDirection, ViewerPointer,
    classify_gesture, map_viewer_point,
};
use gpui::{
    Animation, AnimationExt, App, Bounds, Context, ElementInputHandler, Entity, EntityInputHandler,
    FocusHandle, Hsla, InteractiveElement, IntoElement, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ObjectFit, ParentElement, Pixels, Render, Role, ScrollDelta,
    ScrollWheelEvent, SharedString, StatefulInteractiveElement, Styled, TouchPhase, UTF16Selection,
    WeakEntity, Window, canvas, div, point, prelude::FluentBuilder, px, size, surface, svg,
};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

pub const HEADER: f32 = 52.;
/// The phone card's geometry. One inset on every side of the screen and
/// around the header's and dock's 28-pt controls, so each control that
/// sits in a card corner is concentric with it: 14 + 10 = 24.
const PHONE_RADIUS: f32 = 24.;
const PHONE_INSET: f32 = 10.;
const PHONE_CONTROL: f32 = 28.;
const PHONE_HEADER: f32 = PHONE_CONTROL + PHONE_INSET * 2.;
const PHONE_DOCK: f32 = PHONE_CONTROL + PHONE_INSET * 2.;
/// The phone's side keys stand off the card's left and right edges into a
/// clear gutter this wide, so the window is the card plus a gutter each side.
const PHONE_KEY_GUTTER: f32 = 6.;
/// How far a side key stands off the card at rest, hovered and pressed in.
const PHONE_KEY_DEPTH: f32 = 3.;
const PHONE_KEY_DEPTH_HOVER: f32 = 4.;
const PHONE_KEY_DEPTH_PRESSED: f32 = 1.5;
/// A side key takes clicks this far into the card too, short of the
/// screen, which starts `PHONE_INSET` + 1 in.
const PHONE_KEY_REACH: f32 = 4.;
// A side key at its widest stays in the gutter, and its reach into the card
// stops short of the screen.
const _: () = assert!(PHONE_KEY_DEPTH_HOVER <= PHONE_KEY_GUTTER);
const _: () = assert!(PHONE_KEY_REACH < PHONE_INSET + 1.);
pub const INSET: f32 = 8.;
pub const RADIUS: f32 = 22.;
/// The header's buttons need this much at their longest: "Let {agent}
/// Continue" at its 220-pt cap beside Give | Take Back and the two icons.
/// A narrower display shows letterboxed in a Viewer this wide.
const MIN_WIDTH: f64 = 640.;
const PHONE_MIN_WIDTH: f64 = 310.;
const SCREEN_RADIUS: f32 = 13.;
/// The header fades in after the card lands.
const HEADER_IN: std::time::Duration = std::time::Duration::from_millis(120);
/// The Dismissal sheet fades in, and out once answered.
const SHEET_IN: std::time::Duration = std::time::Duration::from_millis(160);
pub const SHEET_OUT: std::time::Duration = std::time::Duration::from_millis(120);

/// The Dismissal question, laid over the screen.
#[derive(Clone)]
pub struct Sheet {
    pub display: DisplayId,
    pub label: String,
    pub agent: String,
    pub items: Vec<Item>,
    /// An Agent Session still uses the display.
    pub live: bool,
}

thread_local! {
    /// The header's menu buttons' bounds in the window, from the last
    /// paint, so each menu drops from its button.
    static MENU_BUTTONS: Cell<[Option<Bounds<Pixels>>; 2]> = const { Cell::new([None; 2]) };
    /// The header's "Let the agent continue" button, from the last paint
    /// that showed it, for `debugViewer`.
    static LET_CONTINUE: Cell<Option<Bounds<Pixels>>> = const { Cell::new(None) };
    /// The display image within the screen area, from the last paint:
    /// left and top offsets and width, in window points.
    static IMAGE: Cell<Option<(f32, f32, f32)>> = const { Cell::new(None) };
    /// Each menu bar title's bounds in the window, by title index.
    static TITLES: std::cell::RefCell<Vec<[f64; 4]>> = const { std::cell::RefCell::new(Vec::new()) };
    /// The phone Viewer's card and each of its controls, by element id,
    /// in window points, from the last paint, for `debugPhones`.
    static PHONE_CONTROLS: std::cell::RefCell<Vec<(&'static str, [f64; 4])>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

/// The phone Viewer's card and controls as last painted: element id and
/// x, y, width, height in window points.
pub fn phone_controls() -> Vec<(&'static str, [f64; 4])> {
    PHONE_CONTROLS.with(|c| c.borrow().clone())
}

/// Records where its parent paints, under `id`, for `phone_controls`.
fn measure(id: &'static str) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let rect = [
                f64::from(bounds.origin.x),
                f64::from(bounds.origin.y),
                f64::from(bounds.size.width),
                f64::from(bounds.size.height),
            ];
            PHONE_CONTROLS.with(|c| {
                let mut c = c.borrow_mut();
                c.retain(|(other, _)| *other != id);
                c.push((id, rect));
            });
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The menu bar title under window x, with its bounds as x, y, width, height.
pub fn title_at(x: f64) -> Option<(usize, [f64; 4])> {
    TITLES.with(|t| {
        t.borrow()
            .iter()
            .enumerate()
            .find(|(_, b)| x >= b[0] && x < b[0] + b[2])
            .map(|(i, b)| (i, *b))
    })
}

type PhoneRect = Rc<Cell<Option<(f32, f32, f32, f32)>>>;

pub struct Viewer {
    /// The menu bar of the display's front app, drawn over the strip where
    /// macOS shows the user's own app.
    pub menu_bar: Option<crate::mac::menubar::Bar>,
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    streams: Entity<Streams>,
    phone_streams: Entity<PhoneStreams>,
    pub display: Option<DisplayId>,
    /// Connected phone open in the Viewer (mutually exclusive with `display`).
    pub phone: Option<PhoneId>,
    phone_focus: FocusHandle,
    phone_press: Option<(PhoneId, Instant, (f32, f32))>,
    phone_pointer: ViewerPointer<PhoneId>,
    phone_last_scroll: Option<Instant>,
    phone_rect: PhoneRect,
    /// Why the phone didn't take the user's last input, shown in place of
    /// the status line until it times out, and how many have shown.
    phone_notice: Option<SharedString>,
    phone_notices: u64,
    /// Degraded USB iPhone capture notice dismissed by the user for a phone.
    phone_stream_notice_dismissed: Option<(PhoneId, PhoneStreamNotice)>,
    /// Preview override for `debugShow phone-viewer-camera-denied` / `cmio-fallback`.
    phone_stream_notice_preview: Option<PhoneStreamNotice>,
    /// True while a manual Retry Connection / Reconnect phone scan is in flight,
    /// so setup buttons show immediate "Checking…" feedback.
    pub phone_retrying: bool,
    /// Windows on the display, refreshed by the shell.
    pub count: usize,
    pub sheet: Option<Sheet>,
    /// An answered sheet, fading out.
    pub leaving: Option<Sheet>,
    /// The card is growing out of or shrinking into the menu bar; its
    /// header would crowd a small card, so it hides until the card lands.
    pub morphing: bool,
    /// Counts landings, so the header fades in once per landing.
    pub landed: u64,
    /// Counts switches between displays, so each switch crossfades.
    pub switches: u64,
    /// Counts clicks on the menu bar strip that reached no menu, so each
    /// one flashes the strip red.
    pub refused: u64,
    /// A dragged window hovers over the card.
    pub drop_target: bool,
    /// A Handover just landed: a brief accent ring.
    pub flash_until: Option<Instant>,
    pub focus: FocusHandle,
    /// Holds the keyboard on the display image, so the user's input method
    /// composes there (ADR 0008).
    typing: FocusHandle,
    /// The text the input method has marked, and the selection in it, in
    /// UTF-16 units.
    marked: Option<(String, Option<Range<usize>>)>,
}

impl Viewer {
    pub fn new(
        shell: WeakEntity<Shell>,
        core: Entity<Core>,
        streams: Entity<Streams>,
        phone_streams: Entity<PhoneStreams>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        cx.observe(&core, |_, _, cx| cx.notify()).detach();
        // Light and dark switch while the panel is up.
        cx.observe_window_appearance(window, |_, _, cx| cx.notify())
            .detach();
        // Leaving the Viewer, as with cmd-tab, hands an app shared with an
        // agent its key window back, so the user's typing goes to theirs.
        cx.observe_window_activation(window, |viewer: &mut Viewer, window, cx| {
            if !window.is_window_active() {
                viewer.core.read(cx).hand_back_keys();
                // Leaving the window commits the composition, as in a
                // native field. A hand-back dropped it first.
                if viewer.marked.take().is_some() {
                    cx.notify();
                }
                viewer_input::commit_composition();
            }
        })
        .detach();
        cx.subscribe(&streams, |viewer: &mut Viewer, _, frame: &NewFrame, cx| {
            if viewer.display == Some(frame.0) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(
            &phone_streams,
            |viewer: &mut Viewer, _, frame: &PhoneFrame, cx| {
                if viewer.phone.as_deref() == Some(frame.0.as_str()) {
                    cx.notify();
                }
            },
        )
        .detach();
        Viewer {
            shell,
            core,
            streams,
            phone_streams,
            display: None,
            phone: None,
            phone_focus: cx.focus_handle(),
            phone_press: None,
            phone_pointer: ViewerPointer::default(),
            phone_last_scroll: None,
            phone_notice: None,
            phone_notices: 0,
            phone_stream_notice_dismissed: None,
            phone_stream_notice_preview: None,
            phone_retrying: false,
            phone_rect: Rc::new(Cell::new(None)),
            menu_bar: None,
            count: 0,
            sheet: None,
            leaving: None,
            morphing: false,
            landed: 0,
            switches: 0,
            refused: 0,
            drop_target: false,
            flash_until: None,
            focus: cx.focus_handle(),
            typing: cx.focus_handle(),
            marked: None,
        }
    }

    /// Drop the notice: the Viewer shows another phone, or none.
    pub fn clear_phone_notice(&mut self) {
        self.phone_notice = None;
    }

    /// Clear dismissed/preview stream notice state when switching phones.
    pub fn clear_phone_stream_notice_state(&mut self) {
        self.phone_stream_notice_dismissed = None;
        self.phone_stream_notice_preview = None;
    }

    /// Preview a degraded USB iPhone stream notice for `debugShow`.
    pub fn set_phone_stream_notice_preview(
        &mut self,
        notice: Option<PhoneStreamNotice>,
        cx: &mut Context<Self>,
    ) {
        self.phone_stream_notice_dismissed = None;
        self.phone_stream_notice_preview = notice;
        cx.notify();
    }

    /// Active degraded-capture stream notice currently shown in the phone Viewer.
    pub fn active_phone_stream_notice(&self, cx: &App) -> Option<PhoneStreamNotice> {
        let phone_id = self.phone.as_deref()?;
        let available = self
            .core
            .read(cx)
            .phones
            .get(phone_id)
            .is_some_and(|p| p.info.available);
        if !available && self.phone_stream_notice_preview.is_none() {
            return None;
        }
        let live = available
            .then(|| self.phone_streams.read(cx).stream_notice(phone_id).cloned())
            .flatten();
        self.phone_stream_notice_preview
            .clone()
            .or(live)
            .filter(|notice| {
                self.phone_stream_notice_dismissed
                    .as_ref()
                    .is_none_or(|(pid, dismissed)| pid != phone_id || dismissed != notice)
            })
    }

    /// Why the phone didn't take the user's last input, while it shows.
    pub fn phone_notice(&self) -> Option<&str> {
        self.phone_notice.as_ref().map(|text| text.as_ref())
    }

    /// Show why the phone didn't take the user's input, in place of the
    /// status line, for a few seconds.
    pub fn show_phone_notice(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.phone_notices += 1;
        let count = self.phone_notices;
        self.phone_notice = Some(text);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(6))
                .await;
            let _ = this.update(cx, |viewer, cx| {
                if viewer.phone_notices == count {
                    viewer.phone_notice = None;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Tests: show `text` as the input method's marked text.
    pub fn show_marked(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = Some((text.to_string(), None));
        viewer_input::set_marked(Some(text));
        cx.notify();
    }

    /// Card size for a display on a screen with `visible` room, in points.
    pub fn card_size(display: (f64, f64), visible: (f64, f64)) -> (f64, f64) {
        let (header, inset) = (HEADER as f64, INSET as f64);
        let aspect = display.0 / display.1;
        let mut width = (visible.0 * 0.62).min(1500.0);
        let mut height = (width - inset * 2.0) / aspect + header + inset;
        let max_height = visible.1 * 0.86;
        if height > max_height {
            height = max_height;
            width = (height - header - inset) * aspect + inset * 2.0;
        }
        (width.max(MIN_WIDTH).round(), height.round())
    }

    /// Card size for a connected phone: the screen, inset `PHONE_INSET` on
    /// each side, keeps the phone's aspect ratio exactly, so the picture
    /// fills its area with no letterboxing. The size is the card's, plus
    /// the side keys' clear gutter on the left and right when `keys`: the
    /// window's less the margin for its shadow.
    pub fn phone_card_size(phone: (f64, f64), visible: (f64, f64), keys: bool) -> (f64, f64) {
        // The card's 1-pt border on each side, then the header and dock.
        let border = 2.0;
        let gutter = if keys {
            PHONE_KEY_GUTTER as f64 * 2.0
        } else {
            0.0
        };
        let chrome_h = (PHONE_HEADER + PHONE_DOCK) as f64 + border;
        let chrome_w = PHONE_INSET as f64 * 2.0 + border + gutter;
        let aspect = (phone.0 / phone.1.max(1.0)).clamp(0.38, 2.5);
        let mut height = (visible.1 * 0.86).min(900.0);
        let mut width = (height - chrome_h).max(200.0) * aspect + chrome_w;
        let max_width = (visible.0 * 0.62).min(1100.0);
        if width > max_width {
            width = max_width;
            height = (width - chrome_w) / aspect + chrome_h;
        }
        if width < PHONE_MIN_WIDTH + gutter {
            // The header's buttons need the room; the screen letterboxes.
            width = PHONE_MIN_WIDTH + gutter;
        }
        (width.round(), height.max(500.0).round())
    }
}

impl Render for Viewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        if let Some(held) = self.phone_pointer.target().cloned() {
            let live = self.phone.as_ref() == Some(&held)
                && self
                    .core
                    .read(cx)
                    .phones
                    .get(&held)
                    .is_some_and(|p| p.info.available);
            if !live {
                self.release_phone_touch(cx);
            }
        }
        if let Some((pressed_id, _, _)) = &self.phone_press {
            let live = self.phone.as_ref() == Some(pressed_id)
                && self
                    .core
                    .read(cx)
                    .phones
                    .get(pressed_id)
                    .is_some_and(|p| p.info.available);
            if !live {
                self.phone_press = None;
            }
        }
        if let Some(phone_id) = self.phone.clone() {
            return self.render_phone(&phone_id, &theme, window, cx);
        }
        let Some(id) = self.display else {
            return div().size_full().into_any_element();
        };
        let core = self.core.read(cx);
        let Some(display) = core.displays.get(id) else {
            return div().size_full().into_any_element();
        };
        let (status, waiting) =
            super::status::with_waits(core, id, Status::of(display, self.count, &theme));
        let label = super::peek::label(core, id);
        let agent = display.agent_name().to_string();
        // The Help Request's steps, for the user to follow while in control.
        let steps = if display.takeover {
            display
                .requests
                .help()
                .map(|(_, steps)| steps.to_vec())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let session_access = core.displays.access(id);
        let access = AccessLine::of(display, session_access);
        let instruction = session_access
            .and_then(|a| a.last.as_ref())
            .map(|i| i.text.clone());
        let size = (display.width, display.height);
        let pointer = (!display.takeover && !display.is_ended())
            .then_some(display.pointer)
            .flatten();
        let frame = self.streams.read(cx).frame(id);
        let flashing = self.flash_until.is_some_and(|t| t > Instant::now());
        let outline = if self.drop_target || flashing {
            Some((theme.accent, 4.))
        } else {
            None
        };
        let status_line = if self.drop_target {
            div()
                .text_size(px(12.))
                .text_color(theme.accent)
                .truncate()
                .child(tf!("Drop to give it to {agent}", "松手即交给 {agent}"))
                .into_any_element()
        } else if matches!(status.kind, Kind::Help | Kind::Takeover) {
            // The reason is the one line the user must read, through the
            // Takeover that answers it; one line can't hold a long one, so
            // it shows in full on hover.
            let reason = status.long.clone();
            div()
                .id("status")
                .min_w_0()
                .tooltip(move |_, cx| super::shell::hint(reason.clone(), cx))
                .tooltip_show_delay(super::shell::HINT_DELAY)
                .child(status.line(&status.long, 12.))
                .into_any_element()
        } else {
            status.line(&status.long, 12.).into_any_element()
        };

        let header = header(
            id,
            &label,
            crate::mac::recording::is_recording(id),
            status_line,
            status.kind,
            waiting,
            &agent,
            &theme,
            &self.shell,
        );
        // Keys typed on the display go to its input method, if the user
        // has one, unless the sheet or a missing permission covers it. A
        // Review or Disconnected display's windows still take the user's
        // keys.
        let typing = display.user_operable()
            && self.sheet.is_none()
            && crate::mac::permissions::last().screen;
        // A composition ends when the keys can't reach the image; the
        // Takeover's end drops it as it happens.
        if !typing && (self.marked.is_some() || viewer_input::marked().is_some()) {
            viewer_input::drop_composition();
        }
        if viewer_input::marked().is_none() {
            self.marked = None;
        }
        if typing && !self.typing.is_focused(window) {
            window.focus(&self.typing, cx);
        }
        let input = typing.then(|| (self.typing.clone(), cx.entity()));
        let screen = self.screen(id, size, frame, pointer, outline, input, &theme);
        let card = div()
            .id("viewer")
            .role(Role::Group)
            .aria_label(SharedString::from(label.clone()))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .child({
                let morphing = self.morphing;
                div().flex_none().child(header).with_animation(
                    gpui::ElementId::NamedInteger("header-in".into(), self.landed),
                    Animation::new(HEADER_IN),
                    move |header, t| header.opacity(if morphing { 0. } else { t }),
                )
            })
            .when_some(access, |d, access| {
                d.child(access_view(id, access, instruction, &theme, &self.shell))
            })
            .when(!steps.is_empty(), |d| d.child(steps_view(&steps, &theme)))
            .child(
                div()
                    .relative()
                    .flex_1()
                    .px(px(INSET))
                    .pb(px(INSET))
                    // Switching displays crossfades instead of swapping.
                    .child(div().size_full().child(screen).with_animation(
                        gpui::ElementId::NamedInteger("screen-in".into(), self.switches),
                        Animation::new(std::time::Duration::from_millis(200)),
                        |screen, t| screen.opacity(t),
                    ))
                    .when_some(self.sheet.as_ref(), |d, sheet| {
                        d.child(self.sheet_view(sheet, &theme, cx).with_animation(
                            "sheet-in",
                            Animation::new(SHEET_IN).with_easing(gpui::ease_out_quint()),
                            |sheet, t| sheet.opacity(t),
                        ))
                    })
                    .when(self.sheet.is_none(), |d| {
                        d.when_some(self.leaving.as_ref(), |d, sheet| {
                            d.child(self.sheet_view(sheet, &theme, cx).with_animation(
                                "sheet-out",
                                Animation::new(SHEET_OUT).with_easing(gpui::quadratic),
                                |sheet, t| sheet.opacity(1. - t),
                            ))
                        })
                    }),
            );
        // The card draws the one outline and the one shadow (`native::own_shadow`).
        theme::shadowed(RADIUS, card).into_any_element()
    }
}

/// Says the agent is recording the display to video.
pub fn recording_badge(theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(px(11.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(theme.red)
        .child(div().size(px(7.)).rounded_full().bg(theme.red))
        .child(t("Recording", "录制中"))
}

/// The session's Window Access under the header: what the agent may take
/// of the user's windows, whether a Takeover pauses it, and Revoke. The
/// words the agent relayed show on hover.
fn access_view(
    id: DisplayId,
    access: AccessLine,
    instruction: Option<String>,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Div {
    let shell = shell.clone();
    let color = if access.paused {
        theme.secondary
    } else {
        theme.orange
    };
    let hint = match instruction {
        Some(words) => tf!(
            "{}\nThe agent relayed: “{words}”",
            "{}\nagent 转达：“{words}”",
            access.long
        ),
        None => access.long.clone(),
    };
    div()
        .flex_none()
        // In line with the header's title.
        .pl(px(16.))
        .pr(px(12.))
        .pb(px(8.))
        .flex()
        .items_center()
        .gap(px(8.))
        .child(
            div()
                .id("access")
                .flex_1()
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(px(12.))
                .text_color(color)
                .tooltip(move |_, cx| super::shell::hint(hint.clone(), cx))
                .tooltip_show_delay(super::shell::HINT_DELAY)
                .child(
                    svg()
                        .path("icons/give.svg")
                        .flex_none()
                        .size(px(12.))
                        .text_color(color),
                )
                .child(div().min_w_0().truncate().child(access.long)),
        )
        .child(button(
            "revoke-access",
            t("Revoke", "撤销授权").to_string(),
            None,
            None,
            theme,
            move |cx| tell(&shell, cx, move |shell, cx| shell.revoke_access(id, cx)),
        ))
}

/// The steps of the Help Request the user is answering, numbered, between
/// the header and the display. Not over the display: clicks there are the
/// user's input to it.
/// One of a phone's side keys: a machined nub in the card's own fill and
/// edge, standing `PHONE_KEY_DEPTH` off the card. It reaches out a point
/// under the pointer and sinks in while pressed. While the phone is not
/// available, it stays in place, quieter.
/// `span` is the key's top and length as fractions of the rail beside the
/// screen.
#[allow(clippy::too_many_arguments)]
fn side_key(
    key: PhoneKey,
    (top, len): (f32, f32),
    right: bool,
    available: bool,
    phone: PhoneId,
    shell: WeakEntity<Shell>,
    theme: &Theme,
) -> impl IntoElement {
    let (id, group, name) = match key {
        PhoneKey::Mute => ("phone-key-mute", "phone-key-mute-g", t("Mute", "静音")),
        PhoneKey::VolumeUp => (
            "phone-key-volume-up",
            "phone-key-volume-up-g",
            t("Volume Up", "调高音量"),
        ),
        PhoneKey::VolumeDown => (
            "phone-key-volume-down",
            "phone-key-volume-down-g",
            t("Volume Down", "调低音量"),
        ),
        _ => (
            "phone-key-power",
            "phone-key-power-g",
            t("Power / Lock", "电源 / 锁屏"),
        ),
    };
    let tip: SharedString = name.into();
    let live = available;

    let nub = div()
        .id(id)
        .absolute()
        .top_0()
        .bottom_0()
        .w(px(PHONE_KEY_DEPTH))
        .bg(theme.card)
        .border_color(theme.card_border)
        .border_t_1()
        .border_b_1()
        .map(|d| {
            // Flush with the card's outer edge, open toward it.
            if right {
                d.left(px(PHONE_KEY_REACH)).border_r_1().rounded_r(px(1.5))
            } else {
                d.right(px(PHONE_KEY_REACH)).border_l_1().rounded_l(px(1.5))
            }
        })
        .when(!live, |d| d.opacity(0.5))
        .when(live, |d| {
            d.group_hover(group, |s| {
                s.w(px(PHONE_KEY_DEPTH_HOVER))
                    .border_color(theme.secondary.opacity(0.55))
            })
            .group_active(group, |s| s.w(px(PHONE_KEY_DEPTH_PRESSED)))
        });

    div()
        .id(group)
        .group(group)
        .role(Role::Button)
        .aria_label(name)
        .tooltip(move |_, cx| super::shell::hint(tip.clone(), cx))
        .tooltip_show_delay(super::shell::HINT_DELAY)
        .absolute()
        .left_0()
        .right_0()
        .top(gpui::relative(top))
        .h(gpui::relative(len))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .when(live, |d| {
            d.on_click(move |_, _, cx| {
                let phone = phone.clone();
                tell(&shell, cx, move |shell, cx| shell.phone_key(phone, key, cx));
            })
        })
        .child(nub)
        .child(measure(id))
}

fn steps_view(steps: &[String], theme: &Theme) -> gpui::Div {
    div()
        .flex_none()
        // In line with the header's title.
        .pl(px(16.))
        .pr(px(12.))
        .pb(px(8.))
        .flex()
        .flex_col()
        .gap(px(3.))
        .children(steps.iter().enumerate().map(|(index, step)| {
            div()
                .flex()
                .gap(px(6.))
                .text_size(px(12.))
                .child(
                    div()
                        .flex_none()
                        .w(px(14.))
                        .text_color(theme.accent)
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(format!("{}.", index + 1)),
                )
                .child(div().min_w_0().text_color(theme.label).child(step.clone()))
        }))
}

/// One clickable pill button inside the phone Viewer's Setup view.
fn setup_button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    disabled: bool,
    theme: &Theme,
    on_press: impl Fn(&mut Shell, &mut Context<Shell>) + 'static,
    shell: WeakEntity<Shell>,
) -> gpui::Stateful<gpui::Div> {
    let bg = if primary {
        if disabled {
            theme.accent.opacity(0.45)
        } else {
            theme.accent
        }
    } else {
        theme.control
    };
    let fg = if primary {
        gpui::white()
    } else if disabled {
        theme.secondary
    } else {
        theme.label
    };
    let on_press = std::rc::Rc::new(on_press);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .h(px(30.))
        .px(px(14.))
        .rounded(px(8.))
        .bg(bg)
        .when(!disabled, |d| {
            d.hover(|s| {
                if primary {
                    s.opacity(0.88)
                } else {
                    s.bg(theme.control_hover)
                }
            })
            .active(|s| s.opacity(0.75))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(move |_, _, cx| {
                cx.stop_propagation();
                let on_press = std::rc::Rc::clone(&on_press);
                tell(&shell, cx, move |shell, cx| on_press(shell, cx));
            })
        })
        .flex()
        .items_center()
        .justify_center()
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(fg)
        .child(label)
        .child(measure(id))
}

/// What a phone in Setup needed lacks and how to set it up, where its
/// picture would be (#378). Includes one-click actions (Start USB Control,
/// Open iPhone Mirroring, Restart ADB) and updates automatically as soon as
/// the phone answers.
fn setup_view(
    phone: &agent_screen_model::phone::PhoneInfo,
    retrying: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> gpui::Div {
    use agent_screen_model::phone::{AndroidSetupKind, classify_android_setup};
    use agent_screen_model::remote_phone::{
        format_host_port, is_remote_ios_serial, parse_remote_ios_serial,
    };
    use agent_screen_model::wda::WdaPhase;

    let mut actions: Vec<gpui::AnyElement> = Vec::new();
    let mut detail_box: Option<(String, gpui::Hsla)> = None;
    let retry_label = if retrying {
        t("Checking…", "正在检测…")
    } else {
        t("Retry Connection", "重试连接")
    };
    let reconnect_label = if retrying {
        t("Checking…", "正在检测…")
    } else {
        t("Reconnect", "重新连接")
    };

    let (title, steps, other): (&str, Vec<&str>, Option<&str>) = match phone.platform {
        PhonePlatform::IosUsb if is_remote_ios_serial(&phone.serial) => {
            let retry_id = phone.id.clone();
            let remove_id = phone.id.clone();
            let target_addr = parse_remote_ios_serial(&phone.serial)
                .map(|t| format_host_port(&t.host, t.http_port))
                .unwrap_or_else(|| phone.serial.clone());
            if retrying {
                detail_box = Some((
                    tf!("Checking {target_addr}…", "正在检测 {target_addr}…"),
                    theme.label,
                ));
            } else if let Some(note) = phone
                .status_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let text = if note.contains(&target_addr) {
                    note.to_string()
                } else {
                    format!("{target_addr}\n{note}")
                };
                detail_box = Some((text, theme.orange));
            } else {
                detail_box = Some((target_addr, theme.secondary));
            }
            actions.push(
                setup_button(
                    "setup-retry-remote",
                    retry_label,
                    true,
                    retrying,
                    theme,
                    move |shell, cx| shell.retry_remote_phone(retry_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            actions.push(
                setup_button(
                    "setup-remove-remote",
                    t("Remove", "移除"),
                    false,
                    false,
                    theme,
                    move |shell, cx| shell.remove_phone(remove_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            (
                t(
                    "Remote iPhone isn’t reachable yet",
                    "暂时连不上这台远程 iPhone",
                ),
                vec![
                    t(
                        "Check that Tailscale or EraMesh is connected on both devices",
                        "确认两端设备的 Tailscale 或 EraMesh 已连接",
                    ),
                    t(
                        "Ensure WebDriverAgent or AgentScreen share-ios is running on the remote side",
                        "确认远端正在运行 WebDriverAgent 或 AgentScreen share-ios",
                    ),
                ],
                None,
            )
        }
        PhonePlatform::IosUsb => {
            let phase = crate::phone::wda::phase(&phone.serial);
            let env = crate::phone::wda::cached_environment();
            let has_mirroring = crate::phone::ios_mirroring::is_installed();
            let udid = phone.serial.clone();

            match phase {
                WdaPhase::Downloading | WdaPhase::Building | WdaPhase::Starting => {
                    let status = match phase {
                        WdaPhase::Downloading => t(
                            "Downloading WebDriverAgent source…",
                            "正在下载 WebDriverAgent 源码…",
                        ),
                        WdaPhase::Building => t(
                            "Building and signing WebDriverAgent with Xcode (first time takes ~1 min)…",
                            "正在通过 Xcode 编译并签名 WebDriverAgent（首次约需 1 分钟）…",
                        ),
                        _ => t(
                            "Starting WebDriverAgent on your iPhone…",
                            "正在 iPhone 上启动 WebDriverAgent…",
                        ),
                    };
                    detail_box = Some((status.to_string(), theme.label));
                    if has_mirroring {
                        actions.push(
                            setup_button(
                                "setup-open-mirroring",
                                t("Use iPhone Mirroring", "改用“iPhone 镜像”"),
                                false,
                                false,
                                theme,
                                |shell, cx| shell.open_iphone_mirroring(cx),
                                shell.clone(),
                            )
                            .into_any_element(),
                        );
                    }
                    (
                        t("Setting up USB control…", "正在配置 USB 控制…"),
                        Vec::new(),
                        None,
                    )
                }
                WdaPhase::Failed(failure) => {
                    let reconnect_id = phone.id.clone();
                    let msg = match crate::i18n::lang() {
                        crate::i18n::Lang::ZhHans => failure.summary_zh(),
                        crate::i18n::Lang::En => failure.summary_en(),
                    };
                    detail_box = Some((msg, theme.orange));
                    actions.push(
                        setup_button(
                            "setup-start-wda",
                            t("Retry USB Control", "重试 USB 控制"),
                            env.has_xcode || !has_mirroring,
                            false,
                            theme,
                            move |shell, cx| shell.start_ios_wda(udid.clone(), cx),
                            shell.clone(),
                        )
                        .into_any_element(),
                    );
                    actions.push(
                        setup_button(
                            "setup-reconnect",
                            reconnect_label,
                            false,
                            retrying,
                            theme,
                            move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                            shell.clone(),
                        )
                        .into_any_element(),
                    );
                    if has_mirroring {
                        actions.push(
                            setup_button(
                                "setup-open-mirroring",
                                t("Open iPhone Mirroring", "打开“iPhone 镜像”"),
                                !env.has_xcode,
                                false,
                                theme,
                                |shell, cx| shell.open_iphone_mirroring(cx),
                                shell.clone(),
                            )
                            .into_any_element(),
                        );
                    }
                    (
                        t("USB control needs a quick step", "USB 控制需要完成一步"),
                        Vec::new(),
                        None,
                    )
                }
                WdaPhase::Idle | WdaPhase::Running => {
                    let reconnect_id = phone.id.clone();
                    actions.push(
                        setup_button(
                            "setup-start-wda",
                            t("Start USB Control", "启动 USB 控制"),
                            env.has_xcode || !has_mirroring,
                            false,
                            theme,
                            move |shell, cx| shell.start_ios_wda(udid.clone(), cx),
                            shell.clone(),
                        )
                        .into_any_element(),
                    );
                    actions.push(
                        setup_button(
                            "setup-reconnect",
                            reconnect_label,
                            false,
                            retrying,
                            theme,
                            move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                            shell.clone(),
                        )
                        .into_any_element(),
                    );
                    if has_mirroring {
                        actions.push(
                            setup_button(
                                "setup-open-mirroring",
                                t(
                                    "Open iPhone Mirroring (No Setup)",
                                    "打开“iPhone 镜像”（免配置）",
                                ),
                                !env.has_xcode,
                                false,
                                theme,
                                |shell, cx| shell.open_iphone_mirroring(cx),
                                shell.clone(),
                            )
                            .into_any_element(),
                        );
                    }
                    if env.has_xcode {
                        (
                            t(
                                "Ready for USB control on this iPhone",
                                "这台 iPhone 可一键启动 USB 控制",
                            ),
                            vec![
                                t(
                                    "Unlock your iPhone and tap Trust This Computer",
                                    "解锁 iPhone 并点击“信任此电脑”",
                                ),
                                t(
                                    "Turn on Developer Mode in Settings -> Privacy & Security",
                                    "在“设置 -> 隐私与安全性”中打开“开发者模式”",
                                ),
                                t("Click Start USB Control below", "点击下方“启动 USB 控制”"),
                            ],
                            None,
                        )
                    } else {
                        (
                            t(
                                "Start USB Control or open iPhone Mirroring",
                                "启动 USB 控制或打开“iPhone 镜像”",
                            ),
                            vec![
                                t(
                                    "Click Open iPhone Mirroring below (no setup needed)",
                                    "点击下方“打开 iPhone 镜像”（无需额外配置）",
                                ),
                                t(
                                    "Or click Start USB Control if WebDriverAgent is already installed on this iPhone",
                                    "如果这台 iPhone 已安装 WebDriverAgent，也可直接点“启动 USB 控制”",
                                ),
                            ],
                            Some(t(
                                "First-time USB WebDriverAgent signing requires Xcode from the App Store.",
                                "首次签名安装 WebDriverAgent 需要从 App Store 安装 Xcode。",
                            )),
                        )
                    }
                }
            }
        }
        PhonePlatform::IphoneMirroring => {
            let reconnect_id = phone.id.clone();
            if crate::phone::ios_mirroring::is_installed() {
                actions.push(
                    setup_button(
                        "setup-open-mirroring",
                        t("Open iPhone Mirroring", "打开“iPhone 镜像”"),
                        true,
                        false,
                        theme,
                        |shell, cx| shell.open_iphone_mirroring(cx),
                        shell.clone(),
                    )
                    .into_any_element(),
                );
            }
            actions.push(
                setup_button(
                    "setup-reconnect",
                    reconnect_label,
                    false,
                    retrying,
                    theme,
                    move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            (
                t("iPhone Mirroring isn’t open", "“iPhone 镜像”未打开"),
                vec![
                    t(
                        "Click Open iPhone Mirroring below",
                        "点击下方“打开 iPhone 镜像”",
                    ),
                    t(
                        "Unlock it once with your Mac password or Touch ID",
                        "用 Mac 密码或触控 ID 解锁一次",
                    ),
                ],
                None,
            )
        }
        PhonePlatform::Android
            if crate::phone::remote::endpoint_for_phone_id(&phone.id).is_some() =>
        {
            let retry_id = phone.id.clone();
            let remove_id = phone.id.clone();
            let target_addr = crate::phone::remote::endpoint_for_phone_id(&phone.id)
                .map(|ep| ep.addr_string())
                .unwrap_or_else(|| phone.serial.clone());
            if retrying {
                detail_box = Some((
                    tf!("Checking {target_addr}…", "正在检测 {target_addr}…"),
                    theme.label,
                ));
            } else if let Some(note) = phone
                .status_note
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let text = if note.contains(&target_addr) {
                    note.to_string()
                } else {
                    format!("{target_addr}\n{note}")
                };
                detail_box = Some((text, theme.orange));
            } else {
                detail_box = Some((target_addr, theme.secondary));
            }
            actions.push(
                setup_button(
                    "setup-retry-remote",
                    retry_label,
                    true,
                    retrying,
                    theme,
                    move |shell, cx| shell.retry_remote_phone(retry_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            actions.push(
                setup_button(
                    "setup-remove-remote",
                    t("Remove", "移除"),
                    false,
                    false,
                    theme,
                    move |shell, cx| shell.remove_phone(remove_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            (
                t(
                    "Remote Android isn’t reachable yet",
                    "暂时连不上这台远程 Android",
                ),
                vec![
                    t(
                        "Check that Tailscale or EraMesh is connected and the port forward is active",
                        "确认 Tailscale 或 EraMesh 已连接且端口转发正常",
                    ),
                    t(
                        "Ensure wireless ADB (for example adb tcpip 5555) is listening on the phone",
                        "确认手机已开启无线 ADB（例如 adb tcpip 5555）",
                    ),
                ],
                None,
            )
        }
        PhonePlatform::Android => {
            let reconnect_id = phone.id.clone();
            actions.push(
                setup_button(
                    "setup-restart-adb",
                    t("Restart ADB", "重启 ADB"),
                    true,
                    false,
                    theme,
                    |shell, cx| shell.restart_adb(cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            actions.push(
                setup_button(
                    "setup-scan-again",
                    t("Reconnect", "重新连接"),
                    false,
                    false,
                    theme,
                    move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                    shell.clone(),
                )
                .into_any_element(),
            );
            match classify_android_setup(phone.status_note.as_deref()) {
                AndroidSetupKind::Unauthorized => (
                    t(
                        "Allow USB debugging on this Android phone",
                        "请在这台 Android 手机上允许 USB 调试",
                    ),
                    vec![
                        t(
                            "Unlock the phone and check the USB debugging dialog",
                            "解锁手机，查看屏幕上的“允许 USB 调试”弹窗",
                        ),
                        t(
                            "Tick Always allow from this computer and tap Allow",
                            "勾选“一律允许使用这台计算机进行调试”并点“允许”",
                        ),
                    ],
                    None,
                ),
                AndroidSetupKind::Offline => (
                    t(
                        "This Android phone is offline",
                        "这台 Android 手机处于离线状态",
                    ),
                    vec![
                        t(
                            "Click Restart ADB below, or reconnect the USB cable",
                            "点击下方“重启 ADB”，或重新插拔 USB 数据线",
                        ),
                        t(
                            "Keep the phone unlocked and allow USB debugging",
                            "保持手机解锁并允许 USB 调试",
                        ),
                    ],
                    None,
                ),
                AndroidSetupKind::Other => (
                    t(
                        "This Android phone isn’t ready yet",
                        "这台 Android 手机尚未就绪",
                    ),
                    vec![
                        t(
                            "Unlock the phone and allow USB debugging for this Mac",
                            "解锁手机，并允许这台 Mac 进行 USB 调试",
                        ),
                        t(
                            "If it stays offline, click Restart ADB below",
                            "如果仍然离线，请点击下方“重启 ADB”",
                        ),
                    ],
                    None,
                ),
            }
        }
        PhonePlatform::IosSimulator => (
            t("This simulator isn’t running", "这个模拟器未运行"),
            vec![t(
                "Boot it in Xcode’s Simulator",
                "在 Xcode 的模拟器中启动它",
            )],
            None,
        ),
    };
    div()
        .size_full()
        .flex()
        .flex_col()
        .justify_center()
        .gap(px(10.))
        .px(px(20.))
        .child(
            div().flex().justify_center().child(
                svg()
                    .path("icons/phone.svg")
                    .size(px(26.))
                    .text_color(theme.orange),
            ),
        )
        .child(
            div()
                .text_center()
                .text_size(px(13.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(title),
        )
        .children(detail_box.map(|(text, color)| {
            div()
                .px(px(10.))
                .py(px(8.))
                .rounded(px(8.))
                .bg(theme.label.opacity(0.05))
                .text_size(px(11.5))
                .line_height(px(15.5))
                .text_color(color)
                .child(text)
        }))
        .when(!steps.is_empty(), |d| {
            d.child(div().flex().flex_col().gap(px(5.)).children(
                steps.into_iter().enumerate().map(|(index, step)| {
                    div()
                        .flex()
                        .gap(px(6.))
                        .text_size(px(12.))
                        .child(
                            div()
                                .flex_none()
                                .w(px(14.))
                                .text_color(theme.accent)
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(format!("{}.", index + 1)),
                        )
                        .child(div().min_w_0().text_color(theme.label).child(step))
                }),
            ))
        })
        .when(!actions.is_empty(), |d| {
            d.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .pt(px(2.))
                    .children(actions),
            )
        })
        .children(other.map(|other| {
            div()
                .text_size(px(11.5))
                .text_color(theme.secondary)
                .child(other)
        }))
        .child(
            div()
                .text_center()
                .text_size(px(11.))
                .text_color(theme.secondary)
                .child(t(
                    "Agent Screen checks again every few seconds.",
                    "Agent Screen 每隔几秒会重新检查。",
                )),
        )
}

#[allow(clippy::too_many_arguments)]
fn header(
    id: DisplayId,
    label: &str,
    recording: bool,
    status: gpui::AnyElement,
    kind: Kind,
    waiting: Wait,
    agent: &str,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let primary = match kind {
        Kind::Manual => None,
        Kind::Agent => Some((t("Take Over", "接手操作").to_string(), None, None)),
        Kind::Help => Some((
            t("Take Over", "接手操作").to_string(),
            Some("icons/hand.svg"),
            Some(theme.orange),
        )),
        Kind::Takeover => Some((
            tf!("Let {agent} Continue", "让 {agent} 继续"),
            Some("icons/play.svg"),
            Some(theme.accent),
        )),
        Kind::Review | Kind::Disconnected => Some((
            t("Review Windows…", "查看窗口…").to_string(),
            None,
            Some(theme.accent),
        )),
    };
    let primary_shell = shell.clone();
    let close_shell = shell.clone();
    let dismiss_shell = shell.clone();
    div()
        .id("header")
        .h(px(HEADER))
        .flex_none()
        .flex()
        .items_center()
        .pl(px(16.))
        .pr(px(12.))
        .gap(px(8.))
        // Dragging the header moves the panel.
        .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
        .child(
            div()
                .flex_1()
                .min_w(px(120.))
                .flex()
                .flex_col()
                .gap(px(1.))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .text_size(px(13.))
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .text_color(theme.label)
                                .truncate()
                                .child(label.to_string()),
                        )
                        .when(recording, |d| d.child(recording_badge(theme))),
                )
                .child(status),
        )
        // The agent waits for the user to leave an app: they may let it
        // continue now instead (`control::front_hold`).
        .when(waiting != Wait::Front, |d| {
            LET_CONTINUE.with(|b| b.set(None));
            d
        })
        // In Auto: a Window Request waits for a window the user is using,
        // or real input for their hands (ADR 0025).
        .when_some(
            match waiting {
                Wait::Window(serial) => Some(serial),
                _ => None,
            },
            |d, serial| {
                let (give, keep) = (shell.clone(), shell.clone());
                d.child(button(
                    "window-wait-give",
                    t("Hand Over", "交给它").to_string(),
                    None,
                    Some(theme.accent),
                    theme,
                    move |cx| {
                        tell(&give, cx, move |shell, cx| {
                            shell.answer_window_wait(
                                id,
                                Some(serial),
                                crate::autonomy::WaitAnswer::HandOver,
                                cx,
                            );
                        })
                    },
                ))
                .child(button(
                    "window-wait-keep",
                    t("Keep", "保留").to_string(),
                    None,
                    None,
                    theme,
                    move |cx| {
                        tell(&keep, cx, move |shell, cx| {
                            shell.answer_window_wait(
                                id,
                                Some(serial),
                                crate::autonomy::WaitAnswer::Keep,
                                cx,
                            );
                        })
                    },
                ))
            },
        )
        .when(waiting == Wait::Hands, |d| {
            let allow = shell.clone();
            d.child(button(
                "hands-continue",
                t("Let the agent continue", "让 Agent 继续").to_string(),
                Some("icons/play.svg"),
                Some(theme.accent),
                theme,
                move |cx| tell(&allow, cx, move |shell, cx| shell.allow_hands(id, cx)),
            ))
        })
        .when(waiting == Wait::Front, |d| {
            let shell = shell.clone();
            d.child(
                button(
                    "let-continue",
                    t("Let the agent continue", "让 Agent 继续").to_string(),
                    Some("icons/play.svg"),
                    Some(theme.accent),
                    theme,
                    |_| {},
                )
                .on_click(move |_, window, cx| {
                    super::shell::let_continue(&shell, id, window, cx);
                })
                .child(
                    canvas(
                        |bounds, _, _| LET_CONTINUE.with(|b| b.set(Some(bounds))),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .top_0()
                    .left_0()
                    .size_full(),
                ),
            )
        })
        .when_some(primary, |d, (title, icon, color)| {
            d.child(button("primary", title, icon, color, theme, move |cx| {
                tell(&primary_shell, cx, move |shell, cx| shell.primary(id, cx))
            }))
        })
        .child(
            div()
                .flex_none()
                .h(px(28.))
                .flex()
                .rounded_full()
                .overflow_hidden()
                .bg(theme.control)
                .child(menu_button(
                    id,
                    WindowMenu::Give,
                    match kind {
                        Kind::Manual => t("Move Here", "移到这里"),
                        _ => t("Give", "交给"),
                    },
                    // An ended display takes no more windows.
                    !matches!(kind, Kind::Review | Kind::Disconnected),
                    theme,
                    shell,
                ))
                .child(div().w(px(1.)).my(px(6.)).bg(theme.secondary.opacity(0.25)))
                .child(menu_button(
                    id,
                    WindowMenu::TakeBack,
                    t("Take Back", "取回"),
                    true,
                    theme,
                    shell,
                )),
        )
        .child(icon_button(
            "close-display",
            "icons/close.svg",
            t("Close Display…", "关闭显示器…"),
            theme,
            move |cx| tell(&dismiss_shell, cx, move |shell, cx| shell.dismiss(id, cx)),
        ))
        .child(icon_button(
            "collapse",
            "icons/chevron-up.svg",
            t("Collapse to Menu Bar", "收起到菜单栏"),
            theme,
            move |cx| {
                tell(&close_shell, cx, |shell, cx| {
                    shell.close_viewer(crate::ui::shell::By::User, cx)
                })
            },
        ))
}

/// Where the header's "Let the agent continue" button was at the last
/// paint, while it shows.
pub fn let_continue_button() -> Option<Bounds<Pixels>> {
    LET_CONTINUE.with(Cell::get)
}

/// The header's two menus: the user's windows to give the agent, and the
/// display's windows to take back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowMenu {
    Give,
    TakeBack,
}

impl WindowMenu {
    fn index(self) -> usize {
        self as usize
    }

    /// Where its button was at the last paint.
    pub fn button(self) -> Option<Bounds<Pixels>> {
        MENU_BUTTONS.with(Cell::get)[self.index()]
    }
}

/// A button that drops `menu`: one half of the Give | Take Back pair.
fn menu_button(
    id: DisplayId,
    menu: WindowMenu,
    title: &'static str,
    enabled: bool,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
) -> impl IntoElement {
    let (element_id, icon) = match menu {
        WindowMenu::Give => ("give", "icons/give.svg"),
        WindowMenu::TakeBack => ("take-back", "icons/take-back.svg"),
    };
    let fg = if enabled {
        theme.label
    } else {
        theme.secondary.opacity(0.6)
    };
    let shell = shell.clone();
    div()
        .id(element_id)
        .relative()
        .role(Role::Button)
        .aria_label(title)
        .flex_none()
        .h(px(28.))
        .flex()
        .items_center()
        .gap(px(5.))
        .px(px(12.))
        // GPUI clips children to rectangles, so each half rounds its own
        // outer side for the hover to match the capsule.
        .map(|d| match menu {
            WindowMenu::Give => d.rounded_l_full(),
            WindowMenu::TakeBack => d.rounded_r_full(),
        })
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .when(enabled, |d| {
            d.hover(|s| s.bg(theme.control_hover))
                .active(|s| s.opacity(0.7))
                .on_click(move |_, _, cx| {
                    let below = menu.button();
                    tell(&shell, cx, move |shell, cx| {
                        shell.window_menu(id, menu, below, cx)
                    })
                })
        })
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(svg().path(icon).flex_none().size(px(14.)).text_color(fg))
        .child(title)
        .child(
            canvas(
                move |bounds, _, _| {
                    MENU_BUTTONS.with(|b| {
                        let mut all = b.get();
                        all[menu.index()] = Some(bounds);
                        b.set(all);
                    })
                },
                |_, _, _, _| {},
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
}

/// A capsule button. `prominent` fills it with that color.
fn button(
    id: &'static str,
    title: String,
    icon: Option<&'static str>,
    prominent: Option<Hsla>,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    // Tinted buttons rest a little faded and light up on hover.
    let (bg, hover, fg) = match prominent {
        Some(color) => (color.opacity(0.88), color, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(SharedString::from(title.clone()))
        .flex_none()
        // A long agent name truncates instead of squeezing the title.
        .max_w(px(220.))
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(4.))
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| action(cx))
        .when_some(icon, |d, path| {
            d.child(svg().path(path).flex_none().size(px(13.)).text_color(fg))
        })
        .child(div().min_w_0().truncate().child(title))
}

fn icon_button(
    id: &'static str,
    icon: &'static str,
    hint: &'static str,
    theme: &Theme,
    action: impl Fn(&mut App) + 'static,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(hint)
        .tooltip(move |_, cx| super::shell::hint(hint, cx))
        .tooltip_show_delay(super::shell::HINT_DELAY)
        .flex_none()
        .size(px(28.))
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        .bg(theme.control)
        .hover(|s| s.bg(theme.control_hover))
        .active(|s| s.opacity(0.7))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_click(move |_, _, cx| action(cx))
        .child(svg().path(icon).size(px(14.)).text_color(theme.label))
}

/// Where the display image sits in `bounds`: aspect-fit, centered.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The input method composes in the Viewer: its text stays here, marked,
/// until the user picks, and only the finished text goes to the target
/// (ADR 0008, issue #117). The document is the marked text alone, since
/// the target's text is the target's.
impl EntityInputHandler for Viewer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let units: Vec<u16> = self
            .marked
            .as_ref()
            .map(|(text, _)| text.encode_utf16().collect())
            .unwrap_or_default();
        let end = range.end.min(units.len());
        let start = range.start.min(end);
        *adjusted = Some(start..end);
        Some(String::from_utf16_lossy(&units[start..end]))
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        let range = match &self.marked {
            Some((text, selected)) => selected.clone().unwrap_or_else(|| {
                let end = utf16_len(text);
                end..end
            }),
            None => 0..0,
        };
        Some(UTF16Selection {
            range,
            reversed: false,
        })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.as_ref().map(|(text, _)| 0..utf16_len(text))
    }

    /// AppKit's unmark accepts the marked text as typed.
    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some((text, _)) = self.marked.take() {
            viewer_input::commit(&text);
            cx.notify();
        }
    }

    /// The target gets the text. A range outside the marked text names
    /// text already sent, which the Viewer can't take back: sending the
    /// correction too would type it twice, so it is left out.
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let composing = self.marked.take().is_some();
        cx.notify();
        if !composing && range.is_some_and(|r| !r.is_empty()) {
            log::warn!("viewer: input method replaced text already sent; left out");
            viewer_input::ignored();
            return;
        }
        viewer_input::commit(text);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.marked = (!text.is_empty()).then(|| (text.to_string(), selected));
        viewer_input::set_marked((!text.is_empty()).then_some(text));
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let [x, y, width, height] = viewer_input::caret_in_window()?.map(|v| v as f32);
        Some(Bounds::new(
            point(px(x), px(y)),
            size(px(width.max(1.)), px(height.max(1.))),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: gpui::Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

fn content_rect(bounds: Bounds<Pixels>, display: (f64, f64)) -> Bounds<Pixels> {
    let (w, h) = (
        f32::from(bounds.size.width).max(0.),
        f32::from(bounds.size.height).max(0.),
    );
    let scale = (w / display.0 as f32).min(h / display.1 as f32);
    let fit = size(px(display.0 as f32 * scale), px(display.1 as f32 * scale));
    Bounds::new(
        point(
            bounds.origin.x + (bounds.size.width - fit.width) / 2.,
            bounds.origin.y + (bounds.size.height - fit.height) / 2.,
        ),
        fit,
    )
}

impl Viewer {
    #[allow(clippy::too_many_arguments)]
    fn screen(
        &self,
        id: DisplayId,
        size: (f64, f64),
        frame: Option<core_video::pixel_buffer::CVPixelBuffer>,
        pointer: Option<crate::model::AgentPointer>,
        outline: Option<(Hsla, f32)>,
        typing: Option<(FocusHandle, Entity<Viewer>)>,
        theme: &Theme,
    ) -> impl IntoElement {
        let frame_pixels = crate::mac::click_diagnostics::enabled()
            .then(|| {
                frame
                    .as_ref()
                    .map(|f| [f.get_width_of_plane(0), f.get_height_of_plane(0)])
            })
            .flatten();
        let picture = match frame {
            Some(frame) => surface(frame)
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None => super::peek::waiting(id, 13.).into_any_element(),
        };
        // The native input monitor needs to know where the image is.
        // Without Screen Recording the picture stops; the notice over it
        // takes the clicks.
        let denied = !crate::mac::permissions::last().screen;
        // Posting input to an app needs Accessibility, the Viewer's too.
        let no_input = !crate::mac::permissions::last().accessibility;
        let blocked = self.sheet.is_some() || denied || no_input;
        let input = canvas(
            |_, _, _| {},
            move |bounds, _, window: &mut Window, cx| {
                if let Some((focus, viewer)) = typing {
                    window.handle_input(&focus, ElementInputHandler::new(bounds, viewer), cx);
                }
                let c = content_rect(bounds, size);
                IMAGE.with(|i| {
                    i.set(Some((
                        f32::from(c.origin.x - bounds.origin.x),
                        f32::from(c.origin.y - bounds.origin.y),
                        f32::from(c.size.width),
                    )))
                });
                let rect = [c.origin.x, c.origin.y, c.size.width, c.size.height]
                    .map(|v| f32::from(v) as f64);
                viewer_input::layout(Some(rect), blocked, frame_pixels);
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        div()
            .id("screen")
            .role(Role::Image)
            .aria_label(t("Display picture", "显示器画面"))
            .relative()
            .size_full()
            .rounded(px(SCREEN_RADIUS))
            .overflow_hidden()
            .bg(theme.screen_empty)
            .child(picture)
            .child(theme::round_corners(SCREEN_RADIUS, theme.card))
            // The capture leaves out the user's menu bar; the agent app's
            // own menus go in its place, where a click opens them.
            .when_some(IMAGE.with(Cell::get), |d, image| {
                d.child(menu_strip(
                    self.menu_bar.clone(),
                    image,
                    id,
                    size,
                    self.refused,
                    theme,
                ))
            })
            .child(pointer::layer(id, pointer, size, theme.accent))
            .when_some(outline, |d, (color, width)| {
                d.child(
                    div()
                        .absolute()
                        .inset_0()
                        .rounded(px(SCREEN_RADIUS))
                        .border(px(width))
                        .border_color(color),
                )
            })
            .child(input)
            .when(denied, |d| {
                d.child(denied_notice(self.shell.clone(), theme))
            })
            .when(!denied && no_input, |d| {
                d.child(ax_notice(self.shell.clone(), theme))
            })
    }

    fn render_phone(
        &mut self,
        phone_id: &str,
        theme: &Theme,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        PHONE_CONTROLS.with(|c| c.borrow_mut().clear());
        let core = self.core.read(cx);
        let Some(phone) = core.phones.get(phone_id).cloned() else {
            return div().size_full().into_any_element();
        };
        let label = phone.label();
        let agent = super::shell::shown_client(phone.agent_name());
        let platform_label = t(
            phone.info.platform_label_en(),
            phone.info.platform_label_zh(),
        );
        let frame = phone
            .info
            .available
            .then(|| self.phone_streams.read(cx).frame(phone_id))
            .flatten();
        // Match the layout and input space to the live frame's aspect and
        // orientation: when the phone rotates to landscape while `wm size`
        // still reports portrait, `surface` fits the landscape frame, so
        // `content_rect` and `map_viewer_point` must follow it.
        let frame_dims = frame.as_ref().and_then(|f| {
            let (w, h) = (f.get_width() as u32, f.get_height() as u32);
            (w > 0 && h > 0).then_some((w, h))
        });
        let (size, screen_size) = oriented_phone_sizes(
            frame_dims,
            phone.info.logical_size(),
            phone.info.screen_size,
        );
        let steps = if phone.takeover {
            phone.help_steps.clone()
        } else {
            Vec::new()
        };
        let is_live = phone.owner.is_some();
        let in_takeover = phone.takeover;
        // The words the agent relayed, on hover, as a display's access line
        // shows them.
        let instruction = phone
            .user_instruction
            .clone()
            .filter(|_| is_live)
            .map(|words| tf!("The agent relayed: “{words}”", "agent 转达：“{words}”"));
        let is_direct = crate::phone::takes_direct(&phone.info);

        // As a display's Viewer says it (`status::Status::of`).
        let (status_text, status_color, dot_color): (String, Hsla, Hsla) = if in_takeover {
            let text = match &phone.help_reason {
                Some(reason) => tf!(
                    "You’re in control. {agent} asked: {reason}",
                    "你在操作。{agent} 请你：{reason}"
                ),
                None => tf!(
                    "You’re in control. {agent} is waiting to continue.",
                    "你在操作，{agent} 在等你交还"
                ),
            };
            (text, theme.accent, theme.accent)
        } else if let Some(reason) = phone.help_reason.as_ref().filter(|_| is_live) {
            (
                tf!("Needs your help: {reason}", "需要你帮助：{reason}"),
                theme.orange,
                theme.orange,
            )
        } else if is_live && phone.user_instruction.is_some() {
            (
                tf!(
                    "{agent} is operating on your word",
                    "{agent} 按你的指示操控中"
                ),
                theme.secondary,
                theme.accent,
            )
        } else if is_live {
            (
                tf!("{agent} is operating", "{agent} 正在操控"),
                theme.secondary,
                theme.accent,
            )
        } else if phone.info.available {
            (
                tf!("{platform_label} · Live", "{platform_label} · 已连接"),
                theme.secondary,
                theme.green,
            )
        } else {
            (
                t("Setup needed", "需要配置").to_string(),
                theme.orange,
                theme.orange,
            )
        };

        // A long reason doesn't fit one line: it shows in full on hover,
        // as on a display's Viewer; otherwise the relayed words do.
        let hover = if in_takeover || (is_live && phone.help_reason.is_some()) {
            Some(status_text.clone())
        } else {
            instruction
        };
        // Why the phone didn't take the user's last input, for a few
        // seconds, in place of the status, in full on hover.
        let (status_text, status_color, hover) = match self.phone_notice.clone() {
            Some(notice) => (notice.to_string(), theme.orange, Some(notice.to_string())),
            None => (status_text, status_color, hover),
        };
        let pid_primary = phone.info.id.clone();
        let pid_disconnect = phone.info.id.clone();
        let pid_remove = phone.info.id.clone();
        let shell_primary = self.shell.clone();
        let shell_disconnect = self.shell.clone();
        let shell_remove = self.shell.clone();
        let shell_close = self.shell.clone();

        // A compact title bar: the name and status on the left, controls on
        // the right, the last one concentric with the card's top corner.
        let mut header_row = div()
            .id("phone-header")
            .flex_none()
            .h(px(PHONE_HEADER))
            .pl(px(16.))
            .pr(px(PHONE_INSET))
            .flex()
            .items_center()
            .gap(px(6.))
            // Dragging the header moves the panel, as on a display's Viewer.
            .on_mouse_down(MouseButton::Left, |_, window, _| window.start_window_move())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mr(px(4.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(div().flex_none().size(px(6.)).rounded_full().bg(dot_color))
                            .child(
                                div()
                                    .min_w_0()
                                    .text_size(px(13.))
                                    .line_height(px(16.))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(label.clone()),
                            ),
                    )
                    .child(
                        div()
                            .id("phone-status")
                            .min_w_0()
                            .pl(px(12.))
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(status_color)
                            .when_some(hover, |d, words| {
                                d.tooltip(move |_, cx| super::shell::hint(words.clone(), cx))
                                    .tooltip_show_delay(super::shell::HINT_DELAY)
                            })
                            .child(status_text),
                    ),
            );

        if is_live {
            let (title, icon, prominent) = if in_takeover {
                (
                    tf!("Let {agent} Continue", "让 {agent} 继续"),
                    Some("icons/play.svg"),
                    Some(theme.accent),
                )
            } else if phone.help_reason.is_some() {
                // An open Help Request: Take Over stands out, as on a
                // display's Viewer.
                (
                    t("Take Over", "接手操作").to_string(),
                    Some("icons/hand.svg"),
                    Some(theme.orange),
                )
            } else {
                (
                    t("Take Over", "接手操作").to_string(),
                    Some("icons/hand.svg"),
                    None,
                )
            };
            header_row = header_row.child(
                button("phone-primary", title, icon, prominent, theme, move |cx| {
                    let pid = pid_primary.clone();
                    tell(&shell_primary, cx, move |shell, cx| {
                        if in_takeover {
                            shell.phone_hand_back(pid, cx);
                        } else {
                            shell.phone_take_over(pid, cx);
                        }
                    });
                })
                .child(measure("phone-primary")),
            );
            header_row = header_row.child(
                icon_button(
                    "phone-disconnect",
                    "icons/stop.svg",
                    t("Disconnect Agent", "断开 agent 控制"),
                    theme,
                    move |cx| {
                        let pid = pid_disconnect.clone();
                        tell(&shell_disconnect, cx, move |shell, cx| {
                            shell.phone_disconnect(pid, cx);
                        });
                    },
                )
                .child(measure("phone-disconnect")),
            );
        }
        header_row = header_row.child(
            icon_button(
                "phone-remove",
                "icons/close.svg",
                t("Remove Device", "移除设备"),
                theme,
                move |cx| {
                    let pid = pid_remove.clone();
                    tell(&shell_remove, cx, move |shell, cx| {
                        shell.remove_phone(pid, cx);
                    });
                },
            )
            .child(measure("phone-remove")),
        );
        header_row = header_row.child(
            icon_button(
                "phone-collapse",
                "icons/chevron-up.svg",
                t("Collapse to Menu Bar", "收起到菜单栏"),
                theme,
                move |cx| {
                    tell(&shell_close, cx, |shell, cx| {
                        shell.close_viewer(crate::ui::shell::By::User, cx)
                    })
                },
            )
            .child(measure("phone-collapse")),
        );

        let ratio = theme::phone_screen_ratio(phone.info.platform);
        let has_frame = phone.info.available && frame.is_some();
        let picture = match frame {
            Some(frame) if phone.info.available => surface(frame)
                .object_fit(ObjectFit::Contain)
                .size_full()
                .into_any_element(),
            None if phone.info.available => {
                let reconnect_id = phone.info.id.clone();
                let is_ios_usb = phone.info.platform == PhonePlatform::IosUsb;
                div()
                    .size_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(10.))
                    .px(px(24.))
                    .child(
                        svg()
                            .path("icons/phone.svg")
                            .size(px(26.))
                            .text_color(theme.secondary),
                    )
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(theme.secondary)
                            .text_center()
                            .child(t("Connecting to phone…", "正在连接手机画面…")),
                    )
                    .when(is_ios_usb, |d| {
                        d.child(
                            div()
                                .text_size(px(11.))
                                .text_color(theme.secondary)
                                .text_center()
                                .child(t(
                                    "If the iPhone is locked, press Power / Lock on the right or unlock on the phone.",
                                    "如果 iPhone 已锁屏，可点击右侧“电源 / 锁屏”键唤醒或在手机上解锁。",
                                )),
                        )
                    })
                    .child(
                        div().w(px(140.)).pt(px(4.)).child(setup_button(
                            "connecting-reconnect",
                            t("Reconnect", "重新连接"),
                            false,
                            false,
                            theme,
                            move |shell, cx| shell.reconnect_phone(reconnect_id.clone(), cx),
                            self.shell.clone(),
                        )),
                    )
                    .into_any_element()
            }
            // Whenever `!phone.info.available`, always show `setup_view` even if
            // a stale frame was cached before the disconnect, so Reconnect and
            // setup actions stay immediately reachable (#378).
            _ => {
                setup_view(&phone.info, self.phone_retrying, theme, &self.shell).into_any_element()
            }
        };

        // Before a frame arrives, a faint well in the phone's own shape
        // holds the place of the picture.
        let well_color = theme.control;
        let well = canvas(
            |_, _, _| {},
            move |bounds, _, window: &mut Window, _| {
                let c = content_rect(bounds, size);
                let r = theme::phone_screen_radius(ratio, c);
                window.paint_quad(gpui::fill(c, well_color).corner_radii(px(r)));
            },
        )
        .absolute()
        .inset_0();

        // Measures where the picture sits for input, rounds its corners in
        // the card's color (a surface only clips to rectangles), and draws
        // the agent's last touch. All on the fitted picture, not the box,
        // so a window a point off the phone's aspect leaks no corner.
        let pointer = (!in_takeover && is_live).then_some(phone.pointer).flatten();
        let phone_rect_measure = self.phone_rect.clone();
        let (card, accent) = (theme.card, theme.accent);
        let overlay = canvas(
            |_, _, _| {},
            move |bounds, _, window: &mut Window, _| {
                let c = content_rect(bounds, size);
                phone_rect_measure.set(Some((
                    f32::from(c.origin.x),
                    f32::from(c.origin.y),
                    f32::from(c.size.width),
                    f32::from(c.size.height),
                )));
                if has_frame {
                    theme::paint_corners(window, c, theme::phone_screen_radius(ratio, c), card);
                }
                if let Some(pt) = pointer {
                    let x = f32::from(c.origin.x)
                        + (pt.x as f32 / screen_size.0.max(1) as f32) * f32::from(c.size.width);
                    let y = f32::from(c.origin.y)
                        + (pt.y as f32 / screen_size.1.max(1) as f32) * f32::from(c.size.height);
                    let dot = Bounds::new(
                        point(px(x - 10.), px(y - 10.)),
                        gpui::size(px(20.), px(20.)),
                    );
                    window.paint_quad(
                        gpui::fill(dot, accent.opacity(0.32))
                            .corner_radii(px(10.))
                            .border_widths(px(2.))
                            .border_color(accent),
                    );
                }
            },
        )
        .absolute()
        .inset_0();

        let pid_down = phone.info.id.clone();
        let pid_up = phone.info.id.clone();
        let pid_scroll = phone.info.id.clone();
        let pid_key = phone.info.id.clone();
        let platform = phone.info.platform;
        let available = phone.info.available;

        // The phone's screen sits straight on the card, inset on each side,
        // with no well or border of its own: its rounded glass is the only
        // edge between the picture and the card.
        let screen = div()
            .id("phone-screen")
            .track_focus(&self.phone_focus)
            .role(Role::Image)
            .aria_label(t("Phone screen", "手机画面"))
            .relative()
            .size_full()
            .overflow_hidden()
            .when(!has_frame, |d| d.child(well))
            .child(picture)
            .when(has_frame, |d| d.child(overlay))
            .child(measure("phone-screen"))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |viewer, ev: &MouseDownEvent, window, cx| {
                    if !available {
                        return;
                    }
                    window.focus(&viewer.phone_focus, cx);
                    let pos = (f32::from(ev.position.x), f32::from(ev.position.y));
                    if is_direct {
                        viewer.phone_press = None;
                        if let Some((rx, ry, rw, rh)) = viewer.phone_rect.get()
                            && let Some((px_x, px_y)) = map_viewer_point(
                                (pos.0 as f64, pos.1 as f64),
                                [rx as f64, ry as f64, rw as f64, rh as f64],
                                screen_size,
                            )
                        {
                            let click_count = (ev.click_count as i64).max(1);
                            for action in viewer.phone_pointer.down(
                                pid_down.clone(),
                                (px_x, px_y),
                                click_count,
                            ) {
                                send_pointer_action(&viewer.shell, action, cx);
                            }
                        }
                    } else {
                        if let Some(action) = viewer.phone_pointer.cancel() {
                            send_pointer_action(&viewer.shell, action, cx);
                        }
                        viewer.phone_press = Some((pid_down.clone(), Instant::now(), pos));
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |viewer, ev: &MouseMoveEvent, _, cx| {
                if !available {
                    return;
                }
                if viewer.phone_press.is_some() && !ev.dragging() {
                    viewer.phone_press = None;
                }
                if viewer.phone_pointer.target().is_none() {
                    return;
                }
                let point = viewer.phone_rect.get().and_then(|r| {
                    let (rect, clamped) = clamp_to_rect(ev.position, r);
                    map_viewer_point(clamped, rect, screen_size)
                });
                if let Some(action) = viewer.phone_pointer.move_to(ev.dragging(), point) {
                    send_pointer_action(&viewer.shell, action, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener({
                    let pid_up = pid_up.clone();
                    move |viewer, ev: &MouseUpEvent, _, cx| {
                        viewer.phone_release(&pid_up, platform, screen_size, ev, cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(move |viewer, ev: &MouseUpEvent, _, cx| {
                    viewer.phone_release(&pid_up, platform, screen_size, ev, cx);
                }),
            )
            .on_scroll_wheel(cx.listener(move |viewer, ev: &ScrollWheelEvent, _, cx| {
                if !available {
                    return;
                }
                if is_direct {
                    let (dx, dy) = match ev.delta {
                        ScrollDelta::Lines(p) => (p.x as f64 * 28.0, p.y as f64 * 28.0),
                        ScrollDelta::Pixels(p) => (f32::from(p.x) as f64, f32::from(p.y) as f64),
                    };
                    let phase = map_scroll_phase(ev.touch_phase);
                    if (phase == ScrollPhase::Changed || platform == PhonePlatform::Android)
                        && dx.abs() < 0.25
                        && dy.abs() < 0.25
                    {
                        return;
                    }
                    let (px_x, px_y) = viewer
                        .phone_rect
                        .get()
                        .and_then(|r| {
                            let (rect, clamped) = clamp_to_rect(ev.position, r);
                            map_viewer_point(clamped, rect, screen_size)
                        })
                        .unwrap_or((screen_size.0 as f64 * 0.5, screen_size.1 as f64 * 0.5));
                    let pid = pid_scroll.clone();
                    tell(&viewer.shell, cx, move |shell, cx| {
                        shell.phone_direct_input(
                            pid,
                            DirectInput::Scroll {
                                x: px_x,
                                y: px_y,
                                dx,
                                dy,
                                phase,
                            },
                            cx,
                        );
                    });
                    return;
                }
                if platform == PhonePlatform::IosUsb {
                    let (dx, dy) = match ev.delta {
                        ScrollDelta::Lines(p) => (p.x as f64 * 2.0, p.y as f64 * 2.0),
                        ScrollDelta::Pixels(p) => {
                            (f32::from(p.x) as f64 / 18.0, f32::from(p.y) as f64 / 18.0)
                        }
                    };
                    let phase = map_scroll_phase(ev.touch_phase);
                    if !should_forward_ios_usb_scroll(phase, dx, dy) {
                        return;
                    }
                    let (px_x, px_y) = viewer
                        .phone_rect
                        .get()
                        .and_then(|r| {
                            let (rect, clamped) = clamp_to_rect(ev.position, r);
                            map_viewer_point(clamped, rect, screen_size)
                        })
                        .unwrap_or((screen_size.0 as f64 * 0.5, screen_size.1 as f64 * 0.5));
                    let pid = pid_scroll.clone();
                    tell(&viewer.shell, cx, move |shell, cx| {
                        shell.phone_direct_input(
                            pid,
                            DirectInput::Scroll {
                                x: px_x,
                                y: px_y,
                                dx,
                                dy,
                                phase,
                            },
                            cx,
                        );
                    });
                    return;
                }
                // Non-direct Android fallback (before scrcpy connects): throttle
                // wheel events so trackpad inertia fires clean discrete swipes.
                let now = Instant::now();
                if viewer
                    .phone_last_scroll
                    .is_some_and(|t| now.duration_since(t) < std::time::Duration::from_millis(220))
                {
                    return;
                }
                let (dx, dy) = match ev.delta {
                    ScrollDelta::Lines(p) => (p.x, p.y),
                    ScrollDelta::Pixels(p) => (f32::from(p.x) / 24.0, f32::from(p.y) / 24.0),
                };
                if dx.abs() < 0.35 && dy.abs() < 0.35 {
                    return;
                }
                viewer.phone_last_scroll = Some(now);
                let dir = if dy.abs() >= dx.abs() {
                    if dy < 0.0 {
                        ScrollDirection::Down
                    } else {
                        ScrollDirection::Up
                    }
                } else if dx < 0.0 {
                    ScrollDirection::Right
                } else {
                    ScrollDirection::Left
                };
                let pid = pid_scroll.clone();
                tell(&viewer.shell, cx, move |shell, cx| {
                    shell.phone_scroll(pid, dir, cx);
                });
            }))
            .on_key_down(cx.listener(move |viewer, ev: &KeyDownEvent, _, cx| {
                if !available {
                    return;
                }
                let ks = &ev.keystroke;
                let pid = pid_key.clone();
                if ks.modifiers.platform && !ks.modifiers.control {
                    match ks.key.as_str() {
                        "1" => {
                            tell(&viewer.shell, cx, move |shell, cx| {
                                shell.phone_key(pid, PhoneKey::Home, cx);
                            });
                        }
                        "2" => {
                            tell(&viewer.shell, cx, move |shell, cx| {
                                shell.phone_key(pid, PhoneKey::Recents, cx);
                            });
                        }
                        "3" => {
                            tell(&viewer.shell, cx, move |shell, cx| {
                                shell.phone_key(pid, PhoneKey::Menu, cx);
                            });
                        }
                        "v" => {
                            if let Some(text) = cx
                                .read_from_clipboard()
                                .and_then(|item| item.text())
                                .filter(|s| !s.is_empty())
                            {
                                tell(&viewer.shell, cx, move |shell, cx| {
                                    shell.phone_type(pid, text, cx);
                                });
                            }
                        }
                        _ => {}
                    }
                    return;
                }
                if ks.modifiers.control {
                    return;
                }
                let special = match ks.key.as_str() {
                    "enter" => Some(PhoneKey::Enter),
                    "backspace" => Some(PhoneKey::Backspace),
                    "tab" => Some(PhoneKey::Tab),
                    "escape" => Some(PhoneKey::Escape),
                    "up" => Some(PhoneKey::Up),
                    "down" => Some(PhoneKey::Down),
                    "left" => Some(PhoneKey::Left),
                    "right" => Some(PhoneKey::Right),
                    _ => None,
                };
                if let Some(key) = special {
                    tell(&viewer.shell, cx, move |shell, cx| {
                        shell.phone_key(pid, key, cx);
                    });
                } else if let Some(text) = ks.key_char.clone().filter(|s| !s.is_empty()) {
                    tell(&viewer.shell, cx, move |shell, cx| {
                        shell.phone_type(pid, text, cx);
                    });
                }
            }));

        // The phone's hardware keys, per platform.
        let dock_keys: Vec<(&'static str, &'static str, &'static str, PhoneKey)> =
            match phone.info.platform {
                PhonePlatform::IphoneMirroring => vec![
                    (
                        "phone-home",
                        t("Home", "主屏"),
                        t("Home Screen (⌘1)", "返回主屏幕 (⌘1)"),
                        PhoneKey::Home,
                    ),
                    (
                        "phone-recents",
                        t("Switcher", "多任务"),
                        t("App Switcher (⌘2)", "应用切换器 (⌘2)"),
                        PhoneKey::Recents,
                    ),
                    (
                        "phone-menu",
                        t("Spotlight", "搜索"),
                        t("Spotlight Search (⌘3)", "聚焦搜索 (⌘3)"),
                        PhoneKey::Menu,
                    ),
                ],
                PhonePlatform::Android => vec![
                    (
                        "phone-back",
                        t("Back", "返回"),
                        t("Android Back", "返回上一级"),
                        PhoneKey::Back,
                    ),
                    (
                        "phone-home",
                        t("Home", "主屏"),
                        t("Home Screen (⌘1)", "返回主屏幕 (⌘1)"),
                        PhoneKey::Home,
                    ),
                    (
                        "phone-recents",
                        t("Recents", "多任务"),
                        t("Recent Apps (⌘2)", "最近应用 (⌘2)"),
                        PhoneKey::Recents,
                    ),
                ],
                // Lock is the side key on the right, as on the phone.
                PhonePlatform::IosUsb | PhonePlatform::IosSimulator => vec![(
                    "phone-home",
                    t("Home", "主屏"),
                    t("Home Screen (⌘1)", "返回主屏幕 (⌘1)"),
                    PhoneKey::Home,
                )],
            };

        // One capsule, segmented, as wide as the screen above it and
        // concentric with the card's bottom corners. On a landscape phone it
        // stops growing and centers.
        let count = dock_keys.len();
        let mut dock_bar = div()
            .flex_1()
            .max_w(px(420.))
            .h(px(PHONE_CONTROL))
            .flex()
            .items_center()
            .rounded_full()
            .bg(theme.control);
        for (index, (elem_id, title, tip, key)) in dock_keys.into_iter().enumerate() {
            let pid = phone.info.id.clone();
            let shell = self.shell.clone();
            if index > 0 {
                dock_bar = dock_bar.child(
                    div()
                        .flex_none()
                        .w(px(1.))
                        .h(px(14.))
                        .bg(theme.secondary.opacity(0.25)),
                );
            }
            dock_bar = dock_bar.child(
                div()
                    .id(elem_id)
                    .role(Role::Button)
                    .aria_label(title)
                    .tooltip(move |_, cx| super::shell::hint(tip, cx))
                    .tooltip_show_delay(super::shell::HINT_DELAY)
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .px(px(8.))
                    // GPUI clips to rectangles, so the end segments round
                    // their outer side for the hover to match the capsule.
                    .when(index == 0, |d| d.rounded_l_full())
                    .when(index + 1 == count, |d| d.rounded_r_full())
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(theme.label)
                    .hover(|s| s.bg(theme.control_hover))
                    .active(|s| s.opacity(0.7))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| {
                        let pid = pid.clone();
                        tell(&shell, cx, move |shell, cx| shell.phone_key(pid, key, cx));
                    })
                    .child(div().min_w_0().truncate().child(title))
                    .child(measure(elem_id)),
            );
        }

        let dock = div()
            .flex_none()
            .h(px(PHONE_DOCK))
            .px(px(PHONE_INSET))
            .flex()
            .items_center()
            .justify_center()
            .child(dock_bar);

        let stream_notice = self.active_phone_stream_notice(cx);
        let card = div()
            .id("viewer-phone")
            .role(Role::Group)
            .aria_label(SharedString::from(label))
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .flex_col()
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(PHONE_RADIUS))
            // The one shadow: the window has none (`native::own_shadow`).
            .shadow(theme::panel_shadow())
            .overflow_hidden()
            .child(measure("viewer-phone"))
            .child(header_row)
            .when(!steps.is_empty(), |d| d.child(steps_view(&steps, theme)))
            .when_some(stream_notice, |d, notice| {
                d.child(phone_stream_notice_banner(
                    phone.info.id.clone(),
                    notice,
                    theme,
                    &self.shell,
                    cx,
                ))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .px(px(PHONE_INSET))
                    .child(screen),
            )
            .child(dock);

        // The side keys the phone can press, beside the screen's upper
        // half: on the left the mute switch and the two volume keys, on the
        // right the power key. A phone on its side shows none, and with
        // none the card has no gutter beside it.
        let portrait = screen_size.1 >= screen_size.0;
        let keys = if portrait {
            PhoneKey::side_keys(phone.info.platform)
        } else {
            Vec::new()
        };
        let rail = |right: bool| {
            div()
                .absolute()
                .top(px(PHONE_HEADER + 1.))
                .bottom(px(PHONE_DOCK + 1.))
                .w(px(PHONE_KEY_GUTTER + PHONE_KEY_REACH))
                .map(|d| if right { d.right_0() } else { d.left_0() })
        };
        let span = |key| match key {
            PhoneKey::Mute => (0.17, 0.045),
            PhoneKey::VolumeUp => (0.255, 0.085),
            PhoneKey::VolumeDown => (0.37, 0.085),
            _ => (0.27, 0.13),
        };
        let mut rails = [rail(false), rail(true)];
        for &(key, right) in &keys {
            let rail = &mut rails[usize::from(right)];
            *rail = std::mem::replace(rail, div()).child(side_key(
                key,
                span(key),
                right,
                phone.info.available,
                phone.info.id.clone(),
                self.shell.clone(),
                theme,
            ));
        }
        let [left, right] = rails;
        let (has_left, has_right) = (keys.iter().any(|(_, r)| !r), keys.iter().any(|(_, r)| *r));

        theme::in_margin(
            div()
                .size_full()
                .relative()
                .flex()
                .when(!keys.is_empty(), |d| d.px(px(PHONE_KEY_GUTTER)))
                .child(card)
                .when(has_left, |d| d.child(left))
                .when(has_right, |d| d.child(right)),
        )
        .into_any_element()
    }

    fn sheet_view(
        &self,
        sheet: &Sheet,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let closes_window = sheet.items.iter().any(|i| i.fate == Fate::Close);
        let confirm_color = if closes_window || sheet.live {
            theme.red
        } else {
            theme.accent
        };
        let mut lines = vec![
            div()
                .text_size(px(15.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(theme.label)
                .child(tf!("Close “{}”?", "关闭“{}”？", sheet.label))
                .into_any_element(),
        ];
        if sheet.live {
            lines.push(note(
                tf!(
                    "{} is still using this display and can’t go on once it closes.",
                    "{} 仍在使用这块显示器，关闭后它将无法继续操作。",
                    sheet.agent
                ),
                theme.orange,
            ));
        }
        let explain = if sheet.items.is_empty() {
            t(
                "There are no windows on this display.",
                "此显示器上没有窗口。",
            )
        } else {
            t("Choose where these windows go.", "选择这些窗口的去向。")
        };
        lines.push(note(explain.into(), theme.secondary));

        let rows: Vec<_> = sheet
            .items
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let fate = if item.locked {
                    // The user's own window always comes back.
                    div()
                        .text_size(px(12.))
                        .text_color(theme.secondary)
                        .child(t("Goes back where it was", "放回原位置"))
                        .into_any_element()
                } else {
                    segmented(index, item.fate, item.name(), theme, cx).into_any_element()
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(gpui::FontWeight::MEDIUM)
                                    .text_color(theme.label)
                                    .truncate()
                                    .child(item.name()),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.secondary)
                                    .child(item.reason.clone()),
                            ),
                    )
                    .child(div().flex_none().child(fate))
            })
            .collect();

        let cancel_shell = self.shell.clone();
        let confirm = cx.listener(|viewer: &mut Viewer, _, _, cx| viewer.answer(true, cx));
        let cancel = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            tell(&cancel_shell, cx, |shell, cx| {
                shell.answer_dismiss(None, cx)
            });
        };
        div()
            .id("sheet")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|viewer: &mut Viewer, e: &KeyDownEvent, _, cx| {
                // Return alone could close windows by accident; ⌘Return confirms.
                match e.keystroke.key.as_str() {
                    "escape" => viewer.answer(false, cx),
                    "enter" if e.keystroke.modifiers.platform => viewer.answer(true, cx),
                    _ => {}
                }
            }))
            .absolute()
            .top_0()
            .bottom(px(INSET))
            .left(px(INSET))
            .right(px(INSET))
            .rounded(px(SCREEN_RADIUS))
            .bg(theme.scrim)
            .flex()
            .items_center()
            .justify_center()
            // Clicks and scrolls stay here instead of reaching the display.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .w(px(420.))
                    .max_h_full()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(20.))
                    .pt(px(18.))
                    .pb(px(16.))
                    .rounded(px(16.))
                    .bg(theme.sheet)
                    .border_1()
                    .border_color(theme.card_border)
                    .children(lines)
                    .when(!rows.is_empty(), |d| {
                        d.child(
                            div()
                                .id("rows")
                                .mt(px(8.))
                                .max_h(px(300.))
                                .overflow_y_scroll()
                                .flex()
                                .flex_col()
                                .gap(px(10.))
                                .children(rows),
                        )
                    })
                    .child(
                        div()
                            .mt(px(12.))
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .child(
                                sheet_button("cancel", t("Cancel", "取消"), "esc", None, theme)
                                    .on_click(cancel),
                            )
                            .child(
                                sheet_button(
                                    "confirm",
                                    t("Close Display", "关闭显示器"),
                                    "⌘↩",
                                    Some(confirm_color),
                                    theme,
                                )
                                .on_click(confirm),
                            ),
                    ),
            )
    }

    /// Answer the open sheet: the adjusted plan, or a cancel.
    pub fn answer(&mut self, confirmed: bool, cx: &mut Context<Self>) {
        let Some(sheet) = self.sheet.as_ref() else {
            return;
        };
        let items = confirmed.then(|| sheet.items.clone());
        tell(&self.shell, cx, move |shell, cx| {
            shell.answer_dismiss(items, cx)
        });
    }
}

/// Concise bilingual explanation for a degraded USB iPhone capture stream.
pub fn phone_stream_notice_text(notice: &PhoneStreamNotice) -> String {
    match notice {
        PhoneStreamNotice::CameraPermissionDenied => t(
            "Running in slower MJPEG mode. Allow Camera in System Settings -> Privacy & Security -> Camera for 60 FPS.",
            "当前为低帧率 MJPEG 模式。请在“系统设置 -> 隐私与安全性 -> 相机”中允许访问以启用 60 FPS。",
        )
        .to_string(),
        PhoneStreamNotice::CameraPermissionRestricted => t(
            "Running in slower MJPEG mode: Camera access is restricted in System Settings -> Privacy & Security -> Camera.",
            "当前为低帧率 MJPEG 模式：“系统设置 -> 隐私与安全性 -> 相机”访问受限。",
        )
        .to_string(),
        PhoneStreamNotice::CameraPermissionPending => t(
            "Running in slower MJPEG mode. Allow Camera permission to enable 60 FPS USB capture.",
            "当前为低帧率 MJPEG 模式，允许相机权限后即可启用 60 FPS USB 捕获。",
        )
        .to_string(),
        PhoneStreamNotice::CmioInUseByOtherApp => t(
            "Running in slower MJPEG mode: another app is using this iPhone’s USB video capture.",
            "当前为低帧率 MJPEG 模式：其他 app 正在占用这台 iPhone 的 USB 视频捕获。",
        )
        .to_string(),
        PhoneStreamNotice::CmioAmbiguousDevice => t(
            "Running in slower MJPEG mode: multiple USB iPhones share the same name in CoreMediaIO.",
            "当前为低帧率 MJPEG 模式：多台 USB iPhone 名称相同，CoreMediaIO 无法区分。",
        )
        .to_string(),
        PhoneStreamNotice::CmioNoFramesTimeout => t(
            "Running in slower MJPEG mode: 60 FPS USB capture got no frames (iPhone may be locked or idle).",
            "当前为低帧率 MJPEG 模式：60 FPS USB 捕获未收到画面（iPhone 可能已锁屏或息屏）。",
        )
        .to_string(),
        PhoneStreamNotice::CmioUnavailable(reason) => tf!(
            "Running in slower MJPEG mode: 60 FPS USB capture unavailable ({reason}).",
            "当前为低帧率 MJPEG 模式：60 FPS USB 捕获不可用（{reason}）。"
        ),
        PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: true,
        } => tf!(
            "Live stream unavailable ({detail}). Allow Camera in System Settings -> Privacy & Security -> Camera for 60 FPS USB capture.",
            "实时画面不可用（{detail}）。请在“系统设置 -> 隐私与安全性 -> 相机”中允许访问以启用 60 FPS USB 捕获。"
        ),
        PhoneStreamNotice::StreamUnavailable {
            detail,
            needs_camera: false,
        } => tf!(
            "Live stream unavailable: WDA MJPEG failed ({detail}).",
            "实时画面不可用：WDA MJPEG 连接失败（{detail}）。"
        ),
    }
}

/// Non-blocking inline banner between the phone Viewer header and screen
/// whenever a local USB iPhone cannot use 60 FPS CoreMediaIO capture.
fn phone_stream_notice_banner(
    phone_id: PhoneId,
    notice: PhoneStreamNotice,
    theme: &Theme,
    shell: &WeakEntity<Shell>,
    cx: &mut Context<Viewer>,
) -> impl IntoElement {
    let text = phone_stream_notice_text(&notice);
    let is_camera = notice.is_camera_permission();
    let action_label = if is_camera {
        t("Open Camera Settings", "打开相机设置")
    } else {
        t("Retry 60 FPS", "重试 60 FPS")
    };
    let action_shell = shell.clone();
    let action_pid = phone_id.clone();
    let dismiss_pid = phone_id;
    let dismiss_notice = notice;

    div()
        .id("phone-stream-notice")
        .relative()
        .flex_none()
        .mx(px(PHONE_INSET))
        .mb(px(6.))
        .px(px(10.))
        .py(px(7.))
        .rounded(px(10.))
        .bg(theme.orange.opacity(0.11))
        .border_1()
        .border_color(theme.orange.opacity(0.28))
        .flex()
        .items_start()
        .gap(px(7.))
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            svg()
                .path("icons/alert.svg")
                .flex_none()
                .mt(px(1.))
                .size(px(13.))
                .text_color(theme.orange),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .gap(px(5.))
                .child(
                    div()
                        .text_size(px(11.))
                        .line_height(px(14.5))
                        .text_color(theme.label)
                        .child(text),
                )
                .child(
                    div().flex().items_center().gap(px(6.)).child(
                        div()
                            .id("phone-stream-notice-action")
                            .relative()
                            .role(Role::Button)
                            .aria_label(action_label)
                            .h(px(22.))
                            .px(px(9.))
                            .rounded(px(6.))
                            .bg(theme.orange.opacity(0.18))
                            .hover(|s| s.bg(theme.orange.opacity(0.28)))
                            .active(|s| s.opacity(0.75))
                            .flex()
                            .items_center()
                            .text_size(px(11.))
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .text_color(theme.label)
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(move |_, _, cx| {
                                cx.stop_propagation();
                                if is_camera {
                                    tell(&action_shell, cx, |shell, cx| {
                                        shell.open_camera_settings(cx)
                                    });
                                } else {
                                    let pid = action_pid.clone();
                                    tell(&action_shell, cx, move |shell, cx| {
                                        shell.reconnect_phone(pid, cx)
                                    });
                                }
                            })
                            .child(action_label)
                            .child(measure("phone-stream-notice-action")),
                    ),
                ),
        )
        .child(
            div()
                .id("phone-stream-notice-dismiss")
                .relative()
                .role(Role::Button)
                .aria_label(t("Dismiss", "关闭提示"))
                .tooltip(|_, cx| super::shell::hint(t("Dismiss", "关闭提示"), cx))
                .tooltip_show_delay(super::shell::HINT_DELAY)
                .flex_none()
                .size(px(20.))
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .hover(|s| s.bg(theme.control_hover))
                .active(|s| s.opacity(0.7))
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |viewer, _, _, cx| {
                    cx.stop_propagation();
                    viewer.phone_stream_notice_preview = None;
                    viewer.phone_stream_notice_dismissed =
                        Some((dismiss_pid.clone(), dismiss_notice.clone()));
                    cx.notify();
                }))
                .child(
                    svg()
                        .path("icons/close.svg")
                        .size(px(10.))
                        .text_color(theme.secondary),
                )
                .child(measure("phone-stream-notice-dismiss")),
        )
        .child(measure("phone-stream-notice"))
}

/// Over the picture while Screen Recording is off.
fn denied_notice(shell: WeakEntity<Shell>, theme: &Theme) -> impl IntoElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .bg(theme.scrim)
        .child(
            div()
                .text_size(px(15.))
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(gpui::white())
                .child(t(
                    "Screen & System Audio Recording is off",
                    "录屏与系统录音权限已关闭",
                )),
        )
        .child(
            div()
                .text_size(px(12.))
                .text_color(gpui::white().opacity(0.8))
                .child(t(
                    "The picture stopped updating, and the agent can’t take screenshots.",
                    "画面已停止更新，agent 也无法截图。",
                )),
        )
        .child(div().mt(px(6.)).child(button(
            "denied-fix",
            t("Fix Permissions…", "修复权限…").into(),
            None,
            Some(theme.accent),
            theme,
            move |cx| tell(&shell, cx, |shell, cx| shell.open_setup(cx)),
        )))
}

/// Along the picture's top while Accessibility is off: the picture still
/// updates, but no click or key reaches the apps, the agent's or the
/// user's through the Viewer.
fn ax_notice(shell: WeakEntity<Shell>, theme: &Theme) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .flex()
        .items_center()
        .gap(px(10.))
        .px(px(12.))
        .py(px(8.))
        .bg(theme.scrim)
        .child(
            svg()
                .path("icons/alert.svg")
                .flex_none()
                .size(px(15.))
                .text_color(theme.orange),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(px(12.5))
                .text_color(gpui::white())
                .child(t(
                    "Accessibility is off. Clicks and typing don’t reach the apps.",
                    "辅助功能权限已关闭，点击和输入无法送达 app。",
                )),
        )
        .child(button(
            "ax-fix",
            t("Fix Permissions…", "修复权限…").into(),
            None,
            Some(theme.accent),
            theme,
            move |cx| tell(&shell, cx, |shell, cx| shell.open_setup(cx)),
        ))
}

fn note(text: String, color: Hsla) -> gpui::AnyElement {
    div()
        .text_size(px(12.))
        .text_color(color)
        .child(text)
        .into_any_element()
}

fn sheet_button(
    id: &'static str,
    title: &'static str,
    shortcut: &'static str,
    color: Option<Hsla>,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    let (bg, hover, fg) = match color {
        Some(c) => (c.opacity(0.88), c, gpui::white()),
        None => (theme.control, theme.control_hover, theme.label),
    };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(title)
        .h(px(28.))
        .px(px(14.))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .hover(move |s| s.bg(hover))
        .active(|s| s.opacity(0.7))
        .text_size(px(12.))
        .font_weight(gpui::FontWeight::SEMIBOLD)
        .text_color(fg)
        .gap(px(6.))
        .child(title)
        .child(div().text_size(px(10.5)).opacity(0.6).child(shortcut))
}

/// 取回 | 关闭窗口 for one window.
/// A radio group for VoiceOver, named for its window, so each choice
/// reads as "“Report.pdf”: Take Back" and says whether it is set.
fn segmented(
    index: usize,
    fate: Fate,
    window: String,
    theme: &Theme,
    cx: &mut Context<Viewer>,
) -> impl IntoElement {
    let name = window.clone();
    let segment = move |label: &'static str, value: Fate, cx: &mut Context<Viewer>| {
        let selected = fate == value;
        div()
            .id(gpui::ElementId::Name(
                format!("fate-{index}-{label}").into(),
            ))
            .role(Role::RadioButton)
            .aria_label(tf!("“{name}”: {label}", "“{name}”：{label}"))
            .aria_toggled(if selected {
                gpui::Toggled::True
            } else {
                gpui::Toggled::False
            })
            .px(px(9.))
            .h(px(22.))
            .flex()
            .items_center()
            .rounded(px(6.))
            .text_size(px(11.5))
            .text_color(if selected {
                theme.label
            } else {
                theme.secondary
            })
            .when(selected, |d| {
                d.bg(theme.segment)
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .shadow(vec![gpui::BoxShadow {
                        color: gpui::black().opacity(0.12),
                        offset: point(px(0.), px(1.)),
                        blur_radius: px(2.),
                        spread_radius: px(0.),
                        inset: false,
                    }])
            })
            .when(!selected, |d| d.hover(|s| s.bg(theme.control_hover)))
            .on_click(cx.listener(move |viewer: &mut Viewer, _, _, cx| {
                if let Some(item) = viewer.sheet.as_mut().and_then(|s| s.items.get_mut(index)) {
                    item.fate = value;
                    cx.notify();
                }
            }))
            .child(label)
    };
    div()
        .id(gpui::ElementId::Name(format!("fate-{index}").into()))
        .role(Role::RadioGroup)
        .aria_label(SharedString::from(window))
        .flex()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(8.))
        .bg(theme.control)
        .child(segment(t("Take Back", "取回"), Fate::GiveBack, cx))
        .child(segment(t("Close Window", "关闭窗口"), Fate::Close, cx))
}

/// The display's front app menu bar, laid over the image's menu bar strip
/// at the strip's own size. Clicks on it reach the shell through the native
/// input monitor, which looks titles up with `title_at`.
/// The strip where macOS draws the user's menu bar, left out of the
/// picture. With an agent app in front it holds that app's menus; without,
/// it stays clear and turns red under the pointer, since nothing there can
/// be clicked. A click that reaches no menu flashes it red.
fn menu_strip(
    bar: Option<crate::mac::menubar::Bar>,
    (left, top, width): (f32, f32, f32),
    id: DisplayId,
    size: (f64, f64),
    refused: u64,
    theme: &Theme,
) -> impl IntoElement {
    let empty = bar.is_none();
    let scale = width / size.0 as f32;
    let height = crate::mac::menubar_height(id) as f32 * scale;
    let font = (13.0 * scale).max(8.0);
    TITLES.with(|t| t.borrow_mut().clear());
    let title = |index: usize, text: String, bold: bool| {
        div()
            .relative()
            .h_full()
            .flex()
            .items_center()
            .px(px(7.0 * scale))
            .rounded(px(4.0 * scale))
            .cursor(gpui::CursorStyle::Arrow)
            .hover(|s| s.bg(theme.control_hover))
            .when(bold, |d| d.font_weight(gpui::FontWeight::BOLD))
            .child(text)
            .child(
                canvas(
                    move |b, _, _| {
                        let rect = [b.origin.x, b.origin.y, b.size.width, b.size.height]
                            .map(|v| f32::from(v) as f64);
                        TITLES.with(|t| {
                            let mut t = t.borrow_mut();
                            if t.len() <= index {
                                t.resize(index + 1, [0.0; 4]);
                            }
                            t[index] = rect;
                        });
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
    };
    div()
        // Full width: in the first frame of a resize the image position is
        // the last paint's, and a strip only as wide as that would let the
        // user's menu bar show at the edge.
        .absolute()
        .left_0()
        .top(px(top))
        .w_full()
        .h(px(height))
        .flex()
        .items_center()
        .pl(px(left + 6.0 * scale))
        .pr(px(6.0 * scale))
        .group("menu-strip")
        .cursor(gpui::CursorStyle::OperationNotAllowed)
        .when(!empty, |d| d.bg(theme.menu_strip))
        .when(empty, |d| d.hover(|s| s.bg(theme.red.opacity(0.75))))
        .text_size(px(font))
        .text_color(theme.label)
        .overflow_hidden()
        // The first menu is the app's own, named in bold as on a Mac.
        .children(
            bar.map(|b| b.titles)
                .unwrap_or_default()
                .into_iter()
                .enumerate()
                .map(|(i, t)| title(i, t, i == 0)),
        )
        .when(empty, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(font.max(11.)))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .text_color(gpui::white())
                    .opacity(0.)
                    .group_hover("menu-strip", |s| s.opacity(1.))
                    .child(t(
                        "No menus here: no app is open on this display yet",
                        "此处无可用菜单：此显示器上尚无 app",
                    )),
            )
        })
        .when(refused > 0, |d| {
            d.child(
                div()
                    .absolute()
                    .inset_0()
                    .bg(theme.red.opacity(0.9))
                    .with_animation(
                        gpui::ElementId::NamedInteger("menu-refused".into(), refused),
                        Animation::new(std::time::Duration::from_millis(600)),
                        |flash, t| flash.opacity(1. - t),
                    ),
            )
        })
}

/// Aspect size for `content_rect` and screen pixel size for input mapping,
/// oriented to match the live `frame` when the phone rotates (e.g. a
/// landscape stream while `wm size` still reports the natural portrait size).
fn oriented_phone_sizes(
    frame_dims: Option<(u32, u32)>,
    logical: (f64, f64),
    screen: (u32, u32),
) -> ((f64, f64), (u32, u32)) {
    match frame_dims {
        Some((fw, fh)) if fw > 0 && fh > 0 => {
            let (mut sw, mut sh) = screen;
            if (sw > sh) != (fw > fh) && sw != sh && fw != fh {
                std::mem::swap(&mut sw, &mut sh);
            }
            ((fw as f64, fh as f64), (sw, sh))
        }
        _ => (logical, screen),
    }
}

/// Send one pointer step to the phone it names.
fn send_pointer_action(shell: &WeakEntity<Shell>, action: PointerAction<PhoneId>, cx: &mut App) {
    let (id, input) = match action {
        PointerAction::Down {
            target,
            point,
            click_count,
        } => (
            target,
            DirectInput::PointerDown {
                x: point.0,
                y: point.1,
                click_count,
            },
        ),
        PointerAction::Drag { target, point } => (
            target,
            DirectInput::PointerDrag {
                x: point.0,
                y: point.1,
            },
        ),
        PointerAction::Up {
            target,
            point,
            click_count,
        } => (
            target,
            DirectInput::PointerUp {
                x: point.0,
                y: point.1,
                click_count,
            },
        ),
    };
    tell(shell, cx, move |shell, cx| {
        shell.phone_direct_input(id, input, cx);
    });
}

/// Map GPUI's trackpad/wheel `TouchPhase` to `ScrollPhase` so downstream
/// scroll workers can detect gesture start/end and filter post-`Ended` inertia.
fn map_scroll_phase(phase: TouchPhase) -> ScrollPhase {
    match phase {
        TouchPhase::Started => ScrollPhase::Began,
        TouchPhase::Moved => ScrollPhase::Changed,
        TouchPhase::Ended | TouchPhase::Cancelled => ScrollPhase::Ended,
    }
}

/// Forward `Began` / `Ended` phase markers for USB iPhones even with zero
/// delta so the scroll worker tracks gesture boundaries, while filtering
/// sub-threshold `Changed` micro-jitter.
fn should_forward_ios_usb_scroll(phase: ScrollPhase, dx: f64, dy: f64) -> bool {
    phase != ScrollPhase::Changed || dx.abs() >= 0.15 || dy.abs() >= 0.15
}

/// Promote `rect` to `f64` before clamping `p`, so a right/bottom edge release
/// never rounds outward past `rx + rw` or `ry + rh` in `f64` and fails
/// `map_viewer_point`.
fn clamp_to_rect(
    p: gpui::Point<Pixels>,
    (rx, ry, rw, rh): (f32, f32, f32, f32),
) -> ([f64; 4], (f64, f64)) {
    let (rx, ry, rw, rh) = (rx as f64, ry as f64, rw as f64, rh as f64);
    (
        [rx, ry, rw, rh],
        (
            (f32::from(p.x) as f64).clamp(rx, rx + rw),
            (f32::from(p.y) as f64).clamp(ry, ry + rh),
        ),
    )
}

impl Viewer {
    /// Take a pending direct-touch lift and drop any half-made gesture, so the
    /// shell can enqueue the `PointerUp` synchronously before stopping streams.
    pub fn take_phone_touch_lift(&mut self) -> Option<(PhoneId, DirectInput)> {
        self.phone_press = None;
        self.phone_pointer.cancel().map(|action| match action {
            PointerAction::Up {
                target,
                point,
                click_count,
            } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count,
                },
            ),
            PointerAction::Down {
                target,
                point,
                click_count,
            } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count,
                },
            ),
            PointerAction::Drag { target, point } => (
                target,
                DirectInput::PointerUp {
                    x: point.0,
                    y: point.1,
                    click_count: 1,
                },
            ),
        })
    }

    /// Lift a touch held on a phone and drop a half-made gesture, because the
    /// Viewer is leaving that phone (switch, close, no longer available).
    pub fn release_phone_touch(&mut self, cx: &mut App) {
        self.phone_press = None;
        if let Some(action) = self.phone_pointer.cancel() {
            send_pointer_action(&self.shell, action, cx);
        }
    }

    /// The left button came up over the picture or outside it. Dispatches by
    /// the active press state rather than the current render's `is_direct`, so
    /// scrcpy starting or stopping mid-gesture never strands a press.
    fn phone_release(
        &mut self,
        pid: &PhoneId,
        platform: PhonePlatform,
        screen_size: (u32, u32),
        ev: &MouseUpEvent,
        cx: &mut App,
    ) {
        let click_count = (ev.click_count as i64).max(1);
        let Some((rx, ry, rw, rh)) = self.phone_rect.get() else {
            // No picture to map onto: still lift a held touch where it was.
            if let Some(action) = self.phone_pointer.up(None, click_count) {
                send_pointer_action(&self.shell, action, cx);
            }
            self.phone_press = None;
            return;
        };
        let (rect, clamped) = clamp_to_rect(ev.position, (rx, ry, rw, rh));
        if self.phone_pointer.target().is_some() {
            let point = map_viewer_point(clamped, rect, screen_size);
            if let Some(action) = self.phone_pointer.up(point, click_count) {
                send_pointer_action(&self.shell, action, cx);
            }
            self.phone_press = None;
            return;
        }
        let Some((press_pid, started, start_win)) = self.phone_press.take() else {
            return;
        };
        if &press_pid != pid {
            return;
        }
        let Some(start_px) =
            map_viewer_point((start_win.0 as f64, start_win.1 as f64), rect, screen_size)
        else {
            return;
        };
        let end_px = map_viewer_point(clamped, rect, screen_size).unwrap_or(start_px);
        let held_ms = started.elapsed().as_millis() as u64;
        let mut gesture = classify_gesture(start_px, end_px, held_ms, screen_size);
        if platform == PhonePlatform::IosUsb
            && let agent_screen_model::phone::ViewerGesture::Swipe { duration_ms, .. } =
                &mut gesture
        {
            *duration_ms = agent_screen_model::phone::viewer_wda_swipe_duration_ms(
                (*duration_ms).min(u32::MAX as u64) as u32,
            ) as u64;
        }
        let pid = pid.clone();
        tell(&self.shell, cx, move |shell, cx| {
            shell.phone_gesture(pid, gesture, cx);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn landscape_frame_maps_viewer_input_to_landscape_video_edges() {
        let natural = (1080, 2160);
        let video = (1080, 540);
        let (aspect, screen) = oriented_phone_sizes(Some(video), (1080., 2160.), natural);
        assert_eq!(aspect, (1080., 540.));
        assert_eq!(screen, (2160, 1080));

        // Portrait Viewer box showing a rotated landscape frame, letterboxed vertically.
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(300.), px(600.)));
        let fit = content_rect(bounds, aspect);
        assert_eq!(fit.size.width, px(300.));
        assert_eq!(fit.size.height, px(150.));
        assert_eq!(fit.origin.y, px(225.));

        let rect = [
            f32::from(fit.origin.x) as f64,
            f32::from(fit.origin.y) as f64,
            f32::from(fit.size.width) as f64,
            f32::from(fit.size.height) as f64,
        ];
        // Click near right-middle of the landscape picture (x=270 => 90%, y=300 => 50%).
        let mapped = map_viewer_point((270.0, 300.0), rect, screen).unwrap();
        let pos = agent_screen_model::scrcpy::to_video_position(mapped, natural, video);
        assert_eq!(pos.width, 1080);
        assert_eq!(pos.height, 540);
        assert!((pos.x - 972).abs() <= 1, "{pos:?}");
        assert!((pos.y - 270).abs() <= 1, "{pos:?}");
    }

    #[test]
    fn card_fits_the_screen() {
        // A 16:10 display on a laptop screen: 62% of the width.
        let (w, h) = Viewer::card_size((1440., 900.), (1728., 1080.));
        assert_eq!(w, 1071.);
        assert!(h <= 1080. * 0.86);
        // A portrait display is limited by the height instead.
        let (w, h) = Viewer::card_size((1000., 1500.), (1728., 1084.));
        assert_eq!(h, (1084. * 0.86f64).round());
        assert!(w < h);
        // The narrowest display still leaves the header room for its buttons.
        let (w, _) = Viewer::card_size((640., 1600.), (1728., 1084.));
        assert_eq!(w, MIN_WIDTH);
    }

    #[test]
    fn phone_card_hugs_portrait_aspect_without_letterboxing() {
        // The screen area: inside the side keys' gutters, if any, the 1-pt
        // border, the side insets, the header and the dock.
        let screen = |(w, h): (f64, f64), gutter: f64| {
            (
                w - gutter - 2. - PHONE_INSET as f64 * 2.,
                h - 2. - (PHONE_HEADER + PHONE_DOCK) as f64,
            )
        };
        for keys in [true, false] {
            let gutter = if keys {
                PHONE_KEY_GUTTER as f64 * 2.
            } else {
                0.
            };
            // A 428x930 portrait phone on a 1728x1080 laptop screen.
            let card = Viewer::phone_card_size((428., 930.), (1728., 1080.), keys);
            assert_eq!(card.1, 900.);
            assert!(
                (PHONE_MIN_WIDTH + gutter..=420.0 + gutter).contains(&card.0),
                "{card:?}"
            );
            // The card itself, between the gutters, keeps the header's room.
            assert!(card.0 - gutter >= PHONE_MIN_WIDTH);
            // The screen keeps the phone's aspect within rounding.
            let (sw, sh) = screen(card, gutter);
            assert!((sw / sh - 428. / 930.).abs() < 0.002, "{sw}x{sh}");
        }
        // A landscape phone, which shows no side keys, grows sideways,
        // still without letterboxing.
        let card = Viewer::phone_card_size((2556., 1179.), (1728., 1080.), false);
        assert!(card.0 > card.1);
        let (sw, sh) = screen(card, 0.);
        assert!((sw / sh - 2556. / 1179.).abs() < 0.01, "{sw}x{sh}");
    }

    #[test]
    fn content_is_centered_and_aspect_fit() {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)));
        let fit = content_rect(bounds, (1440., 900.));
        assert_eq!(fit.size.height, px(100.));
        assert_eq!(fit.size.width, px(160.));
        assert_eq!(fit.origin.x, px(20.));
    }

    #[test]
    fn right_and_bottom_edge_clamp_never_rounds_out_of_phone_rect() {
        // Choose f32 values where `(rx + rw) as f64 > (rx as f64) + (rw as f64)`.
        let rx: f32 = 10.1;
        let rw: f32 = 300.2;
        let ry: f32 = 10.1;
        let rh: f32 = 300.2;
        assert!((rx + rw) as f64 > (rx as f64) + (rw as f64));
        // The old f32 clamp failed `map_viewer_point` on the right/bottom edge.
        assert_eq!(
            map_viewer_point(
                ((rx + rw) as f64, (ry + rh) as f64),
                [rx as f64, ry as f64, rw as f64, rh as f64],
                (1080, 2400)
            ),
            None
        );
        let (rect, clamped) = clamp_to_rect(point(px(999.0), px(999.0)), (rx, ry, rw, rh));
        assert_eq!(
            map_viewer_point(clamped, rect, (1080, 2400)),
            Some((1079.0, 2399.0))
        );
    }

    #[test]
    fn phone_stream_notice_copy_explains_camera_permission_and_fallback_reason() {
        let denied = phone_stream_notice_text(&PhoneStreamNotice::CameraPermissionDenied);
        assert!(
            denied.contains("System Settings -> Privacy & Security -> Camera")
                || denied.contains("系统设置 -> 隐私与安全性 -> 相机"),
            "camera denied notice should direct user to Camera privacy settings: {denied}"
        );

        let fallback = phone_stream_notice_text(&PhoneStreamNotice::CmioUnavailable(
            "device disconnected".into(),
        ));
        assert!(
            fallback.contains("device disconnected"),
            "fallback notice must include concrete failure reason: {fallback}"
        );

        let unavailable_camera = phone_stream_notice_text(&PhoneStreamNotice::StreamUnavailable {
            detail: "port 9100 refused".into(),
            needs_camera: true,
        });
        assert!(
            unavailable_camera.contains("port 9100 refused")
                && (unavailable_camera.contains("System Settings -> Privacy & Security -> Camera")
                    || unavailable_camera.contains("系统设置 -> 隐私与安全性 -> 相机")),
            "stream unavailable notice with camera needed must include both reason and Camera settings: {unavailable_camera}"
        );

        let unavailable_mjpeg = phone_stream_notice_text(&PhoneStreamNotice::StreamUnavailable {
            detail: "port 9100 closed".into(),
            needs_camera: false,
        });
        assert!(
            unavailable_mjpeg.contains("port 9100 closed"),
            "stream unavailable notice must include concrete failure reason: {unavailable_mjpeg}"
        );
    }

    #[test]
    fn ios_usb_scroll_preserves_touch_phase_and_forwards_zero_delta_boundaries() {
        assert_eq!(map_scroll_phase(TouchPhase::Started), ScrollPhase::Began);
        assert_eq!(map_scroll_phase(TouchPhase::Moved), ScrollPhase::Changed);
        assert_eq!(map_scroll_phase(TouchPhase::Ended), ScrollPhase::Ended);
        assert_eq!(map_scroll_phase(TouchPhase::Cancelled), ScrollPhase::Ended);

        assert!(should_forward_ios_usb_scroll(ScrollPhase::Began, 0.0, 0.0));
        assert!(should_forward_ios_usb_scroll(ScrollPhase::Ended, 0.0, 0.0));
        assert!(!should_forward_ios_usb_scroll(
            ScrollPhase::Changed,
            0.05,
            -0.10
        ));
        assert!(should_forward_ios_usb_scroll(
            ScrollPhase::Changed,
            0.0,
            -0.25
        ));
    }
}
