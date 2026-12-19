//! Peek: the strip of live thumbnails of Agent Displays that drops out of the menu bar icon.

mod add;
#[expect(
    clippy::cast_possible_truncation,
    clippy::too_many_lines,
    reason = "ui/peek/phone_tile.rs is deferred for parallel branch feat/simplify-usb-phone-setup"
)]
mod phone_tile;
mod pills;
mod tile;

#[cfg(test)]
mod tests;

pub(crate) use add::Remind;
pub(crate) use tile::{Slide, thumb_height, waiting};

use add::add_tiles;
use phone_tile::phone_tile;
use pills::mode_pill;
use tile::{Look, grow, tile};

use super::kit::Panel;
use super::shell::{Shell, tell};
use super::status::{AccessLine, Status, Wait};
use super::stream::{NewFrame, Streams};
use super::theme;
use crate::core::Core;
use crate::i18n::t;
use crate::model::DisplayId;
use crate::num::to_f32;
use crate::phone::stream::{PhoneFrame, PhoneStreams};
use crate::ui::theme::Theme;
use agent_screen_model::phone::PhoneId;
use gpui::{
    Context, Entity, FocusHandle, InteractiveElement, IntoElement, KeyDownEvent, ParentElement,
    Render, Role, StatefulInteractiveElement, Styled, WeakEntity, Window, div, px,
};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

pub(crate) const TILE_WIDTH: f32 = 208.;
pub(super) const THUMB_FPS: i32 = 12;
const THUMB_HEIGHT: f32 = 130.;
/// The narrowest a tile gets when many displays share the card.
const MIN_TILE: f32 = 120.;

const LABEL_HEIGHT: f32 = 38.;
pub(crate) const PADDING: f32 = 10.;
pub(crate) const SPACING: f32 = 10.;
/// With displays or phones around, New Display and Add Device stack in a
/// narrow column at the end.
const NARROW: f32 = 44.;
/// With no displays or phones yet, New Display and Add Device sit side by side.
const EMPTY_ADD_TILE: f32 = 156.;
const WIDE_ADD: f32 = EMPTY_ADD_TILE * 2. + SPACING;
/// The narrowest a phone's tile gets: room for its name and status.
const MIN_PHONE: f32 = 104.;
/// Peek's row: display tiles, phone tiles as wide as their picture, the "+".
pub(crate) const ROW: agent_screen_model::peek::Row = agent_screen_model::peek::Row {
    max_tile: TILE_WIDTH,
    min_tile: MIN_TILE,
    thumb_ratio: THUMB_HEIGHT / TILE_WIDTH,
    min_phone: MIN_PHONE,
    padding: PADDING,
    spacing: SPACING,
    wide_add: WIDE_ADD,
    narrow_add: NARROW,
};
const RADIUS: f32 = 18.;
/// A tile grows in or shrinks out over this, as Peek's frame changes with
/// it (`Shell::show_peek`).
pub(crate) const RESIZE: Duration = Duration::from_millis(260);

pub(crate) struct Peek {
    shell: WeakEntity<Shell>,
    core: Entity<Core>,
    streams: Entity<Streams>,
    phone_streams: Entity<PhoneStreams>,
    pub shown: bool,
    viewer_frame: Option<gpui::Task<()>>,
    /// The display open in the Viewer, ringed.
    pub active: Option<DisplayId>,
    /// The connected phone open in the Viewer, ringed.
    pub active_phone: Option<PhoneId>,
    /// Windows on each display, refreshed by the shell.
    pub counts: HashMap<DisplayId, usize>,
    /// Tile width: `TILE_WIDTH` unless that many tiles would not fit.
    pub tile: f32,
    /// A Peek opened by a click takes the keyboard.
    pub focus: FocusHandle,
    /// The tile the arrow keys reached; the + tile is the last index.
    pub focused: Option<usize>,
    /// Opened by a click, so the keyboard drives it.
    pub keys: bool,
    /// Displays being made for "+": a tile each, waiting.
    pub pending: usize,
    /// The card is sliding to a new width.
    pub slide: Option<Slide>,
    /// Peek came down to say where an app's windows are.
    pub remind: Option<Remind>,
    /// Displays that take the place of a pending tile: they show without
    /// growing in again.
    pub arrived: HashSet<DisplayId>,
    /// The displays the last render showed, while Peek was up.
    known: Vec<DisplayId>,
    /// Peek was up for the last render too.
    following: bool,
    /// Displays that came while Peek was up, which grow in.
    entering: HashSet<DisplayId>,
    /// Displays that went while Peek was up, by where their tile stood,
    /// shrinking out.
    leaving: Vec<(DisplayId, usize)>,
    /// How each tile looked when last drawn: a closed display's tile
    /// shrinks out as it was, not as a blank box.
    looks: HashMap<DisplayId, Look>,
}

impl Peek {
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
        cx.subscribe(&streams, |peek: &mut Self, _, frame: &NewFrame, cx| {
            if !peek.shown {
                return;
            }
            if peek.active != Some(frame.0) {
                cx.notify();
            } else if peek.viewer_frame.is_none() {
                peek.viewer_frame = Some(cx.spawn(async move |peek, cx| {
                    cx.background_executor()
                        .timer(Duration::from_secs_f64(1. / f64::from(THUMB_FPS)))
                        .await;
                    peek.update(cx, |peek, cx| {
                        peek.viewer_frame = None;
                        if peek.shown {
                            cx.notify();
                        }
                    })
                    .ok();
                }));
            }
        })
        .detach();
        cx.subscribe(&phone_streams, |peek: &mut Self, _, _: &PhoneFrame, cx| {
            if peek.shown {
                cx.notify();
            }
        })
        .detach();
        Self {
            shell,
            core,
            streams,
            phone_streams,
            shown: false,
            viewer_frame: None,
            active: None,
            active_phone: None,
            counts: HashMap::new(),
            tile: TILE_WIDTH,
            focus: cx.focus_handle(),
            focused: None,
            keys: false,
            pending: 0,
            slide: None,
            remind: None,
            arrived: HashSet::new(),
            known: Vec::new(),
            following: false,
            entering: HashSet::new(),
            leaving: Vec::new(),
            looks: HashMap::new(),
        }
    }

    /// ←/→ move between tiles, Return opens one, 1-9 jump to a display,
    /// ⌘N adds one and Esc closes Peek.
    fn key(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) {
        // Hidden, or shown again by hover before it left: the keys aren't
        // meant for it.
        if !self.keys {
            return;
        }
        let ids = ordered(self.core.read(cx));
        let phone_ids: Vec<PhoneId> = self
            .core
            .read(cx)
            .phones
            .shown()
            .into_iter()
            .map(|p| p.info.id.clone())
            .collect();
        let displays_and_phones = ids.len() + phone_ids.len();
        let count = displays_and_phones + 2;
        // A display may have gone since the arrows moved.
        let current = self
            .focused
            .filter(|&i| i < count)
            .or_else(|| self.active.and_then(|a| ids.iter().position(|&id| id == a)))
            .or_else(|| {
                self.active_phone.as_ref().and_then(|ap| {
                    phone_ids
                        .iter()
                        .position(|id| id == ap)
                        .map(|i| ids.len() + i)
                })
            });
        let keys = &event.keystroke;
        let shell = self.shell.clone();
        let open = move |index: usize, cx: &mut Context<Self>| {
            if let Some(&id) = ids.get(index) {
                tell(&shell, cx, move |shell, cx| shell.select(id, cx));
            } else if let Some(pid) = phone_ids.get(index.saturating_sub(ids.len())).cloned() {
                tell(&shell, cx, move |shell, cx| shell.select_phone(pid, cx));
            } else if index == displays_and_phones {
                tell(&shell, cx, Shell::create_display);
            } else {
                tell(&shell, cx, Shell::open_device_card);
            }
        };
        let displays = displays_and_phones;
        match keys.key.as_str() {
            "left" => self.focused = Some(current.map_or(0, |i| (i + count - 1) % count)),
            "right" => self.focused = Some(current.map_or(0, |i| (i + 1) % count)),
            "enter" => {
                if let Some(index) = current {
                    open(index, cx);
                }
            }
            "escape" => tell(&self.shell, cx, Shell::hide_peek),
            "n" if keys.modifiers.platform => open(displays, cx),
            digit if !keys.modifiers.modified() => match digit.parse::<usize>() {
                Ok(n) if (1..=9).contains(&n) && n <= displays => open(n - 1, cx),
                _ => return,
            },
            _ => return,
        }
        cx.notify();
    }

    /// Which displays grow in and which shrink out: those that came or went
    /// since the last render while Peek was up.
    fn follow(&mut self, ids: &[DisplayId], cx: &mut Context<Self>) {
        if !self.shown {
            self.known.clear();
            self.entering.clear();
            self.leaving.clear();
            self.looks.clear();
            self.arrived.clear();
            self.following = false;
            return;
        }
        if self.following {
            for id in ids.iter().filter(|id| !self.known.contains(id)) {
                if !self.arrived.remove(id) {
                    self.entering.insert(*id);
                }
            }
        }
        for (index, id) in self.known.iter().enumerate() {
            if !ids.contains(id) && !self.leaving.iter().any(|(l, _)| l == id) {
                let id = *id;
                self.leaving.push((id, index));
                self.entering.remove(&id);
                cx.spawn(async move |peek, cx| {
                    cx.background_executor()
                        .timer(RESIZE + Duration::from_millis(40))
                        .await;
                    peek.update(cx, |peek, cx| {
                        peek.leaving.retain(|(l, _)| *l != id);
                        peek.looks.remove(&id);
                        cx.notify();
                    })
                    .ok();
                })
                .detach();
            }
        }
        self.known = ids.to_vec();
        self.following = true;
    }

    /// Card size and display tile width for `displays` tiles, the phones
    /// (screen sizes) and the "+", no wider than `room`: tiles shrink down
    /// to `MIN_TILE` to fit, and a phone's tile is as wide as its picture
    /// ([`ROW`]).
    pub(crate) fn size(displays: usize, phones: &[(f64, f64)], room: f64) -> (f64, f64, f32) {
        let tile = ROW.tile(displays, phones, to_f32(room));
        let width = ROW.width(tile, displays, phones);
        let height = PADDING * 2. + thumb_height(tile) + LABEL_HEIGHT;
        (f64::from(width), f64::from(height), tile)
    }
}

/// Virtual Agent Displays in use first, then the ones waiting for review,
/// then the Transit Display while a window waits there (ADR 0031). Physical
/// User Displays never appear in Peek, so Peek never captures itself.
pub(crate) fn ordered(core: &Core) -> Vec<DisplayId> {
    let transit = core.displays.transit.display;
    let live =
        core.displays.list.iter().filter(|d| {
            d.kind.capabilities().shows_in_peek && !d.is_ended() && Some(d.id) != transit
        });
    let ended =
        core.displays.list.iter().filter(|d| {
            d.kind.capabilities().shows_in_peek && d.is_ended() && Some(d.id) != transit
        });
    live.chain(ended)
        .map(|d| d.id)
        .chain(
            transit
                .filter(|&t| core.displays.get(t).is_some() && core.displays.transit.count() > 0),
        )
        .collect()
}

/// A display's name on its tile and in the menu bar: its Display Label, or
/// for the Transit Display "Transit (n)" with its window count.
pub(crate) fn label(core: &Core, id: DisplayId) -> String {
    if core.displays.transit.display == Some(id) {
        crate::transit::label(core.displays.transit.count())
    } else {
        core.displays
            .get(id)
            .map(agent_screen_model::model::Display::label)
            .unwrap_or_default()
    }
}

impl Peek {
    fn live_tiles(
        &mut self,
        ids: &[DisplayId],
        core: &Core,
        streams: &Streams,
        theme: &Theme,
    ) -> Vec<gpui::AnyElement> {
        let mut tiles = Vec::new();
        for (index, id) in ids.iter().enumerate() {
            let Some(display) = core.displays.get(*id) else {
                continue;
            };
            let count = self.counts.get(id).copied().unwrap_or(0);
            // The agent waits for the user to leave an app, or in Auto for
            // a window or their hands: they may answer it now.
            let (status, waiting) =
                super::status::with_waits(core, display, Status::of(display, count, theme));
            let pointer = (!display.takeover && !display.is_ended())
                .then_some(display.pointer)
                .flatten();
            let frame = streams.frame(*id);
            let label = label(core, *id);
            self.looks.insert(
                *id,
                Look {
                    label: label.clone(),
                    status: status.clone(),
                    frame: frame.clone(),
                    size: (display.width, display.height),
                },
            );
            let built = tile(
                *id,
                label,
                crate::mac::recording::is_recording(*id),
                AccessLine::of(display, core.displays.access(*id)),
                &status,
                waiting,
                frame,
                pointer,
                (display.width, display.height),
                self.active == Some(*id),
                self.focused == Some(index),
                self.remind.as_ref().filter(|r| r.display == *id),
                self.tile,
                theme,
                &self.shell,
            );
            tiles.push(if self.entering.contains(id) {
                grow(("tile-in", *id), self.tile, true, built).into_any_element()
            } else {
                built.into_any_element()
            });
        }
        tiles
    }

    fn add_leaving_tiles(&self, tiles: &mut Vec<gpui::AnyElement>, theme: &Theme) {
        for (id, index) in &self.leaving {
            // As it last looked, deaf to clicks: its display is gone.
            let look = self.looks.get(id).cloned();
            if cfg!(debug_assertions) {
                tracing::debug!("peek leaving {id} as drawn {}", look.is_some());
            }
            let ghost = match look {
                Some(look) => tile(
                    *id,
                    look.label,
                    false,
                    None,
                    &look.status,
                    Wait::None,
                    look.frame,
                    None,
                    look.size,
                    false,
                    false,
                    None,
                    self.tile,
                    theme,
                    &WeakEntity::new_invalid(),
                )
                .into_any_element(),
                None => div()
                    .w(px(self.tile))
                    .h(px(thumb_height(self.tile)))
                    .rounded(px(9.))
                    .bg(theme.screen_empty)
                    .into_any_element(),
            };
            let at = (*index).min(tiles.len());
            tiles.insert(
                at,
                grow(("tile-out", *id), self.tile, false, ghost).into_any_element(),
            );
        }
    }

    fn pending_tiles(&self, theme: &Theme) -> Vec<gpui::AnyElement> {
        let mut tiles = Vec::new();
        for index in 0..self.pending {
            let waiting = div().w(px(self.tile)).flex().flex_col().child(
                div()
                    .h(px(thumb_height(self.tile)))
                    .rounded(px(9.))
                    .overflow_hidden()
                    .bg(theme.screen_empty)
                    .child(
                        div()
                            .size_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(10.5))
                            .text_color(theme.secondary)
                            .child(t("Preparing…", "准备中…")),
                    ),
            );
            tiles.push(
                grow(
                    ("pending", u32::try_from(index).unwrap_or(u32::MAX)),
                    self.tile,
                    true,
                    waiting,
                )
                .into_any_element(),
            );
        }
        tiles
    }
}

impl Render for Peek {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme::theme(window);
        let ids = ordered(self.core.read(cx));
        self.follow(&ids, cx);
        let core = self.core.read(cx);
        let streams = self.streams.read(cx);
        let mut tiles = self.live_tiles(&ids, core, streams, &theme);
        self.add_leaving_tiles(&mut tiles, &theme);
        tiles.extend(self.pending_tiles(&theme));
        // One tile per physical phone, as narrow as its picture (#378).
        let phones = core.phones.shown();
        let phone_streams = self.phone_streams.read(cx);
        for (pidx, phone) in phones.iter().enumerate() {
            let focus_index = ids.len() + pidx;
            let frame = phone_streams.frame(&phone.info.id);
            tiles.push(
                phone_tile(
                    phone,
                    frame,
                    self.active_phone.as_deref() == Some(phone.info.id.as_str()),
                    self.focused == Some(focus_index),
                    self.tile,
                    ROW.phone_tile(self.tile, phone.info.logical_size()),
                    &theme,
                    &self.shell,
                )
                .into_any_element(),
            );
        }
        let narrow = !ids.is_empty() || !phones.is_empty() || self.pending > 0;
        let shell = self.shell.clone();
        let add_display_focused = self.focused == Some(ids.len() + phones.len());
        let add_device_focused = self.focused == Some(ids.len() + phones.len() + 1);
        // Room around the card for the shadow Peek draws itself
        // (`native::own_shadow`).
        let [top, left, bottom, right] = Panel::Floating.margin().map(to_f32);
        let card = div()
            .id("card")
            .absolute()
            .top(px(top))
            .bottom(px(bottom))
            .shadow(Panel::Floating.shadows())
            .flex()
            .gap(px(SPACING))
            .p(px(PADDING))
            .bg(theme.card)
            .border_1()
            .border_color(theme.card_border)
            .rounded(px(RADIUS))
            .on_hover(move |hovered, _, cx| {
                let hovered = *hovered;
                tell(&shell, cx, move |shell, cx| shell.card_hover(hovered, cx));
            })
            .children(tiles)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .child(add_tiles(
                        narrow,
                        self.tile,
                        add_display_focused,
                        add_device_focused,
                        &theme,
                        &self.shell,
                    ))
                    .children(mode_pill(
                        crate::autonomy::mode(),
                        narrow,
                        &theme,
                        &self.shell,
                    )),
            );
        let viewport = f32::from(window.viewport_size().width) - left - right;
        // A slide that has ended keeps the card where it stopped until the
        // window takes the card's frame.
        let slid = self.slide.filter(|slide| {
            slide.started.elapsed() < RESIZE || (viewport - slide.to.1).abs() > 0.5
        });
        let card = if let Some(slide) = slid {
            let t = (slide.started.elapsed().as_secs_f32() / RESIZE.as_secs_f32()).min(1.);
            if t < 1. {
                window.request_animation_frame();
            }
            let t = gpui::ease_out_quint()(t);
            let mix = |a: f32, b: f32| a + (b - a) * t;
            let width = mix(slide.from.1, slide.to.1);
            if self.shown {
                log_card(width);
            }
            card.left(px(left + mix(slide.from.0, slide.to.0)))
                .w(px(width))
        } else {
            if self.shown {
                log_card(viewport);
            }
            card.left(px(left)).right(px(right))
        };
        div()
            .id("peek")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|peek: &mut Self, e: &KeyDownEvent, _, cx| peek.key(e, cx)))
            .role(Role::Group)
            .aria_label("Agent Screen")
            .size_full()
            .relative()
            .child(card)
    }
}

/// For peekanim, in test builds: the card's width as a frame draws it,
/// each time it changes.
fn log_card(width: f32) {
    thread_local!(static DRAWN: std::cell::Cell<Option<f32>> = const { std::cell::Cell::new(None) });
    if cfg!(debug_assertions) && DRAWN.replace(Some(width)) != Some(width) {
        let ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_millis());
        tracing::debug!("peek drawn {width} at {ms}");
    }
}
