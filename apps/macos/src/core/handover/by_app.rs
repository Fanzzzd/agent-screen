//! The order the windows of an ended display return in: the apps' own windows
//! one after the other, and beside them the Open and Save panels of each app,
//! so no app holds up another's panel (#700).

use super::panels::pids;
use crate::model::WindowTarget;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::{join, join_all};
use rustc_hash::FxHashMap;

/// Move each of `windows` in turn, then call `windows_done`. The `panels` of
/// an app move once the app's last window has, whatever other apps' windows
/// and panels still do. `move_window` says whether windows can still move,
/// and `move_panels` gives those of an app that no longer could. Gives all
/// that didn't move for that.
pub(super) async fn run(
    windows: &[WindowTarget],
    panels: &[WindowTarget],
    move_window: impl AsyncFn(WindowTarget) -> bool,
    windows_done: impl FnOnce(),
    move_panels: impl AsyncFn(Vec<WindowTarget>) -> Vec<WindowTarget>,
) -> Vec<WindowTarget> {
    let mut own_moved = FxHashMap::default();
    let mut apps = Vec::new();
    for pid in pids(panels) {
        let panels: Vec<WindowTarget> = panels.iter().copied().filter(|t| t.pid == pid).collect();
        let after = windows.iter().any(|t| t.pid == pid).then(|| {
            let (moved, after) = oneshot::channel();
            own_moved.insert(pid, moved);
            after
        });
        let move_panels = &move_panels;
        let app = async move {
            let none_moves = match after {
                Some(after) => after.await.is_err(),
                None => false,
            };
            if none_moves {
                panels
            } else {
                move_panels(panels).await
            }
        };
        apps.push(app.boxed_local());
    }
    let own = async move {
        let mut left = Vec::new();
        for (i, &window) in windows.iter().enumerate() {
            if !move_window(window).await {
                left.extend(&windows[i..]);
                break;
            }
            if !windows[i + 1..].iter().any(|t| t.pid == window.pid)
                && let Some(moved) = own_moved.remove(&window.pid)
            {
                moved.send(()).ok();
            }
        }
        windows_done();
        left
    };
    let (mut left, panels) = join(own.boxed_local(), join_all(apps)).await;
    left.extend(panels.into_iter().flatten());
    left
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::executor::LocalPool;
    use futures::task::LocalSpawnExt as _;
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    const fn window(pid: i32, window_id: u32) -> WindowTarget {
        WindowTarget { pid, window_id }
    }

    const PREVIEW: [WindowTarget; 2] = [window(50, 100), window(50, 102)];
    const PREVIEWS_PANEL: WindowTarget = window(50, 101);
    const NOTES: WindowTarget = window(60, 200);
    const NOTES_PANELS: [WindowTarget; 2] = [window(60, 201), window(60, 202)];

    /// One return of `WINDOWS` and the panels, whose move of `slow` ends when
    /// `finish` is sent, and that can't go on after `last`.
    struct Return {
        pool: LocalPool,
        moved: Rc<RefCell<Vec<WindowTarget>>>,
        windows_done: Rc<Cell<bool>>,
        left: Rc<RefCell<Option<Vec<WindowTarget>>>>,
        finish: Option<oneshot::Sender<()>>,
    }

    impl Return {
        fn new(slow: WindowTarget, last: Option<WindowTarget>) -> Self {
            let pool = LocalPool::new();
            let (finish, finished) = oneshot::channel::<()>();
            let moved = Rc::new(RefCell::new(Vec::new()));
            let windows_done = Rc::new(Cell::new(false));
            let left = Rc::new(RefCell::new(None));
            let task = {
                let (moved, done, left) = (moved.clone(), windows_done.clone(), left.clone());
                async move {
                    let finished = finished.shared();
                    let step = async |target: WindowTarget| {
                        if target == slow {
                            finished.clone().await.ok();
                        }
                        moved.borrow_mut().push(target);
                    };
                    let windows = [PREVIEW[0], NOTES, PREVIEW[1]];
                    let panels = [NOTES_PANELS[0], PREVIEWS_PANEL, NOTES_PANELS[1]];
                    let rest = run(
                        &windows,
                        &panels,
                        async |target| {
                            if last.is_some_and(|last| moved.borrow().contains(&last)) {
                                return false;
                            }
                            step(target).await;
                            true
                        },
                        || done.set(true),
                        async |panels| {
                            for panel in panels {
                                step(panel).await;
                            }
                            Vec::new()
                        },
                    )
                    .await;
                    left.replace(Some(rest));
                }
            };
            pool.spawner().spawn_local(task).unwrap();
            let mut this = Self {
                pool,
                moved,
                windows_done,
                left,
                finish: Some(finish),
            };
            this.pool.run_until_stalled();
            this
        }

        fn finish(&mut self) -> Vec<WindowTarget> {
            self.finish.take().unwrap().send(()).unwrap();
            self.pool.run_until_stalled();
            self.left.take().expect("the return is over")
        }

        fn moved(&self) -> Vec<WindowTarget> {
            self.moved.borrow().clone()
        }
    }

    #[test]
    fn a_slow_apps_panel_blocks_no_other_apps_panels() {
        // Whichever comes first, the other app's panels are there already.
        for (slow, others) in [
            (PREVIEWS_PANEL, NOTES_PANELS.to_vec()),
            (NOTES_PANELS[0], vec![PREVIEWS_PANEL]),
        ] {
            let mut end = Return::new(slow, None);
            assert!(end.windows_done.get());
            assert!(others.iter().all(|t| end.moved().contains(t)));
            assert!(!end.moved().contains(&slow));
            assert!(end.left.borrow().is_none());
            // An app's own panels stay in their order.
            assert!(slow != NOTES_PANELS[0] || !end.moved().contains(&NOTES_PANELS[1]));
            assert!(end.finish().is_empty());
            let moved = end.moved();
            let at = |t| moved.iter().position(|m| *m == t).unwrap();
            assert!(at(NOTES_PANELS[0]) < at(NOTES_PANELS[1]));
            assert_eq!(moved.len(), 6);
        }
    }

    #[test]
    fn an_apps_panels_wait_for_its_last_window_only() {
        let mut end = Return::new(PREVIEW[1], None);
        // Notes is done while Preview's second window still moves.
        assert_eq!(
            end.moved(),
            [PREVIEW[0], NOTES, NOTES_PANELS[0], NOTES_PANELS[1]]
        );
        assert!(!end.windows_done.get());
        assert!(end.finish().is_empty());
        assert_eq!(end.moved()[4..], [PREVIEW[1], PREVIEWS_PANEL]);
    }

    #[test]
    fn gives_what_could_not_move_any_more() {
        // Nothing moves after Notes, whose own panels were on their way.
        let mut end = Return::new(NOTES_PANELS[0], Some(NOTES));
        assert!(end.windows_done.get());
        assert_eq!(end.finish(), [PREVIEW[1], PREVIEWS_PANEL]);
        assert_eq!(end.moved().len(), 4);
    }
}
