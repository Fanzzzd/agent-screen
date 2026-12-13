use super::menus::name;
use super::{Shell, picker_frame};
use crate::core::Core;
use crate::i18n::t;
use crate::mac::native::{self, MenuAction};
use crate::mac::{cg, menubar, viewer_input, windows};
use crate::model::{DisplayId, Rect, WindowTarget};
use crate::ui::peek;
use crate::ui::viewer::{self, WindowMenu};
use crate::ui::window_picker;
use gpui::{App, Context};
use std::time::{Duration, Instant};

impl Shell {
    pub(super) fn build_display_menu(core: &Core, id: DisplayId) -> Option<native::Menu> {
        core.displays.get(id)?;
        let menu = native::Menu::new(&peek::label(core, id));
        menu.action(
            t("Open Viewer", "打开 Viewer"),
            MenuAction::OpenDisplay { display: id },
        );
        if crate::web::preview_url(id).is_some() {
            menu.action(
                t("Copy Web Link", "复制网页链接"),
                MenuAction::CopyWebLink { display: id },
            );
        } else {
            menu.disabled(t("Copy Web Link", "复制网页链接"));
        }
        menu.separator();
        menu.action(
            t("Close Display…", "关闭显示器…"),
            MenuAction::DismissDisplay { display: id },
        );
        Some(menu)
    }

    pub(crate) fn display_menu(&mut self, id: DisplayId, at: Option<(f64, f64)>, cx: &App) {
        let Some(menu) = Self::build_display_menu(self.core.read(cx), id) else {
            return;
        };
        let debug_at = self
            .debug_menu_at
            .take()
            .map(|(x, y)| (x, native::primary_height() - y));
        let (x, y) = at.or(debug_at).unwrap_or_else(|| {
            let (x, y) = native::mouse_location();
            (x - 12.0, y - 14.0)
        });
        menu.pop_up_at(x, y);
    }

    /// One of the Viewer header's menus: the user's windows to give the
    /// agent, the display's windows to take back, or closing the display.
    /// `button` is where its button is in the Viewer; the menu drops from
    /// its bottom-left corner, or from the pointer without one.
    pub(crate) fn window_menu(
        &mut self,
        id: DisplayId,
        which: WindowMenu,
        button: Option<gpui::Bounds<gpui::Pixels>>,
        cx: &mut Context<Self>,
    ) {
        let at = button.zip(self.viewer.as_ref()).map(|(b, (_, window))| {
            let frame = native::window_frame(window);
            (
                frame.origin.x + f64::from(f32::from(b.origin.x)),
                frame.origin.y + frame.size.height
                    - f64::from(f32::from(b.origin.y + b.size.height))
                    - 4.0,
            )
        });
        // The click on the button made the Viewer key: whether it was
        // before.
        let viewer_key = button.and_then(|_| viewer_input::key_before_press());
        self.pop_window_menu(id, which, at, viewer_key, cx);
    }

    /// Open a Give or Take Back menu for display `id` at `at`, in Cocoa
    /// screen points: under a button, or at the pointer without one.
    /// `viewer_key`: whether the Viewer was key before the click that
    /// opened it, when a click on the Viewer did.
    pub(super) fn pop_window_menu(
        &mut self,
        id: DisplayId,
        which: WindowMenu,
        at: Option<(f64, f64)>,
        viewer_key: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let core = self.core.read(cx);
        if core.displays.get(id).is_none() {
            return;
        }
        let debug_at = self
            .debug_menu_at
            .take()
            .map(|(x, y)| (x, native::primary_height() - y));
        let (x, y) = at.or(debug_at).unwrap_or_else(|| {
            let (x, y) = native::mouse_location();
            (x - 12.0, y - 14.0)
        });
        let menu = native::Menu::new("");
        match which {
            WindowMenu::Give => {
                return self.open_picker(id, (x, y), viewer_key, cx);
            }
            WindowMenu::TakeBack => {
                for window in windows::on_display(id) {
                    let item = menu.action(
                        &name(&window.app, &window.title),
                        MenuAction::TakeBack {
                            display: id,
                            pid: window.target.pid,
                            window: window.target.window_id,
                        },
                    );
                    native::set_app_icon(&item, window.target.pid);
                }
                if menu.is_empty() {
                    menu.disabled(t("No Windows on This Display", "这块显示器上没有窗口"));
                }
            }
        }
        menu.pop_up_at(x, y);
    }

    /// Open the Give menu for display `id`, its top-left corner at `at`
    /// in Cocoa screen points, with the keyboard: the windows on the
    /// user's screens at once, then the minimized ones once read.
    /// `viewer_key`: whether the Viewer had the keyboard before the click
    /// on it that opens the menu.
    fn open_picker(
        &mut self,
        id: DisplayId,
        at: (f64, f64),
        viewer_key: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let Some((picker, window)) = self.picker.clone() else {
            return;
        };
        // The click on the Give button that closed it.
        if self
            .picker_closed
            .take()
            .is_some_and(|(d, when)| d == id && when.elapsed() < Duration::from_millis(400))
        {
            return;
        }
        let agent_screens: Vec<Rect> = self
            .core
            .read(cx)
            .displays
            .virtual_displays()
            .map(|d| cg::display_bounds(d.id))
            .collect();
        let shown: Vec<window_picker::Row> = windows::all()
            .into_iter()
            .filter(|w| !agent_screens.iter().any(|s| s.intersects(&w.bounds)))
            .map(|w| window_picker::Row {
                target: w.target,
                app: w.app,
                title: w.title,
                listing: agent_screen_model::give_list::Listing::Shown,
            })
            .collect();
        self.picker_from_viewer = viewer_key.unwrap_or_else(|| {
            self.viewer
                .as_ref()
                .is_some_and(|(_, viewer)| native::is_key(viewer))
        });
        self.picker_at = Some(at);
        let height = picker
            .update(cx, |picker, window, cx| {
                picker.open(id, shown, true, cx);
                window.focus(&picker.field.read(cx).focus.clone(), cx);
                picker.height()
            })
            .unwrap_or(120.0);
        viewer_input::set_menu_open(true);
        native::set_frame(&window, picker_frame(at, height, &self.user_screens()));
        native::order_front(&window);
        native::make_key(&window);
        cx.spawn(async move |this, cx| {
            let rows = cx
                .background_executor()
                .spawn(async move {
                    windows::give_list(&agent_screens)
                        .into_iter()
                        .map(|(w, listing)| window_picker::Row {
                            target: w.target,
                            app: w.app,
                            title: w.title,
                            listing,
                        })
                        .collect::<Vec<_>>()
                })
                .await;
            this.update(cx, |shell, cx| {
                if let Some((picker, _)) = &shell.picker {
                    picker
                        .update(cx, |picker, _, cx| {
                            if picker.display == Some(id) {
                                picker.set_rows(rows, cx);
                            }
                        })
                        .ok();
                }
            })
            .ok();
        })
        .detach();
    }

    /// What the Give menu shows, and its frame in global top-left points,
    /// for tests.
    pub(crate) fn picker_debug(&self, cx: &App) -> serde_json::Value {
        let Some((picker, window)) = &self.picker else {
            return serde_json::Value::Null;
        };
        let mut out = picker
            .read(cx)
            .map(window_picker::WindowPicker::debug)
            .unwrap_or(serde_json::Value::Null);
        let f = native::frame(window);
        let top = native::primary_height() - (f.origin.y + f.size.height);
        out["frame"] = serde_json::json!([f.origin.x, top, f.size.width, f.size.height]);
        out["key"] = serde_json::json!(native::is_key(window));
        out
    }

    /// The display the open Give menu is for.
    pub(super) fn picker_display(&self, cx: &App) -> Option<DisplayId> {
        self.picker_at?;
        let (picker, _) = self.picker.as_ref()?;
        picker.read(cx).ok()?.display
    }

    /// The Give menu's height changed: it grows down from where it hangs.
    pub(crate) fn fit_picker(&mut self, height: f32) {
        let (Some((_, window)), Some(at)) = (&self.picker, self.picker_at) else {
            return;
        };
        native::set_frame_later(window, picker_frame(at, height, &self.user_screens()));
    }

    /// The Give menu closes. `keys_back`: on a pick or Escape, the Viewer
    /// gets the keyboard back if it had it; else the user's app keeps it.
    /// A click elsewhere already took it.
    pub(crate) fn close_picker(&mut self, keys_back: bool, cx: &mut Context<Self>) {
        let Some((picker, window)) = self.picker.clone() else {
            return;
        };
        if self.picker_at.take().is_none() {
            return;
        }
        viewer_input::set_menu_open(false);
        let display = picker
            .update(cx, |picker, _, cx| {
                let display = picker.display;
                picker.close_now(cx);
                display
            })
            .ok()
            .flatten();
        // Only a click elsewhere, such as on its button, closes it
        // without keys_back.
        self.picker_closed = display
            .filter(|_| !keys_back)
            .map(|display| (display, Instant::now()));
        if keys_back && self.picker_from_viewer {
            native::order_out(&window);
            self.take_keyboard();
        } else {
            native::hide_giving_back(&window);
        }
    }

    /// A window picked in the Give menu goes over to display `id`, as a
    /// Handover; a minimized one comes out of the Dock unseen.
    pub(crate) fn pick_window(
        &mut self,
        id: DisplayId,
        target: WindowTarget,
        cx: &mut Context<Self>,
    ) {
        self.close_picker(true, cx);
        Self::hand_over(target, None, id, true, cx);
    }

    /// A click on the Viewer's menu bar: open the menu under that title,
    /// right below it, as the real menu bar would.
    pub(crate) fn menu_bar(&mut self, id: DisplayId, x: f64, cx: &mut Context<Self>) {
        let Some((viewer, window)) = self.viewer.clone() else {
            return;
        };
        let hit = viewer
            .read(cx)
            .ok()
            .and_then(|v| Some((v.menu_bar.clone()?, viewer::title_at(x)?)))
            .filter(|_| self.viewer_display == Some(id));
        // A click beside the titles opens nothing; the strip flashes red so
        // it doesn't look broken.
        let Some((bar, (index, bounds))) = hit else {
            if self.viewer_display == Some(id) {
                viewer
                    .update(cx, |viewer, _, cx| {
                        viewer.refused += 1;
                        cx.notify();
                    })
                    .ok();
            }
            return;
        };
        let frame = native::window_frame(&window);
        let at = (
            frame.origin.x + bounds[0],
            frame.origin.y + frame.size.height - (bounds[1] + bounds[3]),
        );
        // Choosing from the agent app's menu is the user operating it.
        self.core.update(cx, |core, cx| core.user_touched(id, cx));
        let title = bar.titles.get(index).cloned().unwrap_or_default();
        let pid = bar.pid;
        cx.spawn(async move |_, cx| {
            let items = cx
                .background_executor()
                .spawn(async move { menubar::items(pid, index) })
                .await;
            if let Some(items) = items {
                menubar::build_items(&title, items).pop_up_at(at.0, at.1);
            }
        })
        .detach();
    }

    /// Read the menu bar of the front app on the Viewer's display, so the
    /// Viewer can show it in place of the user's own.
    pub(super) fn refresh_menu_bar(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.viewer_display.filter(|_| self.viewer_open) else {
            return;
        };
        cx.spawn(async move |this, cx| {
            let bar = cx
                .background_executor()
                .spawn(async move { menubar::bar(id) })
                .await;
            this.update(cx, |shell, cx| {
                if shell.viewer_display != Some(id) {
                    return;
                }
                if let Some((viewer, _)) = &shell.viewer {
                    viewer
                        .update(cx, |viewer, _, cx| {
                            if viewer.menu_bar != bar {
                                viewer.menu_bar = bar;
                                cx.notify();
                            }
                        })
                        .ok();
                }
            })
            .ok();
        })
        .detach();
    }
}
