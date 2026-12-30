//! Whose windows real input may go to while the Red Glow shows on Agent
//! Displays. With no screen of the user's on, macOS moves their windows onto
//! the displays that are left, so sitting on one says nothing about whose a
//! window is: only a record of the session's does.

use super::Stage;
use super::baseline::{gesture_windows, watched};
use crate::mac::{ax, cg, glow_place, windows};
use crate::model::{DisplayId, WindowTarget};
use agent_screen_model::input_queue::Plan;

const NOT_HELD: &str = "no screen of the user's is on, so real input goes only to windows this session opened or the user handed over, and to a menu this approval's last real click opened from one; nothing shows that this window is one";

/// The session's records a loan's input rests on. None are needed while the
/// glow shows on a screen of the user's.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Held {
    display: DisplayId,
    lifetime: u64,
    /// Each window's id, with its record's serial.
    records: Vec<(u32, u64)>,
}

/// A menu a real press opened, with the records that press rested on. It
/// names no window it belongs to, and the user's windows of the same app
/// open their own.
#[derive(Clone, Debug)]
pub(crate) struct OpenedMenu {
    pub(super) window: WindowTarget,
    pub(super) opener: Held,
}

/// The menu the last real press opened, with that press's grant. Apps use a
/// menu's window again, so it counts only until that grant ends or more
/// input goes to its display.
#[derive(Default)]
pub(crate) struct LastMenu(Option<(u64, OpenedMenu)>);

impl LastMenu {
    pub(crate) fn opened(&mut self, grant: u64, menu: OpenedMenu) {
        self.0 = Some((grant, menu));
    }

    pub(crate) fn input_sent(&mut self, display: DisplayId) {
        self.0.take_if(|(_, menu)| menu.opener.display == display);
    }

    pub(crate) fn in_grant(&self, grant: Option<u64>) -> Option<OpenedMenu> {
        let (opened_in, menu) = self.0.as_ref()?;
        (grant == Some(*opened_in)).then(|| menu.clone())
    }
}

impl Held {
    /// What `plan`'s input rests on under the glow as it shows now. Blocking.
    pub(super) fn for_loan(stage: Option<&Stage>, plan: &Plan) -> Result<Self, &'static str> {
        if !glow_place::on_agent_displays() || matches!(plan, Plan::Direct(_)) {
            return Ok(Self::default());
        }
        Self::for_plan(stage, plan)
    }

    /// The session's records that `plan`'s input rests on, when each window
    /// it goes to has one. A window attached to one of the session's, as a
    /// sheet or a child window is, goes by that one's record, and a menu by
    /// the records of the press that opened it. Blocking.
    pub(crate) fn for_plan(stage: Option<&Stage>, plan: &Plan) -> Result<Self, &'static str> {
        stage
            .and_then(|stage| Self::find(stage, plan, attached_to))
            .ok_or(NOT_HELD)
    }

    fn find(
        stage: &Stage,
        plan: &Plan,
        attached_to: impl Fn(WindowTarget) -> Vec<WindowTarget>,
    ) -> Option<Self> {
        let recorded = Self::recorded(stage, &gesture_windows(plan)?, attached_to);
        let Plan::Click(click) = plan else {
            return recorded;
        };
        // The click's own window comes forward first, so a menu must be
        // that one's.
        recorded.filter(|held| {
            click
                .menu
                .is_none_or(|(menu, _)| stage.opened_from(menu) == Some(held))
        })
    }

    fn recorded(
        stage: &Stage,
        targets: &[WindowTarget],
        attached_to: impl Fn(WindowTarget) -> Vec<WindowTarget>,
    ) -> Option<Self> {
        let own = |w: &WindowTarget| stage.own.iter().any(|(held, _)| held == w);
        let records = watched(targets, &stage.own, |w| {
            attached_to(w).into_iter().find(own).unwrap_or(w)
        });
        Some(Self {
            display: stage.display,
            lifetime: stage.lifetime.1,
            records: records
                .into_iter()
                .map(|(w, serial)| Some((w.window_id, serial?)))
                .collect::<Option<_>>()?,
        })
    }

    /// Whether the input rests on any record.
    pub(super) fn binds(&self) -> bool {
        !self.records.is_empty()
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

impl Stage {
    /// The records menu `window` was opened from, while all of them stand.
    fn opened_from(&self, window: WindowTarget) -> Option<&Held> {
        let menu = self.menu.as_ref().filter(|menu| menu.window == window)?;
        let stands = |&(id, serial): &(u32, u64)| {
            let own = |(w, now): &(WindowTarget, u64)| w.window_id == id && *now == serial;
            self.own.iter().any(own)
        };
        let Held {
            display,
            lifetime,
            records,
        } = &menu.opener;
        (*display == self.display && *lifetime == self.lifetime.1 && records.iter().all(stands))
            .then_some(&menu.opener)
    }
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
    use crate::model::{DEFAULT_SIZE, Displays, Origin, Owner, Rect};
    use agent_screen_model::access::Authority;
    use agent_screen_model::input_queue::{Click, Drag, MenuItem};
    use agent_screen_model::menu_press::{MenuPath, MenuStep};
    use agent_screen_model::real_click::{self, Button};

    /// No display in any test has this id, so the published records of
    /// other tests never answer for it.
    const DISPLAY: DisplayId = 90_808;
    const AREA: Rect = Rect::new(0.0, 0.0, 1280.0, 800.0);

    const fn window(pid: i32, window_id: u32) -> WindowTarget {
        WindowTarget { pid, window_id }
    }

    /// macOS gives no process an id this high.
    const HANDED: WindowTarget = window(900_040, 908_081);
    /// The user's, beside `HANDED` in the same app.
    const SIBLING: WindowTarget = window(HANDED.pid, 908_083);
    const MAIL: WindowTarget = window(900_060, 908_082);
    const MENU: WindowTarget = window(HANDED.pid, 908_090);

    fn displays() -> Displays<()> {
        let mut displays = Displays::<()>::default();
        add(&mut displays);
        displays
    }

    /// Display `DISPLAY`, with `HANDED` on it.
    fn add(displays: &mut Displays<()>) {
        let owner = Owner {
            session_key: "session".into(),
            client: "Codex".into(),
            title: "Task".into(),
            connection: 1,
        };
        displays.add(DISPLAY, "Task".into(), DEFAULT_SIZE, Some(owner), ());
        let handed = displays.hand_over(DISPLAY, HANDED, &Authority::User, None);
        assert!(displays.commit_hand_over(DISPLAY, &handed.unwrap(), None));
    }

    fn stage(displays: &Displays<()>, menu: Option<OpenedMenu>) -> Stage {
        let display = displays.get(DISPLAY).unwrap();
        Stage::new(display, Forwarder::for_display(DISPLAY), menu)
    }

    fn click(target: WindowTarget, menu: Option<WindowTarget>) -> Plan {
        Plan::Click(Click {
            target,
            frame: AREA,
            menu: menu.map(|menu| (menu, AREA)),
            ax_pid: 0,
            area: AREA,
            at: (0.0, 0.0),
            click: real_click::Click {
                button: Button::Left,
                count: 1,
            },
            flags: 0,
            app: "App".into(),
            title: None,
            region: AREA,
            look: Vec::new(),
            element: None,
            named: None,
            asked_ms: 0,
            aim: None,
        })
    }

    fn drag(target: WindowTarget, drop: WindowTarget) -> Plan {
        Plan::Drag(Drag {
            target,
            frame: AREA,
            drop,
            drop_frame: AREA,
            from_pid: 0,
            to_pid: 0,
            area: AREA,
            from: (0.0, 0.0),
            to: (0.0, 0.0),
            flags: 0,
            aim: None,
        })
    }

    fn choose(target: WindowTarget) -> Plan {
        let step = |title: &str| MenuStep::new(vec![title.into()], 0).unwrap();
        Plan::MenuItem(MenuItem {
            target,
            area: AREA,
            app: "App".into(),
            path: MenuPath::new(false, vec![step("File"), step("New")]).unwrap(),
        })
    }

    fn find(displays: &Displays<()>, plan: &Plan) -> Option<Held> {
        Held::find(&stage(displays, None), plan, |_| Vec::new())
    }

    /// The menu a real click on `opener` left open.
    fn opened(displays: &Displays<()>, window: WindowTarget, opener: WindowTarget) -> OpenedMenu {
        let opener = find(displays, &click(opener, None)).unwrap();
        OpenedMenu { window, opener }
    }

    #[test]
    fn a_users_window_on_the_display_is_not_the_sessions() {
        let mut displays = displays();
        for plan in [click(HANDED, None), choose(HANDED), drag(HANDED, HANDED)] {
            assert!(find(&displays, &plan).is_some(), "{plan:?}");
        }
        let recycled = window(900_061, HANDED.window_id);
        for users in [MAIL, SIBLING, recycled] {
            for plan in [
                click(users, None),
                choose(users),
                drag(HANDED, users),
                drag(users, HANDED),
            ] {
                assert_eq!(find(&displays, &plan), None, "{plan:?}");
            }
        }
        // The session placed it: its record is there, and proves nothing.
        displays.claim_on(DISPLAY, SIBLING, Origin::Placed, None);
        let display = displays.get(DISPLAY).unwrap();
        assert!(display.settled_serial(SIBLING).is_some());
        assert_eq!(find(&displays, &click(SIBLING, None)), None);
    }

    #[test]
    fn a_loan_needs_records_only_under_a_glow_on_agent_displays() {
        let _g = crate::mac::armed_hold::TEST_LOCK.lock();
        let displays = displays();
        let stage = stage(&displays, None);
        glow_place::test_pass();
        for stage in [None, Some(&stage)] {
            let none = Held::for_loan(stage, &choose(MAIL));
            assert_eq!(none, Ok(Held::default()), "as with a screen of the user's");
        }
        glow_place::test_agents_alone();
        assert_eq!(Held::for_loan(Some(&stage), &choose(MAIL)), Err(NOT_HELD));
        assert_eq!(Held::for_loan(None, &choose(HANDED)), Err(NOT_HELD));
        let held = Held::for_loan(Some(&stage), &choose(HANDED)).unwrap();
        assert_eq!(held.records.len(), 1);
    }

    #[test]
    fn a_child_window_goes_by_the_window_it_is_attached_to() {
        let displays = displays();
        let child = click(window(HANDED.pid, 4), None);
        let find = |parent| Held::find(&stage(&displays, None), &child, |_| vec![parent]);
        assert_eq!(find(HANDED), self::find(&displays, &click(HANDED, None)));
        assert!(find(HANDED).is_some());
        assert_eq!(find(SIBLING), None);
    }

    /// The user's window of the same app stands beside the session's.
    #[test]
    fn a_menu_goes_by_the_real_click_that_opened_it() {
        let displays = displays();
        let find = |menu: Option<OpenedMenu>, plan: &Plan| {
            Held::find(&stage(&displays, menu), plan, |_| Vec::new())
        };
        let ours = || Some(opened(&displays, MENU, HANDED));
        let choose = click(HANDED, Some(MENU));
        let opener = find(None, &click(HANDED, None));
        assert!(opener.is_some());
        assert_eq!(find(ours(), &choose), opener);
        // A press on a window at a window's level is no press in a menu.
        assert_eq!(find(ours(), &click(MENU, None)), None);

        assert_eq!(find(None, &choose), None, "no real click opened it");
        assert_eq!(find(None, &click(MENU, None)), None);
        let theirs = window(HANDED.pid, 908_091);
        assert_eq!(find(ours(), &click(HANDED, Some(theirs))), None);
        assert_eq!(find(ours(), &click(theirs, None)), None);
        assert_eq!(find(ours(), &click(SIBLING, Some(MENU))), None);
        assert_eq!(find(ours(), &click(SIBLING, None)), None);
    }

    #[test]
    fn a_menu_counts_only_in_its_grant_and_until_more_input() {
        let displays = displays();
        let mut last = LastMenu::default();
        assert!(last.in_grant(Some(1)).is_none());
        last.opened(1, opened(&displays, MENU, HANDED));
        last.input_sent(DISPLAY + 1);
        let bound = last.in_grant(Some(1)).unwrap();
        assert_eq!(bound.window, MENU);
        for other in [None, Some(2)] {
            assert!(last.in_grant(other).is_none(), "{other:?}");
        }
        last.input_sent(DISPLAY);
        assert!(last.in_grant(Some(1)).is_none());
    }

    #[test]
    fn a_menu_is_no_longer_the_sessions_once_its_opener_is_not() {
        type Change = fn(&mut Displays<()>);
        let changes: [(&str, Change); 5] = [
            ("closed", |d| d.forget_on(DISPLAY, HANDED.window_id)),
            ("taken back", |d| {
                d.give_back(DISPLAY, HANDED);
            }),
            ("recorded again", |d| {
                d.claim_on(DISPLAY, HANDED, Origin::HandedOver, None);
            }),
            ("the display's number used again", |d| {
                d.list.clear();
                add(d);
            }),
            ("the user's after all", |d| {
                d.get_mut(DISPLAY).unwrap().forget(HANDED.window_id);
                d.claim_on(DISPLAY, HANDED, Origin::Launched, None);
                d.prove_opened(DISPLAY, &[HANDED]);
                d.mark_user_made(DISPLAY, [HANDED.window_id]);
            }),
        ];
        for (why, change) in changes {
            let mut displays = displays();
            let menu = opened(&displays, MENU, HANDED);
            change(&mut displays);
            let stage = stage(&displays, Some(menu));
            let choose = click(HANDED, Some(MENU));
            assert_eq!(Held::find(&stage, &choose, |_| Vec::new()), None, "{why}");
        }
        // One opened under the glow of a user's screen rests on nothing.
        let displays = displays();
        let menu = OpenedMenu {
            window: MENU,
            opener: Held::default(),
        };
        let stage = stage(&displays, Some(menu));
        let choose = click(HANDED, Some(MENU));
        assert_eq!(Held::find(&stage, &choose, |_| Vec::new()), None);
    }

    #[test]
    fn a_record_that_ends_or_changes_hands_stops_the_next_event() {
        type Change = fn(&mut Displays<()>);
        let changes: [(&str, Change); 5] = [
            ("closed", |d| d.forget_on(DISPLAY, HANDED.window_id)),
            ("taken back", |d| {
                d.give_back(DISPLAY, HANDED);
            }),
            ("recorded again", |d| {
                d.claim_on(DISPLAY, HANDED, Origin::Placed, None);
            }),
            ("the display's number used again", |d| {
                d.list.clear();
                add(d);
            }),
            ("the user's after all", |d| {
                d.mark_user_made(DISPLAY, [SIBLING.window_id]);
            }),
        ];
        for (why, change) in changes {
            let mut displays = displays();
            displays.claim_on(DISPLAY, SIBLING, Origin::Launched, None);
            displays.prove_opened(DISPLAY, &[SIBLING]);
            let held = find(&displays, &drag(HANDED, SIBLING)).unwrap();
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
