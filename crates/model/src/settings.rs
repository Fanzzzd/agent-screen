//! The Settings window's rules: its panes, what needs the user, the
//! sidebar's marks, the order of the client list, the first-launch wizard,
//! and the one inline confirmation open at a time. The app draws them.

#[cfg(not(test))]
use crate::prelude::*;
/// A page of Settings, in sidebar order; ⌘1 to ⌘7 select them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum Pane {
    #[default]
    Overview,
    Permissions,
    Autonomy,
    Agents,
    Displays,
    /// App Notes (ADR 0037).
    AppNotes,
    Updates,
}

impl Pane {
    pub const ALL: [Self; 7] = [
        Self::Overview,
        Self::Permissions,
        Self::Autonomy,
        Self::Agents,
        Self::Displays,
        Self::AppNotes,
        Self::Updates,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Overview => "overview",
            Self::Permissions => "permissions",
            Self::Autonomy => "autonomy",
            Self::Agents => "agents",
            Self::Displays => "displays",
            Self::AppNotes => "app-notes",
            Self::Updates => "updates",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == name)
    }

    /// The pane ⌘`n` selects, 1 to 7.
    pub fn numbered(n: usize) -> Option<Self> {
        n.checked_sub(1).and_then(|i| Self::ALL.get(i).copied())
    }

    /// The pane above or below, as ↑ and ↓ move in the sidebar; the ends
    /// stay put.
    #[must_use]
    pub fn step(self, down: bool) -> Self {
        let i = Self::ALL.iter().position(|p| *p == self).unwrap_or(0);
        let j = if down {
            (i + 1).min(Self::ALL.len() - 1)
        } else {
            i.saturating_sub(1)
        };
        Self::ALL[j]
    }
}

/// A client's state as its row says it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pill {
    /// Configured, and one of its sessions loaded the tools in this run
    /// or the last day.
    Live,
    Configured,
    /// The entry runs a copy of Agent Screen that is gone or elsewhere.
    Stale,
    NotConnected,
    /// The config can't be read; Agent Screen leaves it alone.
    Invalid,
}

impl Pill {
    /// Its row needs a fix before its switch means anything.
    pub fn broken(self) -> bool {
        matches!(self, Self::Stale | Self::Invalid)
    }

    pub fn connected(self) -> bool {
        matches!(self, Self::Live | Self::Configured)
    }

    /// Connect All Detected connects it.
    pub fn pending(self) -> bool {
        matches!(self, Self::NotConnected | Self::Stale)
    }

    fn rank(self) -> usize {
        match self {
            Self::Live => 0,
            Self::Configured => 1,
            Self::Stale | Self::Invalid => 2,
            Self::NotConnected => 3,
        }
    }
}

/// The client list's order, fixed the first time a client is seen while
/// the window is open, so flipping a switch never moves a row.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientOrder(Vec<String>);

impl ClientOrder {
    /// Places the clients not placed yet after the others: live, then
    /// configured, then broken, then not connected, each as listed.
    pub fn settle(&mut self, rows: &[(&str, Pill)]) {
        let mut new: Vec<(usize, usize, &str)> = rows
            .iter()
            .enumerate()
            .filter(|(_, (id, _))| !self.0.iter().any(|o| o == id))
            .map(|(i, (id, pill))| (pill.rank(), i, *id))
            .collect();
        new.sort_unstable();
        self.0
            .extend(new.into_iter().map(|(_, _, id)| id.to_string()));
    }

    fn position(&self, id: &str) -> usize {
        self.0.iter().position(|o| o == id).unwrap_or(usize::MAX)
    }
}

/// The client list's two groups, as indexes into the rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClientGroups {
    /// Needs Fixing: unreadable configs, then old paths.
    pub fixing: Vec<usize>,
    /// The rest, in the window's fixed order.
    pub listed: Vec<usize>,
}

pub fn groups(rows: &[(&str, Pill)], order: &ClientOrder) -> ClientGroups {
    let mut fixing: Vec<usize> = (0..rows.len()).filter(|&i| rows[i].1.broken()).collect();
    fixing.sort_by_key(|&i| (rows[i].1 != Pill::Invalid, i));
    let mut listed: Vec<usize> = (0..rows.len()).filter(|&i| !rows[i].1.broken()).collect();
    listed.sort_by_key(|&i| (order.position(rows[i].0), i));
    ClientGroups { fixing, listed }
}

/// What Connect All Detected would connect.
pub fn pending(rows: &[(&str, Pill)]) -> usize {
    rows.iter().filter(|(_, p)| p.pending()).count()
}

/// What Settings knows of the Mac, for Needs You and the sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent facts about the Mac's grants"
)]
pub struct Facts {
    /// macOS refuses Agent Screen's notifications.
    pub notifications_denied: bool,
    /// `AeroSpace` runs, could ignore Agent Displays and doesn't.
    pub aerospace_unset: bool,
    /// One of the user's `AeroSpace` workspaces is pinned to a monitor
    /// number an Agent Display took.
    pub aerospace_pinned: bool,
    /// The user's own side is the side Universal Control links a Mac on.
    pub park_conflict: bool,
    /// The `ColorSync` helper is another version's.
    pub colorsync_outdated: bool,
    /// Setting up the `ColorSync` helper failed.
    pub colorsync_failed: bool,
    /// No restrictions is on.
    pub unrestricted: bool,
}

/// A row of Needs You: a fault, a conflict or a denial, never an option
/// left off. Each belongs to one pane, where its full row is.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    /// A client row, by index, whose config is unreadable or runs an old
    /// copy.
    Client(usize),
    Notifications,
    AeroSpace,
    Park,
    ColorSync,
}

impl Attention {
    pub fn pane(&self) -> Pane {
        match self {
            Self::Client(_) => Pane::Agents,
            Self::Notifications => Pane::Permissions,
            Self::AeroSpace | Self::Park | Self::ColorSync => Pane::Displays,
        }
    }

    /// The id of its row in its pane, which a click scrolls to and
    /// highlights.
    pub fn row(&self, rows: &[(&str, Pill)]) -> String {
        match self {
            Self::Client(i) => client_row(rows.get(*i).map_or("", |r| r.0)),
            Self::Notifications => "notifications".into(),
            Self::AeroSpace => "aerospace".into(),
            Self::Park => "park".into(),
            Self::ColorSync => "colorsync".into(),
        }
    }
}

/// A client's row id.
pub fn client_row(id: &str) -> String {
    format!("client-{id}")
}

/// Needs You, top to bottom: broken clients, then notifications, then
/// Agent Displays' conflicts.
pub fn attention(facts: &Facts, rows: &[(&str, Pill)]) -> Vec<Attention> {
    let mut out: Vec<Attention> = groups(rows, &ClientOrder::default())
        .fixing
        .into_iter()
        .map(Attention::Client)
        .collect();
    if facts.notifications_denied {
        out.push(Attention::Notifications);
    }
    if facts.aerospace_pinned || facts.aerospace_unset {
        out.push(Attention::AeroSpace);
    }
    if facts.park_conflict {
        out.push(Attention::Park);
    }
    if facts.colorsync_outdated || facts.colorsync_failed {
        out.push(Attention::ColorSync);
    }
    out
}

/// What the sidebar shows beside a pane's name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    None,
    /// Something there needs the user.
    Orange,
    /// A dangerous option is on.
    Red,
    /// That many clients need a fix.
    Count(usize),
}

pub fn mark(pane: Pane, facts: &Facts, rows: &[(&str, Pill)]) -> Mark {
    match pane {
        Pane::Permissions if facts.notifications_denied => Mark::Orange,
        Pane::Autonomy if facts.unrestricted => Mark::Red,
        Pane::Agents => match rows.iter().filter(|(_, p)| p.broken()).count() {
            0 => Mark::None,
            n => Mark::Count(n),
        },
        Pane::Displays
            if attention(facts, &[])
                .iter()
                .any(|a| a.pane() == Pane::Displays) =>
        {
            Mark::Orange
        }
        _ => Mark::None,
    }
}

/// An inline confirmation; Settings shows at most one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Confirm {
    Yolo,
    UserDisplays,
    Unrestricted,
    Reset,
    Restart,
}

impl Confirm {
    /// The pane it shows in.
    pub fn pane(self) -> Pane {
        match self {
            Self::Yolo | Self::UserDisplays | Self::Unrestricted => Pane::Autonomy,
            Self::Reset => Pane::Permissions,
            Self::Restart => Pane::Updates,
        }
    }
}

/// A risky switch pressed: on turns it off at once, off asks first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskyPress {
    TurnOff,
    Ask,
}

pub fn press_risky(on: bool) -> RiskyPress {
    if on {
        RiskyPress::TurnOff
    } else {
        RiskyPress::Ask
    }
}

/// What Escape does in Settings: an open confirmation closes first.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escape {
    CloseConfirm,
    CloseWindow,
}

pub fn escape(confirm_open: bool) -> Escape {
    if confirm_open {
        Escape::CloseConfirm
    } else {
        Escape::CloseWindow
    }
}

/// The first-launch wizard, in place of the sidebar: Turn On Permissions,
/// Connect an Agent, Try It. It lives in memory for one opening.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wizard {
    /// The step the user went to, 1 to 3.
    pub step: u8,
    /// Set up before (a client configured, or an agent loaded the tools):
    /// Done after the permissions ends the wizard.
    pub returning: bool,
}

/// What the wizard's main button does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    /// To the next step; greyed out until it may.
    Continue { enabled: bool },
    /// Ends the wizard; blue once it is the next thing to do.
    Done { enabled: bool },
    /// Ends the wizard before the test prompt ran.
    OpenSettings,
}

/// Whether the user set Agent Screen up before.
pub fn returning(connected: usize, loaded_before: bool) -> bool {
    connected > 0 || loaded_before
}

/// Whether Wizard Step 1 should surface the `Reset Permissions…` link.
/// Hidden on a clean first install so new users see only the grant actions;
/// appears automatically once the user is returning, previously had a now-
/// missing permission, hit a stuck grant, or already opened a reset prompt.
#[expect(
    clippy::fn_params_excessive_bools,
    reason = "public API: each flag is one independent fact"
)]
pub fn show_wizard_reset(
    returning: bool,
    had_missing_before: bool,
    stuck: bool,
    reset_open: bool,
) -> bool {
    returning || had_missing_before || stuck || reset_open
}

impl Wizard {
    pub fn open(returning: bool) -> Self {
        Self { step: 1, returning }
    }

    /// Clients read after it opened, while permissions still miss, can
    /// show the user set up before.
    pub fn learn(&mut self, ready: bool, connected: usize) {
        if !ready && self.step == 1 && connected > 0 {
            self.returning = true;
        }
    }

    /// The step shown: permissions until they are ready and the user
    /// pressed Continue, and only them for a returning user.
    pub fn current(&self, ready: bool) -> u8 {
        if !ready || self.returning {
            1
        } else {
            self.step.clamp(1, 3)
        }
    }

    /// Greyed out: its prerequisites aren't met. The open step never is.
    pub fn locked(&self, n: u8, ready: bool, connected: usize) -> bool {
        !self.returning
            && n != self.current(ready)
            && ((n >= 2 && !ready) || (n == 3 && connected == 0))
    }

    /// Shows a check.
    pub fn finished(&self, n: u8, ready: bool, connected: usize, prompt_done: bool) -> bool {
        let current = self.current(ready);
        current != n
            && match n {
                1 => ready,
                2 => connected > 0 && (current > 2 || self.returning),
                3 => prompt_done,
                _ => false,
            }
    }

    /// A click on the step in the rail goes there.
    pub fn can_go(&self, n: u8, ready: bool, connected: usize) -> bool {
        !self.returning && !self.locked(n, ready, connected)
    }

    pub fn go(&mut self, n: u8, ready: bool, connected: usize) {
        if self.can_go(n, ready, connected) {
            self.step = n;
        }
    }

    pub fn primary(&self, ready: bool, connected: usize, prompt_done: bool) -> Primary {
        match self.current(ready) {
            1 if self.returning => Primary::Done { enabled: ready },
            1 => Primary::Continue { enabled: ready },
            2 => Primary::Continue {
                enabled: connected > 0,
            },
            _ if prompt_done => Primary::Done { enabled: true },
            _ => Primary::OpenSettings,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED: [(&str, Pill); 7] = [
        ("claude-code", Pill::Live),
        ("codex", Pill::Configured),
        ("claude-desktop", Pill::Configured),
        ("cursor", Pill::Stale),
        ("zed", Pill::Invalid),
        ("gemini-cli", Pill::NotConnected),
        ("opencode", Pill::NotConnected),
    ];

    #[test]
    fn panes_round_trip_and_step_within_the_ends() {
        for pane in Pane::ALL {
            assert_eq!(Pane::parse(pane.as_str()), Some(pane));
        }
        assert_eq!(Pane::numbered(1), Some(Pane::Overview));
        assert_eq!(Pane::numbered(6), Some(Pane::AppNotes));
        assert_eq!(Pane::numbered(7), Some(Pane::Updates));
        assert_eq!(Pane::numbered(0), None);
        assert_eq!(Pane::numbered(8), None);
        assert_eq!(Pane::Overview.step(false), Pane::Overview);
        assert_eq!(Pane::Overview.step(true), Pane::Permissions);
        assert_eq!(Pane::Updates.step(true), Pane::Updates);
    }

    #[test]
    fn broken_clients_go_first_unreadable_before_old_paths() {
        let mut order = ClientOrder::default();
        order.settle(&MIXED);
        let g = groups(&MIXED, &order);
        assert_eq!(g.fixing, vec![4, 3]);
        assert_eq!(g.listed, vec![0, 1, 2, 5, 6]);
        assert_eq!(pending(&MIXED), 3);
    }

    #[test]
    fn the_list_keeps_its_order_while_the_window_is_open() {
        let rows = [
            ("a", Pill::NotConnected),
            ("b", Pill::Configured),
            ("c", Pill::Live),
        ];
        let mut order = ClientOrder::default();
        order.settle(&rows);
        assert_eq!(groups(&rows, &order).listed, vec![2, 1, 0]);
        // Connecting a and disconnecting c moves nothing.
        let flipped = [
            ("a", Pill::Configured),
            ("b", Pill::Configured),
            ("c", Pill::NotConnected),
        ];
        order.settle(&flipped);
        assert_eq!(groups(&flipped, &order).listed, vec![2, 1, 0]);
        // A fixed broken row joins the list where its rank put it, and a
        // client found later goes last.
        let later = [
            ("a", Pill::Configured),
            ("d", Pill::Live),
            ("c", Pill::NotConnected),
        ];
        order.settle(&later);
        assert_eq!(groups(&later, &order).listed, vec![2, 0, 1]);
    }

    #[test]
    fn needs_you_lists_faults_only_in_order() {
        assert!(attention(&Facts::default(), &[("a", Pill::NotConnected)]).is_empty());
        let facts = Facts {
            notifications_denied: true,
            aerospace_pinned: true,
            park_conflict: true,
            colorsync_failed: true,
            ..Facts::default()
        };
        let all = attention(&facts, &MIXED);
        assert_eq!(
            all,
            vec![
                Attention::Client(4),
                Attention::Client(3),
                Attention::Notifications,
                Attention::AeroSpace,
                Attention::Park,
                Attention::ColorSync,
            ]
        );
        assert_eq!(all[0].pane(), Pane::Agents);
        assert_eq!(all[0].row(&MIXED), "client-zed");
        assert_eq!(all[2].pane(), Pane::Permissions);
        assert_eq!(all[5].row(&MIXED), "colorsync");
        // An outdated helper counts; a missing one is an option.
        let outdated = Facts {
            colorsync_outdated: true,
            ..Facts::default()
        };
        assert_eq!(attention(&outdated, &[]), vec![Attention::ColorSync]);
    }

    #[test]
    fn the_sidebar_marks_only_the_pane_a_fault_belongs_to() {
        let none = Facts::default();
        for pane in Pane::ALL {
            let rows = [("a", Pill::Live)];
            assert_eq!(mark(pane, &none, &rows), Mark::None, "{pane:?}");
        }
        assert_eq!(mark(Pane::Agents, &none, &MIXED), Mark::Count(2));
        assert_eq!(mark(Pane::Overview, &none, &MIXED), Mark::None);
        let facts = Facts {
            notifications_denied: true,
            unrestricted: true,
            aerospace_unset: true,
            ..Facts::default()
        };
        assert_eq!(mark(Pane::Permissions, &facts, &[]), Mark::Orange);
        assert_eq!(mark(Pane::Autonomy, &facts, &[]), Mark::Red);
        assert_eq!(mark(Pane::Displays, &facts, &[]), Mark::Orange);
        assert_eq!(mark(Pane::Updates, &facts, &[]), Mark::None);
    }

    #[test]
    fn risky_switches_ask_before_on_and_escape_closes_the_question_first() {
        assert_eq!(press_risky(false), RiskyPress::Ask);
        assert_eq!(press_risky(true), RiskyPress::TurnOff);
        assert_eq!(escape(true), Escape::CloseConfirm);
        assert_eq!(escape(false), Escape::CloseWindow);
        assert_eq!(Confirm::UserDisplays.pane(), Pane::Autonomy);
        assert_eq!(Confirm::Reset.pane(), Pane::Permissions);
        assert_eq!(Confirm::Restart.pane(), Pane::Updates);
    }

    #[test]
    fn a_new_user_walks_three_steps_each_locked_until_it_may() {
        let mut w = Wizard::open(returning(0, false));
        assert_eq!(w.current(false), 1);
        assert!(w.locked(2, false, 0) && w.locked(3, false, 0));
        assert_eq!(
            w.primary(false, 0, false),
            Primary::Continue { enabled: false }
        );
        // Permissions on: step 1 stays, with Notifications still offered,
        // until Continue.
        assert_eq!(w.current(true), 1);
        assert_eq!(
            w.primary(true, 0, false),
            Primary::Continue { enabled: true }
        );
        assert!(!w.finished(1, true, 0, false));
        assert!(!w.locked(2, true, 0) && w.locked(3, true, 0));
        w.go(3, true, 0);
        assert_eq!(w.step, 1, "step 3 waits for a client");
        w.go(2, true, 0);
        assert_eq!(w.current(true), 2);
        assert!(w.finished(1, true, 0, false));
        assert_eq!(
            w.primary(true, 0, false),
            Primary::Continue { enabled: false }
        );
        assert_eq!(
            w.primary(true, 1, false),
            Primary::Continue { enabled: true }
        );
        w.go(3, true, 1);
        assert_eq!(w.current(true), 3);
        assert!(w.finished(2, true, 1, false));
        assert_eq!(w.primary(true, 1, false), Primary::OpenSettings);
        assert_eq!(w.primary(true, 1, true), Primary::Done { enabled: true });
        // Permissions lost again: back to step 1.
        assert_eq!(w.current(false), 1);
    }

    #[test]
    fn the_rail_goes_back_to_step_one_and_never_dims_the_open_step() {
        let mut w = Wizard::open(false);
        w.go(2, true, 1);
        w.go(3, true, 1);
        // The client disconnected while step 3 shows: it stays usable.
        assert!(!w.locked(3, true, 0));
        assert_eq!(w.current(true), 3);
        // Step 1 in the rail goes there.
        assert!(w.can_go(1, true, 0));
        w.go(1, true, 0);
        assert_eq!(w.current(true), 1);
        assert_eq!(
            w.primary(true, 0, false),
            Primary::Continue { enabled: true }
        );
        // Not open, step 3 is locked again without a client.
        assert!(w.locked(3, true, 0));
    }

    #[test]
    fn aerospace_counts_once_when_unset_and_pinned() {
        let unset = Facts {
            aerospace_unset: true,
            ..Facts::default()
        };
        assert_eq!(attention(&unset, &[]), vec![Attention::AeroSpace]);
        assert_eq!(mark(Pane::Displays, &unset, &[]), Mark::Orange);
        let both = Facts {
            aerospace_pinned: true,
            ..unset
        };
        assert_eq!(attention(&both, &[]), vec![Attention::AeroSpace]);
    }

    #[test]
    fn a_fixed_broken_row_joins_the_list() {
        let broken = [("a", Pill::Live), ("b", Pill::Stale)];
        let mut order = ClientOrder::default();
        order.settle(&broken);
        let g = groups(&broken, &order);
        assert_eq!((g.fixing, g.listed), (vec![1], vec![0]));
        let fixed = [("a", Pill::Live), ("b", Pill::Configured)];
        order.settle(&fixed);
        let g = groups(&fixed, &order);
        assert!(g.fixing.is_empty());
        assert_eq!(g.listed, vec![0, 1]);
    }

    #[test]
    fn wizard_reset_link_hides_on_clean_first_install() {
        assert!(!show_wizard_reset(false, false, false, false));
        assert!(show_wizard_reset(true, false, false, false));
        assert!(show_wizard_reset(false, true, false, false));
        assert!(show_wizard_reset(false, false, true, false));
        assert!(show_wizard_reset(false, false, false, true));
    }

    #[test]
    fn a_returning_user_is_done_after_the_permissions() {
        assert!(returning(1, false) && returning(0, true) && !returning(0, false));
        let mut w = Wizard::open(true);
        assert_eq!(w.current(true), 1);
        assert_eq!(w.primary(false, 1, false), Primary::Done { enabled: false });
        assert_eq!(w.primary(true, 1, false), Primary::Done { enabled: true });
        assert!(!w.can_go(2, true, 1));
        assert!(!w.locked(3, false, 0));
        // Learned from the clients while permissions still miss.
        let mut late = Wizard::open(false);
        late.learn(true, 2);
        assert!(!late.returning, "only while permissions miss");
        late.learn(false, 2);
        assert!(late.returning);
        w.learn(false, 0);
        assert!(w.returning);
    }
}
