//! Whose windows real input may go to while the Red Glow shows on Agent
//! Displays. With no screen of the user's on, macOS moves their windows onto
//! the displays that are left, so sitting on one says nothing about whose a
//! window is: only a record of the session's does.

use super::Stage;
use super::baseline::{gesture_windows, watched};
use crate::mac::{ax, cg, glow_place, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::input_queue::Plan;

pub(crate) const NOT_HELD: &str = "no screen of the user's is on, so real input goes only to windows this session opened, placed or was handed over, and it doesn't hold this one";

/// The session's records a loan's input rests on. None are needed while the
/// glow shows on a screen of the user's.
#[derive(Debug, Default, PartialEq)]
pub(crate) struct Held {
    display: DisplayId,
    lifetime: u64,
    /// Each window's id, with its record's serial.
    records: Vec<(u32, u64)>,
}

impl Held {
    /// What `plan`'s input rests on under the glow as it shows now. Blocking.
    pub(super) fn for_loan(stage: Option<&Stage>, plan: &Plan) -> Result<Self, &'static str> {
        if !glow_place::on_agent_displays() || matches!(plan, Plan::Direct(_)) {
            return Ok(Self::default());
        }
        let stage = stage.ok_or(NOT_HELD)?;
        Self::find(stage, &input_windows(plan, stage.display)).map_err(|_| NOT_HELD)
    }

    /// The records of `targets`, or those of them that are not the
    /// session's. A window attached to one of the session's, as a sheet or a
    /// child window is, goes by that one's record. Blocking.
    pub(crate) fn find(stage: &Stage, targets: &[WindowTarget]) -> Result<Self, Vec<WindowTarget>> {
        Self::find_with(stage, targets, attached_to)
    }

    fn find_with(
        stage: &Stage,
        targets: &[WindowTarget],
        attached_to: impl Fn(WindowTarget) -> Vec<WindowTarget>,
    ) -> Result<Self, Vec<WindowTarget>> {
        let own = |w: &WindowTarget| stage.own.iter().any(|(held, _)| held == w);
        let found = watched(targets, &stage.own, |w| {
            attached_to(w).into_iter().find(own).unwrap_or(w)
        });
        let missing: Vec<WindowTarget> = found
            .iter()
            .filter(|(_, serial)| serial.is_none())
            .map(|&(w, _)| w)
            .collect();
        if !missing.is_empty() {
            return Err(missing);
        }
        Ok(Self {
            display: stage.display,
            lifetime: stage.lifetime.1,
            records: found
                .into_iter()
                .filter_map(|(w, serial)| Some((w.window_id, serial?)))
                .collect(),
        })
    }

    /// Why the next event must not go out: a record ended or changed hands
    /// since. Read right before each event.
    pub(super) fn lapse(&self) -> Option<&'static str> {
        let stands = |&(window, serial): &(u32, u64)| {
            windows::has_record_serial(self.display, self.lifetime, window, serial, None)
        };
        (!self.records.iter().all(stands)).then_some(NOT_HELD)
    }
}

/// The windows `plan`'s input goes to. An open menu names no window it
/// belongs to, so it counts as each one on `display` that may have opened it.
/// Blocking.
pub(crate) fn input_windows(plan: &Plan, display: DisplayId) -> Vec<WindowTarget> {
    let mut targets = gesture_windows(plan).unwrap_or_default();
    if let Plan::Click(click) = plan
        && let Some((menu, _)) = click.menu
    {
        let on_display = windows::on_display(display);
        targets.extend(menu_openers(
            menu,
            on_display.iter().map(|w| w.target),
            cg::is_remote_view_service(menu.pid),
        ));
    }
    targets
}

/// Every window of the menu's own app, or with a menu that a service draws
/// for an app, every window.
fn menu_openers(
    menu: WindowTarget,
    on_display: impl Iterator<Item = WindowTarget>,
    remote: bool,
) -> impl Iterator<Item = WindowTarget> {
    on_display.filter(move |w| remote || w.pid == menu.pid)
}

fn attached_to(window: WindowTarget) -> Vec<WindowTarget> {
    let above = cg::window_ancestors(window.window_id).unwrap_or_default();
    above
        .into_iter()
        .map(|window_id| WindowTarget {
            window_id,
            ..window
        })
        .chain([ax::host_window_target(window)])
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mac::input::Forwarder;
    use crate::model::{DEFAULT_SIZE, Displays, Disposition, Origin, Owner, Rect};
    use agent_screen_model::input_queue::MenuItem;
    use agent_screen_model::menu_press::{MenuPath, MenuStep};

    /// No display in any test has this id, so the published records of
    /// other tests never answer for it.
    const DISPLAY: DisplayId = 90_808;

    const fn window(pid: i32, window_id: u32) -> WindowTarget {
        WindowTarget { pid, window_id }
    }

    /// macOS gives no process an id this high.
    const PLACED: WindowTarget = window(900_040, 908_081);
    const MAIL: WindowTarget = window(900_060, 908_082);

    fn displays() -> Displays<()> {
        let mut displays = Displays::<()>::default();
        add(&mut displays);
        displays
    }

    /// Display `DISPLAY`, with `PLACED` on it.
    fn add(displays: &mut Displays<()>) {
        let owner = Owner {
            session_key: "session".into(),
            client: "Codex".into(),
            title: "Task".into(),
            connection: 1,
        };
        displays.add(DISPLAY, "Task".into(), DEFAULT_SIZE, Some(owner), ());
        displays.claim_on(DISPLAY, PLACED, Origin::Placed, None);
    }

    fn find(
        displays: &Displays<()>,
        targets: &[WindowTarget],
        parent: Option<WindowTarget>,
    ) -> Result<Held, Vec<WindowTarget>> {
        let display = displays.get(DISPLAY).unwrap();
        let stage = Stage::new(display, Forwarder::for_display(DISPLAY));
        Held::find_with(&stage, targets, |_| parent.into_iter().collect())
    }

    #[test]
    fn a_users_window_on_the_display_is_not_the_sessions() {
        let mut displays = displays();
        assert!(find(&displays, &[PLACED], None).is_ok());
        assert_eq!(find(&displays, &[MAIL], None), Err(vec![MAIL]));
        // Neither its app nor its number, nor an agent that names it, makes
        // it one.
        let (sibling, recycled) = (window(PLACED.pid, 3), window(900_061, PLACED.window_id));
        for other in [sibling, recycled] {
            assert_eq!(find(&displays, &[other], None), Err(vec![other]));
        }
        let display = displays.get_mut(DISPLAY).unwrap();
        display.set_disposition(MAIL, Disposition::Keep);
        assert!(display.set_pending_recovery(MAIL.window_id, true));
        assert!(display.settled_serial(MAIL).is_some(), "it has a record");
        assert_eq!(find(&displays, &[MAIL], None), Err(vec![MAIL]));
    }

    #[test]
    fn a_loan_needs_records_only_under_a_glow_on_agent_displays() {
        let _g = crate::mac::armed_hold::TEST_LOCK.lock();
        let displays = displays();
        let display = displays.get(DISPLAY).unwrap();
        let stage = Stage::new(display, Forwarder::for_display(DISPLAY));
        let step = |title: &str| MenuStep::new(vec![title.into()], 0).unwrap();
        let choose = |target| {
            let path = MenuPath::new(false, vec![step("File"), step("New")]).unwrap();
            Plan::MenuItem(MenuItem {
                target,
                area: Rect::new(0.0, 0.0, 1280.0, 800.0),
                app: "App".into(),
                path,
            })
        };
        glow_place::test_pass();
        for stage in [None, Some(&stage)] {
            let none = Held::for_loan(stage, &choose(MAIL));
            assert_eq!(none, Ok(Held::default()), "as with a screen of the user's");
        }
        glow_place::test_agents_alone();
        assert_eq!(Held::for_loan(Some(&stage), &choose(MAIL)), Err(NOT_HELD));
        assert_eq!(Held::for_loan(None, &choose(PLACED)), Err(NOT_HELD));
        let held = Held::for_loan(Some(&stage), &choose(PLACED)).unwrap();
        assert_eq!(held.records.len(), 1);
    }

    #[test]
    fn both_ends_of_a_drag_must_be_the_sessions() {
        let displays = displays();
        for ends in [[PLACED, MAIL], [MAIL, PLACED]] {
            assert_eq!(find(&displays, &ends, None), Err(vec![MAIL]));
        }
    }

    #[test]
    fn a_child_window_goes_by_the_window_it_is_attached_to() {
        let displays = displays();
        let child = window(PLACED.pid, 4);
        assert_eq!(
            find(&displays, &[child], Some(PLACED)),
            find(&displays, &[PLACED], None)
        );
        let of_users = Some(window(PLACED.pid, 5));
        assert_eq!(find(&displays, &[child], of_users), Err(vec![child]));
    }

    #[test]
    fn a_menu_counts_as_each_window_that_may_have_opened_it() {
        let menu = window(PLACED.pid, 100);
        let sibling = window(PLACED.pid, 6);
        let openers = |on: &[WindowTarget], remote| -> Vec<WindowTarget> {
            menu_openers(menu, on.iter().copied(), remote).collect()
        };
        assert_eq!(openers(&[PLACED, MAIL], false), [PLACED]);
        assert_eq!(openers(&[PLACED, sibling], false), [PLACED, sibling]);
        assert_eq!(openers(&[PLACED, MAIL], true), [PLACED, MAIL]);
    }

    #[test]
    fn a_record_that_ends_or_changes_hands_stops_the_next_event() {
        type Change = fn(&mut Displays<()>);
        let changes: [(&str, Change); 4] = [
            ("closed", |d| d.forget_on(DISPLAY, PLACED.window_id)),
            ("taken back", |d| {
                d.give_back(DISPLAY, PLACED);
            }),
            ("recorded again", |d| {
                d.claim_on(DISPLAY, PLACED, Origin::Placed, None);
            }),
            ("the display's number used again", |d| {
                d.list.clear();
                add(d);
            }),
        ];
        for (why, change) in changes {
            let mut displays = displays();
            let held = find(&displays, &[PLACED], None).unwrap();
            let sink = windows::record_serials_handle();
            let publish = |d: &Displays<()>| {
                let mut records = sink.write().unwrap();
                records.retain(|&(id, _), _| id != DISPLAY);
                records.extend(d.recorded_serials());
            };
            publish(&displays);
            assert_eq!(held.lapse(), None, "{why}: before");
            change(&mut displays);
            publish(&displays);
            assert_eq!(held.lapse(), Some(NOT_HELD), "{why}");
        }
        assert_eq!(Held::default().lapse(), None, "with a screen of the user's");
    }
}
