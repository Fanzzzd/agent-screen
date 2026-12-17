//! The Viewer: the large panel that mirrors one Agent Display and forwards
//! the user's input to it.

mod collapse;
mod controls;
mod display;
mod ime;
mod layout;
mod notices;
mod phone_card;
mod setup_view;
mod sheet;

pub(crate) use controls::{WindowMenu, let_continue_button};
pub(crate) use notices::phone_stream_notice_text;

use crate::core::Core;
use crate::dismissal::Item;
use crate::mac::viewer_input;
use crate::model::DisplayId;
use crate::phone::setup::SetupPlan;
use crate::phone::stream::{PhoneFrame, PhoneStreamNotice, PhoneStreams};
use crate::ui::shell::Shell;
use crate::ui::stream::{NewFrame, Streams};
use crate::ui::theme;
use agent_screen_model::phone::{PhoneId, ViewerPointer};
use gpui::{
    App, Bounds, Context, Entity, FocusHandle, IntoElement, Pixels, SharedString, Styled,
    WeakEntity, Window, canvas,
};
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;
use std::time::Instant;

pub(crate) const HEADER: f32 = 52.;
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
pub(crate) const INSET: f32 = 8.;
pub(crate) const RADIUS: f32 = 22.;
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
pub(crate) const SHEET_OUT: std::time::Duration = std::time::Duration::from_millis(120);

/// The Dismissal question, laid over the screen.
#[derive(Clone)]
pub(crate) struct Sheet {
    pub(crate) display: DisplayId,
    pub(crate) label: String,
    pub(crate) agent: String,
    pub(crate) items: Vec<Item>,
    /// An Agent Session still uses the display.
    pub(crate) live: bool,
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
pub(crate) fn phone_controls() -> Vec<(&'static str, [f64; 4])> {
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
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// The menu bar title under window x, with its bounds as x, y, width, height.
pub(crate) fn title_at(x: f64) -> Option<(usize, [f64; 4])> {
    TITLES.with(|t| {
        t.borrow()
            .iter()
            .enumerate()
            .find(|(_, b)| x >= b[0] && x < b[0] + b[2])
            .map(|(i, b)| (i, *b))
    })
}

type PhoneRect = Rc<Cell<Option<(f32, f32, f32, f32)>>>;

#[expect(
    clippy::struct_excessive_bools,
    reason = "drop targeting, animation and phone setup are independent UI states"
)]
pub(crate) struct Viewer {
    /// The menu bar of the display's front app, drawn over the strip where
    /// macOS shows the user's own app.
    pub(crate) menu_bar: Option<crate::mac::menubar::Bar>,
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    streams: Entity<Streams>,
    phone_streams: Entity<PhoneStreams>,
    pub(crate) display: Option<DisplayId>,
    /// Connected phone open in the Viewer (mutually exclusive with `display`).
    pub(crate) phone: Option<PhoneId>,
    pub(crate) collapsing: bool,
    phone_focus: FocusHandle,
    phone_press: Option<(PhoneId, Instant, (f32, f32))>,
    phone_pointer: ViewerPointer<PhoneId>,
    phone_rect: PhoneRect,
    /// Why the phone didn't take the user's last input, shown in place of
    /// the status line until it times out, and how many have shown.
    phone_notice: Option<SharedString>,
    phone_notices: u64,
    /// Degraded USB iPhone capture notice dismissed by the user for a phone.
    phone_stream_notice_dismissed: Option<(PhoneId, PhoneStreamNotice)>,
    /// Preview override for `debugShow phone-viewer-camera-denied` / `cmio-fallback`.
    phone_stream_notice_preview: Option<PhoneStreamNotice>,
    /// Preview override for `debugShow phone-setup-<code>`: the Viewer shows
    /// this Setup plan even when the phone is available.
    phone_setup_preview: Option<SetupPlan>,
    /// Code of the Setup plan on screen, or `None` while live video or the
    /// connecting view shows (`debugPhones` reports it as `viewerSetupCode`).
    active_setup_code: Rc<Cell<Option<&'static str>>>,
    /// True while a manual Retry Connection / Reconnect phone scan is in flight,
    /// so setup buttons show immediate "Checking…" feedback.
    pub(crate) phone_retrying: bool,
    /// Windows on the display, refreshed by the shell.
    pub(crate) count: usize,
    pub(crate) sheet: Option<Sheet>,
    /// An answered sheet, fading out.
    pub(crate) leaving: Option<Sheet>,
    /// The card is growing out of or shrinking into the menu bar; its
    /// header would crowd a small card, so it hides until the card lands.
    pub(crate) morphing: bool,
    /// Counts landings, so the header fades in once per landing.
    pub(crate) landed: u64,
    /// Counts switches between displays, so each switch crossfades.
    pub(crate) switches: u64,
    /// Counts clicks on the menu bar strip that reached no menu, so each
    /// one flashes the strip red.
    pub(crate) refused: u64,
    /// A dragged window hovers over the card.
    pub(crate) drop_target: bool,
    /// A Handover just landed: a brief accent ring.
    pub(crate) flash_until: Option<Instant>,
    pub(crate) focus: FocusHandle,
    /// Holds the keyboard on the display image, so the user's input method
    /// composes there (ADR 0008).
    typing: FocusHandle,
    /// The text the input method has marked, and the selection in it, in
    /// UTF-16 units.
    marked: Option<(String, Option<Range<usize>>)>,
}

impl Viewer {
    pub(crate) fn new(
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
        cx.observe_window_activation(window, |viewer: &mut Self, window, cx| {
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
        cx.subscribe(&streams, |viewer: &mut Self, _, frame: &NewFrame, cx| {
            if viewer.display == Some(frame.0) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe(
            &phone_streams,
            |viewer: &mut Self, _, frame: &PhoneFrame, cx| {
                if viewer.phone.as_deref() == Some(frame.0.as_str()) {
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
            collapsing: false,
            phone_focus: cx.focus_handle(),
            phone_press: None,
            phone_pointer: ViewerPointer::default(),
            phone_notice: None,
            phone_notices: 0,
            phone_stream_notice_dismissed: None,
            phone_stream_notice_preview: None,
            phone_setup_preview: None,
            active_setup_code: Rc::new(Cell::new(None)),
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
    pub(crate) fn clear_phone_notice(&mut self) {
        self.phone_notice = None;
    }

    /// Clear dismissed/preview stream notice state when switching phones.
    pub(crate) fn clear_phone_stream_notice_state(&mut self) {
        self.phone_stream_notice_dismissed = None;
        self.phone_stream_notice_preview = None;
        self.phone_setup_preview = None;
        self.active_setup_code.set(None);
    }

    /// Preview a Setup screen for `debugShow phone-setup-<code>`.
    pub(crate) fn set_phone_setup_preview(
        &mut self,
        plan: Option<SetupPlan>,
        cx: &mut Context<Self>,
    ) {
        self.phone_setup_preview = plan;
        cx.notify();
    }

    /// Code of the Setup screen the phone Viewer shows now, if any.
    pub(crate) fn setup_code(&self) -> Option<&'static str> {
        self.active_setup_code.get()
    }

    /// Preview a degraded USB iPhone stream notice for `debugShow`.
    pub(crate) fn set_phone_stream_notice_preview(
        &mut self,
        notice: Option<PhoneStreamNotice>,
        cx: &mut Context<Self>,
    ) {
        self.phone_stream_notice_dismissed = None;
        self.phone_stream_notice_preview = notice;
        cx.notify();
    }

    /// Active degraded-capture stream notice currently shown in the phone Viewer.
    pub(crate) fn active_phone_stream_notice(&self, cx: &App) -> Option<PhoneStreamNotice> {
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
    pub(crate) fn phone_notice(&self) -> Option<&str> {
        self.phone_notice.as_ref().map(AsRef::as_ref)
    }

    /// Show why the phone didn't take the user's input, in place of the
    /// status line, for a few seconds.
    pub(crate) fn show_phone_notice(&mut self, text: SharedString, cx: &mut Context<Self>) {
        self.phone_notices += 1;
        let count = self.phone_notices;
        self.phone_notice = Some(text);
        cx.notify();
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_secs(6))
                .await;
            // The Viewer may be gone by now; then there is nothing to clear.
            this.update(cx, |viewer, cx| {
                if viewer.phone_notices == count {
                    viewer.phone_notice = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Tests: show `text` as the input method's marked text.
    pub(crate) fn show_marked(&mut self, text: &str, cx: &mut Context<Self>) {
        self.marked = Some((text.to_string(), None));
        viewer_input::set_marked(Some(text));
        cx.notify();
    }
}

impl Viewer {
    fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> gpui::AnyElement {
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
        self.render_display(&theme, window, cx)
    }
}
