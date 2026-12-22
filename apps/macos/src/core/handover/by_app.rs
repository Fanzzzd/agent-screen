//! The order the windows of an ended display return in: each app's own
//! windows one after the other, then its Open and Save panels, and the apps
//! beside each other, so none holds up another (#700).

use crate::model::WindowTarget;
use futures::FutureExt as _;
use futures::future::join_all;
use std::cell::{Cell, RefCell};

/// Move each app's `windows` in turn, and its `panels` once the last of them
/// has, whatever other apps' still do. `windows_done` runs after the last of
/// all `windows`. `move_window` says whether windows can still move, and
/// `move_panels` gives those of an app that no longer could. Gives all that
/// didn't move for that.
pub(super) async fn run(
    windows: &[WindowTarget],
    panels: &[WindowTarget],
    move_window: impl AsyncFn(WindowTarget) -> bool,
    windows_done: impl FnOnce(),
    move_panels: impl AsyncFn(Vec<WindowTarget>) -> Vec<WindowTarget>,
) -> Vec<WindowTarget> {
    let mut pids: Vec<i32> = Vec::new();
    for target in windows.iter().chain(panels) {
        if !pids.contains(&target.pid) {
            pids.push(target.pid);
        }
    }
    let of = |targets: &[WindowTarget], pid| -> Vec<WindowTarget> {
        targets.iter().copied().filter(|t| t.pid == pid).collect()
    };
    let moving = Cell::new(pids.len());
    let windows_done = RefCell::new(Some(windows_done));
    let app = async |pid: i32| {
        let mut left = Vec::new();
        for window in of(windows, pid) {
            // Once none can move, the app's later ones stay too.
            if !left.is_empty() || !move_window(window).await {
                left.push(window);
            }
        }
        moving.set(moving.get() - 1);
        if moving.get() == 0
            && let Some(done) = windows_done.take()
        {
            done();
        }
        let panels = of(panels, pid);
        if left.is_empty() && !panels.is_empty() {
            return move_panels(panels).await;
        }
        left.extend(panels);
        left
    };
    let left = join_all(pids.iter().map(|&pid| app(pid).boxed_local())).await;
    left.into_iter().flatten().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::channel::oneshot;
    use futures::executor::LocalPool;
    use futures::task::LocalSpawnExt as _;
    use std::rc::Rc;

    const fn window(pid: i32, window_id: u32) -> WindowTarget {
        WindowTarget { pid, window_id }
    }

    const PREVIEW: [WindowTarget; 2] = [window(50, 100), window(50, 102)];
    const PREVIEWS_PANEL: WindowTarget = window(50, 101);
    const NOTES: WindowTarget = window(60, 200);
    const NOTES_PANELS: [WindowTarget; 2] = [window(60, 201), window(60, 202)];

    /// One return of `WINDOWS` and the panels, whose move of `slow` ends when
    /// `finish` is sent, and whose app of `last` can't go on after that.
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
                            let over = |last: WindowTarget| {
                                last.pid == target.pid && moved.borrow().contains(&last)
                            };
                            if last.is_some_and(over) {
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
    fn a_slow_window_blocks_only_its_own_app() {
        let notes = [NOTES, NOTES_PANELS[0], NOTES_PANELS[1]];
        for (slow, before) in [(PREVIEW[0], 0), (PREVIEW[1], 1)] {
            let mut end = Return::new(slow, None);
            // Notes is done, its panels too, while Preview's window moves.
            let moved = end.moved();
            assert!(notes.iter().all(|t| moved.contains(t)));
            assert_eq!(moved.len(), notes.len() + before);
            assert!(!end.windows_done.get());
            assert!(end.left.borrow().is_none());
            assert!(end.finish().is_empty());
            assert!(end.windows_done.get());
            // Preview's own keep their order, the panel last.
            let mut moved = end.moved();
            moved.retain(|t| t.pid == PREVIEW[0].pid);
            assert_eq!(moved, [PREVIEW[0], PREVIEW[1], PREVIEWS_PANEL]);
        }
    }

    #[test]
    fn gives_what_could_not_move_any_more() {
        // Nothing moves after Preview's first window, but Notes' own is on
        // its way already.
        let mut end = Return::new(NOTES, Some(PREVIEW[0]));
        assert_eq!(end.moved(), [PREVIEW[0]]);
        assert!(!end.windows_done.get());
        assert_eq!(end.finish(), [PREVIEW[1], PREVIEWS_PANEL]);
        assert!(end.windows_done.get());
        assert_eq!(
            end.moved(),
            [PREVIEW[0], NOTES, NOTES_PANELS[0], NOTES_PANELS[1]]
        );
    }
}
