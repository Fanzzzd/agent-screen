//! The Viewer's Give menu (Move Here on a Manual Display): the user's
//! windows to give the display, with a search field. A panel of its own
//! that drops from the Give button, in the Help Card's family. It takes
//! the keyboard while it shows, as a non-activating panel, so the user's
//! app stays in front: typing filters by app and title, the arrows move
//! the selection, Return picks, Escape closes. A click anywhere else
//! closes it (`agent_screen_model::give_list`).

use super::kit;
use super::reply_field::{ReplyEvent, ReplyField};
use super::shell::{Shell, tell};
use super::theme::{self, Theme};
use crate::i18n::t;
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::bring_out::Refusal;
use agent_screen_model::give_list::{self, Listing};
use gpui::{
    Context, Entity, Image, ImageFormat, InteractiveElement, IntoElement, KeyDownEvent,
    ParentElement, Render, Role, ScrollHandle, SharedString, StatefulInteractiveElement, Styled,
    WeakEntity, Window, div, img, prelude::*, px, svg,
};
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) const WIDTH: f32 = 380.;
const PADDING: f32 = 6.;
const SEARCH: f32 = 30.;
const GAP: f32 = 6.;
const ROW: f32 = 28.;
const MAX_ROWS: usize = 11;
/// The empty state's line.
const EMPTY: f32 = 40.;
const RADIUS: f32 = 12.;
const INNER_RADIUS: f32 = RADIUS - PADDING;

/// One of the user's windows in the list.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub target: WindowTarget,
    pub app: String,
    pub title: String,
    pub listing: Listing,
}

/// "Safari — Flights", or just the app when the title adds nothing.
pub(crate) fn window_label(app: &str, title: &str) -> String {
    if title.is_empty() || title == app {
        app.to_string()
    } else {
        format!("{app} — {title}")
    }
}

impl Row {
    fn name(&self) -> String {
        window_label(&self.app, &self.title)
    }
}

pub(crate) struct WindowPicker {
    shell: WeakEntity<Shell>,
    /// The display a pick goes to, while the menu shows.
    pub display: Option<DisplayId>,
    rows: Vec<Row>,
    /// The minimized windows are still being read.
    pub loading: bool,
    pub field: Entity<ReplyField>,
    /// The query the list was last filtered with.
    query: String,
    /// The rows that match, by index into `rows`.
    shown: Vec<usize>,
    /// The selection, by index into `shown`.
    selected: Option<usize>,
    icons: HashMap<i32, Option<Arc<Image>>>,
    scroll: ScrollHandle,
}

impl WindowPicker {
    pub(crate) fn new(
        shell: WeakEntity<Shell>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let theme = theme::theme(window);
        let field = cx.new(|cx| {
            ReplyField::new(
                t("Search windows", "搜索窗口").into(),
                (theme.label, theme.secondary, theme.accent),
                cx,
            )
        });
        cx.subscribe_in(&field, window, |picker, _, event, _, cx| match event {
            ReplyEvent::Send(_) => picker.pick_selected(cx),
            ReplyEvent::Cancel => picker.close(true, cx),
            ReplyEvent::Focus => {}
        })
        .detach();
        cx.observe(&field, |picker, field, cx| {
            let query = field.read(cx).content.clone();
            if query != picker.query {
                picker.query = query;
                picker.refilter(None, cx);
            }
        })
        .detach();
        // Another click, in the user's app or elsewhere, takes the
        // keyboard from it: it closes, as a menu does.
        cx.observe_window_activation(window, |picker: &mut Self, window, cx| {
            if !window.is_window_active() && picker.display.is_some() {
                picker.close(false, cx);
            }
        })
        .detach();
        Self {
            shell,
            display: None,
            rows: Vec::new(),
            loading: false,
            field,
            query: String::new(),
            shown: Vec::new(),
            selected: None,
            icons: HashMap::new(),
            scroll: ScrollHandle::new(),
        }
    }

    /// Start over for display `id`, with `rows` so far; `loading` while
    /// the minimized windows are still being read.
    pub(crate) fn open(
        &mut self,
        id: DisplayId,
        rows: Vec<Row>,
        loading: bool,
        cx: &mut Context<Self>,
    ) {
        self.display = Some(id);
        self.loading = loading;
        self.query.clear();
        self.field.update(cx, |field, cx| field.set_text("", cx));
        self.rows = rows;
        self.selected = None;
        self.refilter(None, cx);
    }

    /// Every row, the minimized windows read. The selection stays on its
    /// window.
    pub(crate) fn set_rows(&mut self, rows: Vec<Row>, cx: &mut Context<Self>) {
        let keep = self.selected_row().map(|r| r.target);
        self.rows = rows;
        self.loading = false;
        self.refilter(keep, cx);
    }

    pub(crate) fn close_now(&mut self, cx: &mut Context<Self>) {
        self.display = None;
        self.rows.clear();
        self.shown.clear();
        self.selected = None;
        cx.notify();
    }

    /// The height the panel needs for what it shows now.
    pub(crate) fn height(&self) -> f32 {
        let list = if self.shown.is_empty() {
            EMPTY
        } else {
            theme::count_f32(self.shown.len().min(MAX_ROWS)) * ROW
        };
        PADDING * 2. + SEARCH + GAP + list
    }

    /// Type `text` into the search field, for the debug hook.
    pub(crate) fn search(&mut self, text: &str, cx: &mut Context<Self>) {
        self.field.update(cx, |field, cx| field.set_text(text, cx));
    }

    /// What the menu shows, for tests: each row, which match, the
    /// selection.
    pub(crate) fn debug(&self) -> serde_json::Value {
        serde_json::json!({
            "open": self.display.is_some(),
            "display": self.display,
            "loading": self.loading,
            "query": self.query,
            "rows": self.rows.iter().map(|r| serde_json::json!({
                "windowId": r.target.window_id,
                "app": r.app,
                "title": r.title,
                "minimized": r.listing.minimized(),
                "pickable": r.listing.pickable(),
                        "refused": match r.listing {
                            Listing::Minimized(Err(why)) => Some(format!("{why:?}")),
                            _ => None,
                        },
            })).collect::<Vec<_>>(),
            "shown": self.shown.iter().map(|&i| self.rows[i].target.window_id).collect::<Vec<_>>(),
            "selected": self.selected_row().map(|r| r.target.window_id),
        })
    }

    fn selected_row(&self) -> Option<&Row> {
        self.selected
            .and_then(|s| self.shown.get(s))
            .map(|&i| &self.rows[i])
    }

    fn pickable(&self, at: usize) -> bool {
        self.shown
            .get(at)
            .is_some_and(|&i| self.rows[i].listing.pickable())
    }

    /// Filter again; the selection goes to `keep`'s row when it still
    /// shows, else to the first row a pick can take.
    fn refilter(&mut self, keep: Option<WindowTarget>, cx: &mut Context<Self>) {
        self.shown = give_list::filter(
            &self.query,
            self.rows.iter().map(|r| (r.app.as_str(), r.title.as_str())),
        );
        let kept = keep.and_then(|k| {
            self.shown
                .iter()
                .position(|&i| self.rows[i].target == k)
                .filter(|&s| self.pickable(s))
        });
        self.selected =
            kept.or_else(|| give_list::step(None, 1, self.shown.len(), |s| self.pickable(s)));
        if let Some(s) = self.selected {
            self.scroll.scroll_to_item(s);
        }
        self.fit(cx);
        cx.notify();
    }

    fn fit(&self, cx: &mut Context<Self>) {
        let height = self.height();
        tell(&self.shell, cx, move |shell, _| shell.fit_picker(height));
    }

    fn key_down(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.field.read(cx).composing() {
            return;
        }
        let step = match event.keystroke.key.as_str() {
            "down" => 1,
            "up" => -1,
            _ => return,
        };
        let count = self.shown.len();
        self.selected = if event.keystroke.modifiers.platform {
            give_list::jump(step > 0, count, |s| self.pickable(s))
        } else {
            give_list::step(self.selected, step, count, |s| self.pickable(s))
        };
        if let Some(s) = self.selected {
            self.scroll.scroll_to_item(s);
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn pick_selected(&mut self, cx: &mut Context<Self>) {
        match self.selected.filter(|&s| self.pickable(s)) {
            Some(s) => self.pick(s, cx),
            None => {
                tell(&self.shell, cx, |_, _| super::shell::beep());
            }
        }
    }

    fn pick(&mut self, at: usize, cx: &mut Context<Self>) {
        let (Some(id), Some(&i)) = (self.display, self.shown.get(at)) else {
            return;
        };
        let target = self.rows[i].target;
        if !self.rows[i].listing.pickable() {
            return;
        }
        tell(&self.shell, cx, move |shell, cx| {
            shell.pick_window(id, target, cx);
        });
    }

    fn close(&mut self, keys_back: bool, cx: &mut Context<Self>) {
        if self.display.is_none() {
            return;
        }
        tell(&self.shell, cx, move |shell, cx| {
            shell.close_picker(keys_back, cx);
        });
    }

    fn icon(&mut self, pid: i32) -> Option<Arc<Image>> {
        self.icons
            .entry(pid)
            .or_insert_with(|| {
                crate::mac::native::app_icon_png(pid, 16.)
                    .map(|png| Arc::new(Image::from_bytes(ImageFormat::PNG, png)))
            })
            .clone()
    }

    fn row(&mut self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> gpui::AnyElement {
        let row = self.rows[self.shown[at]].clone();
        let selected = self.selected == Some(at);
        let pickable = row.listing.pickable();
        let icon = self.icon(row.target.pid);
        let (fg, dim) = if selected {
            (gpui::white(), gpui::white().opacity(0.8))
        } else if pickable {
            (theme.label, theme.secondary)
        } else {
            (theme.secondary.opacity(0.7), theme.secondary.opacity(0.7))
        };
        let tag = row.listing.minimized().then(|| t("Minimized", "已最小化"));
        let why = match row.listing {
            Listing::Minimized(Err(refusal)) => Some(refusal_text(refusal)),
            _ => None,
        };
        div()
            .id(("give-row", at))
            .role(Role::MenuItem)
            .aria_label(SharedString::from(row.name()))
            .h(px(ROW))
            .flex_none()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .rounded(px(INNER_RADIUS))
            .when(selected, |d| d.bg(theme.accent))
            .text_size(px(13.))
            .text_color(fg)
            .child(match icon {
                Some(icon) => img(icon).flex_none().size(px(16.)).into_any_element(),
                None => div().flex_none().size(px(16.)).into_any_element(),
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .text_ellipsis()
                    .child(row.name()),
            )
            .when_some(tag, |d, tag| {
                d.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .text_color(dim)
                        .child(tag),
                )
            })
            .when(pickable, |d| {
                d.on_mouse_move(cx.listener(move |picker, _, _, cx| {
                    if picker.selected != Some(at) {
                        picker.selected = Some(at);
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |picker, _, _, cx| picker.pick(at, cx)))
            })
            .when_some(why, |d, why| {
                d.tooltip(move |_, cx| kit::hint(why, cx))
                    .tooltip_show_delay(kit::HINT_DELAY)
            })
            .into_any_element()
    }
}

/// Why a minimized window can't come out now, for its row's hint.
fn refusal_text(refusal: Refusal) -> &'static str {
    match refusal {
        Refusal::AppInFront | Refusal::OtherWindows => t(
            "Open it from the Dock first: moving it unseen would change your screen.",
            "请先从程序坞打开它：在后台移出会改变你的屏幕。",
        ),
        Refusal::AppHidden | Refusal::NotMinimized => t(
            "Show it on your screen first.",
            "请先让它显示在你的屏幕上。",
        ),
    }
}

impl Render for WindowPicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // One outline, the card's border, and one shadow, the card's own
        // (`native::own_shadow`).
        theme::shadowed(kit::Panel::Popover, RADIUS, self.card(window, cx))
    }
}

impl WindowPicker {
    fn card(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let rows: Vec<gpui::AnyElement> = (0..self.shown.len())
            .map(|at| self.row(at, &theme, cx))
            .collect();
        let empty = if self.loading {
            t("Looking for windows…", "正在查找窗口…")
        } else if self.rows.is_empty() {
            t("No Windows on Your Desktop", "你的桌面上没有窗口")
        } else {
            t("No Matching Windows", "没有匹配的窗口")
        };
        div()
            .id("give-menu")
            .role(Role::Menu)
            .aria_label(SharedString::from(t("Windows", "窗口")))
            .key_context("GiveMenu")
            .on_key_down(cx.listener(Self::key_down))
            .size_full()
            .flex()
            .flex_col()
            .gap(px(GAP))
            .p(px(PADDING - 1.))
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .text_color(theme.label)
            .child(
                div()
                    .h(px(SEARCH))
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .rounded(px(INNER_RADIUS))
                    .bg(theme.control)
                    .text_size(px(13.))
                    .text_color(theme.label)
                    .child(
                        svg()
                            .path("icons/search.svg")
                            .flex_none()
                            .size(px(14.))
                            .text_color(theme.secondary),
                    )
                    .child(self.field.clone()),
            )
            .child(if rows.is_empty() {
                div()
                    .h(px(EMPTY))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.5))
                    .text_color(theme.secondary)
                    .child(empty)
                    .into_any_element()
            } else {
                div()
                    .id("give-rows")
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .children(rows)
                    .into_any_element()
            })
    }
}
