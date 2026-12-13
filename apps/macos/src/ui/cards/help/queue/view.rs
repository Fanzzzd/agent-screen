//! The Input Queue as the card and the Input Bar show it: requests, steps and phase.

use crate::core::Core;
use crate::i18n::t;
use crate::model::DisplayId;
use crate::ui::theme;
use agent_screen_model::input_queue::Plan;
use std::cell::{Cell, RefCell};

const IDLE_SECONDS: u64 = agent_screen_model::input_queue::IDLE_MS / 1000;

thread_local! {
    /// A debug preview: present the grant's second step as running,
    /// without running anything, until the grant ends.
    static RUN_PREVIEW: Cell<bool> = const { Cell::new(false) };
    /// A debug preview: steps shown after the queue's own, as if other
    /// requests waited, until nothing waits or runs.
    static PREVIEW_STEPS: RefCell<Vec<(DisplayId, Plan)>> = const { RefCell::new(Vec::new()) };
}

/// Show the current grant as if its second step ran, for screenshots.
pub(crate) fn preview_running() {
    RUN_PREVIEW.with(|p| p.set(true));
}

/// Show `steps` after the queue's own, for screenshots: a session waits on
/// one request at a time, so one display has one request.
pub(crate) fn preview_steps(steps: Vec<(DisplayId, Plan)>) {
    PREVIEW_STEPS.with(|p| *p.borrow_mut() = steps);
}

/// The preview's steps as items, or none, forgetting them once the queue
/// is empty.
fn previewed(
    input: &agent_screen_model::input_queue::InputQueue,
    agent_of: impl Fn(DisplayId) -> String,
) -> Vec<Item> {
    if input.queue.waiting().next().is_none() && input.queue.grant().is_none() {
        PREVIEW_STEPS.with(|p| p.borrow_mut().clear());
    }
    PREVIEW_STEPS.with(|p| {
        p.borrow()
            .iter()
            .map(|(display, plan)| Item {
                display: *display,
                agent: agent_of(*display),
                text: plan_text(plan),
                plan: Some(plan.clone()),
                step: Step::Pending,
                takeover: false,
            })
            .collect()
    })
}

/// What a request says: the menu item a click will choose, or the drag,
/// in the user's language, or the agent's reason for a request that only
/// asks.
pub(crate) fn request_text(
    input: &agent_screen_model::input_queue::InputQueue,
    request: &agent_screen_model::input_queue::Request,
) -> String {
    let base = match input.plan(request.id) {
        Some(plan) => plan_text(plan),
        None => request.reason.clone(),
    };
    match (&request.purpose, request.expect_secs) {
        (Some(purpose), Some(s)) => tf!(
            "{base} · {purpose} (~{s} s)",
            "{base} · {purpose}（约 {s} 秒）"
        ),
        (Some(purpose), None) => format!("{base} · {purpose}"),
        (None, Some(s)) => tf!("{base} (~{s} s)", "{base}（约 {s} 秒）"),
        (None, None) => base,
    }
}

fn plan_text(plan: &Plan) -> String {
    match plan {
        Plan::MenuItem(item) => {
            let label = agent_screen_model::menu_press::label(&item.titles());
            let app = &item.app;
            tf!("Choose “{label}” in {app}", "在 {app} 中选择“{label}”")
        }
        Plan::Drag(drag) => {
            let at = |p: (f64, f64)| {
                format!(
                    "({}, {})",
                    theme::round_i64(p.0 - drag.area.x),
                    theme::round_i64(p.1 - drag.area.y)
                )
            };
            let (from, to) = (at(drag.from), at(drag.to));
            tf!("Drag from {from} to {to}", "从 {from} 拖到 {to}")
        }
        Plan::Click(click) => click_text(click),
        Plan::Direct(direct) => direct_text(direct),
    }
}

fn direct_text(direct: &agent_screen_model::input_queue::Direct) -> String {
    use agent_screen_model::input_queue::DirectAction;
    use agent_screen_model::real_click::{self, Verb};
    let screen = &direct.display_name;
    match &direct.action {
        DirectAction::Click { at, click, .. } => {
            let (x, y) = real_click::display_point(*at, direct.area);
            let verb = match click.verb() {
                Verb::Click => t("Click", "点击"),
                Verb::DoubleClick => t("Double-click", "双击"),
                Verb::TripleClick => t("Triple-click", "三击"),
                Verb::RightClick => t("Right-click", "右键点击"),
                Verb::MiddleClick => t("Middle-click", "中键点击"),
            };
            tf!(
                "{verb} at ({x}, {y}) on {screen}",
                "在 {screen} 上{verb} ({x}, {y})"
            )
        }
        DirectAction::Move { at, .. } => {
            let (x, y) = real_click::display_point(*at, direct.area);
            tf!(
                "Move pointer to ({x}, {y}) on {screen}",
                "将鼠标移至 {screen} 的 ({x}, {y})"
            )
        }
        DirectAction::Drag { from, to, .. } => {
            let (fx, fy) = real_click::display_point(*from, direct.area);
            let (tx, ty) = real_click::display_point(*to, direct.area);
            tf!(
                "Drag from ({fx}, {fy}) to ({tx}, {ty}) on {screen}",
                "在 {screen} 上从 ({fx}, {fy}) 拖到 ({tx}, {ty})"
            )
        }
        DirectAction::Scroll { at, .. } => {
            let (x, y) = real_click::display_point(*at, direct.area);
            tf!(
                "Scroll at ({x}, {y}) on {screen}",
                "在 {screen} 的 ({x}, {y}) 滚动"
            )
        }
        DirectAction::Type { text } => {
            let n = text.chars().count();
            tf!(
                "Type {n} characters on {screen}",
                "在 {screen} 上输入 {n} 个字符"
            )
        }
        DirectAction::Key { label, .. } => {
            tf!("Press {label} on {screen}", "在 {screen} 上按 {label}")
        }
        DirectAction::HoldKey { label, .. } => {
            tf!("Hold {label} on {screen}", "在 {screen} 上长按 {label}")
        }
        DirectAction::Element { action, .. } => {
            tf!(
                "Act on element ({action}) on {screen}",
                "在 {screen} 上操作元素（{action}）"
            )
        }
    }
}

/// How much of a window's title a click's text keeps.
const TITLE_CHARS: usize = 20;

/// A click the user is asked to allow: what it does, where, and in which
/// app and window.
fn click_text(click: &agent_screen_model::input_queue::Click) -> String {
    use agent_screen_model::real_click::{self, Verb};
    let (x, y) = real_click::display_point(click.at, click.area);
    let app = &click.app;
    let verb = match click.click.verb() {
        Verb::Click => t("Click", "点击"),
        Verb::DoubleClick => t("Double-click", "双击"),
        Verb::TripleClick => t("Triple-click", "三击"),
        Verb::RightClick => t("Right-click", "右键点击"),
        Verb::MiddleClick => t("Middle-click", "中键点击"),
    };
    // A long title gives way, so the card's two lines keep the reason.
    let title = click
        .title
        .as_deref()
        .and_then(|title| real_click::short_title(title, TITLE_CHARS));
    match title {
        Some(title) if &title != app => tf!(
            "{verb} at ({x}, {y}) in {app}, “{title}”",
            "在 {app}“{title}”中{verb} ({x}, {y})"
        ),
        _ => tf!(
            "{verb} at ({x}, {y}) in {app}",
            "在 {app} 中{verb} ({x}, {y})"
        ),
    }
}

/// Where a step of the queue stands.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Step {
    Done,
    Now,
    Pending,
}

/// One request on the card: whose, what it does and where it stands.
pub(crate) struct Item {
    pub display: DisplayId,
    pub agent: String,
    pub text: String,
    pub plan: Option<Plan>,
    pub step: Step,
    /// The user has taken over its display, so Allow doesn't cover it.
    pub takeover: bool,
}

pub(crate) enum Phase {
    /// Waiting for the user's answer; a Takeover of every asking display
    /// holds approval back.
    Asking { can_approve: bool },
    /// A step runs, or is about to: the `step`th, from 1.
    Running { step: usize },
    /// Granted with nothing to run, for `idle` seconds, of the `limit`
    /// after which it ends. `popup`: held for a pop-up a real click opened
    /// (ADR 0028), which ends at its cap rather than the idle time.
    Waiting { idle: u64, limit: u64, popup: bool },
}

/// What the queue's card and the Input Bar show.
pub(crate) struct QueueView {
    pub phase: Phase,
    /// The agent asking or using the mouse, or None when several agents
    /// ask.
    pub agent: Option<String>,
    /// How many agents the items come from.
    pub agents: usize,
    pub items: Vec<Item>,
}

/// What the card's requests are, when they are all of one kind. A request
/// that only asks counts as a drag, as only drags ask that way.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Kind {
    Drags,
    Clicks,
    Menus,
    Mixed,
}

fn kind(plan: Option<&Plan>) -> Kind {
    match plan {
        Some(Plan::Click(_)) => Kind::Clicks,
        Some(Plan::MenuItem(_)) => Kind::Menus,
        Some(Plan::Direct(d)) => match d.action {
            agent_screen_model::input_queue::DirectAction::Click { .. } => Kind::Clicks,
            agent_screen_model::input_queue::DirectAction::Drag { .. } => Kind::Drags,
            _ => Kind::Mixed,
        },
        _ => Kind::Drags,
    }
}

impl QueueView {
    pub(super) fn kind(&self) -> Kind {
        let mut kinds = self.items.iter().map(|i| kind(i.plan.as_ref()));
        let Some(first) = kinds.next() else {
            return Kind::Drags;
        };
        if kinds.all(|k| k == first) {
            first
        } else {
            Kind::Mixed
        }
    }
}

/// The reason for a card with one request: what it does, and why it needs
/// the user's pointer.
pub(super) fn one_reason(item: &Item) -> String {
    let text = &item.text;
    match &item.plan {
        Some(Plan::Drag(_)) => tf!(
            "{text}. Can’t run in the background.",
            "{text}，无法在后台完成。"
        ),
        Some(Plan::Click(_)) => tf!(
            "{text}. A click in the background had no effect.",
            "{text}，后台点击未生效。"
        ),
        Some(Plan::MenuItem(_)) => tf!(
            "{text}. Chosen in the background, it acts as a shortcut.",
            "{text}，在后台选择只会被当作快捷键。"
        ),
        Some(Plan::Direct(_)) => tf!(
            "{text}. Acts directly on your screen.",
            "{text}，将直接操作你的屏幕。"
        ),
        None => text.clone(),
    }
}

/// The queue as the card shows it. `display` is the card's display, whose
/// agent speaks when no request names one; None takes the one the card
/// would show.
pub(crate) fn queue_view(core: &Core, display: Option<DisplayId>) -> QueueView {
    let input = &core.input_queue;
    let agent_of = |id: DisplayId| {
        core.displays
            .get(id)
            .map_or_else(|| "Agent".to_string(), |d| d.agent_name().to_string())
    };
    let fallback = display
        .or_else(|| input.card_display(&core.displays))
        .map_or_else(|| "Agent".to_string(), agent_of);
    let asking_beside_mode = input.queue.mode_grant().is_some() && input.approval_count() > 0;
    if input.queue.grant().is_none() || asking_beside_mode {
        RUN_PREVIEW.with(|p| p.set(false));
        let mut can_approve = false;
        let mut items = Vec::new();
        for request in input.queue.waiting() {
            if asking_beside_mode && !input.asks(request.id) {
                continue;
            }
            let Some(shown) = core.displays.get(request.owner.display) else {
                continue;
            };
            can_approve |= !shown.takeover && !shown.is_ended();
            items.push(Item {
                display: request.owner.display,
                agent: shown.agent_name().to_string(),
                text: request_text(input, request),
                plan: input.plan(request.id).cloned(),
                step: Step::Pending,
                takeover: shown.takeover,
            });
        }
        if !asking_beside_mode {
            items.extend(previewed(input, agent_of));
        }
        let (agent, agents) = one_agent(&items, fallback);
        return QueueView {
            phase: Phase::Asking { can_approve },
            agent,
            agents,
            items,
        };
    }
    running_view(core, display)
}

/// The running/waiting view of an open grant, used by the Input Bar even
/// while the card asks about a Protected App request beside a mode grant.
pub(crate) fn running_view(core: &Core, display: Option<DisplayId>) -> QueueView {
    let input = &core.input_queue;
    let agent_of = |id: DisplayId| {
        core.displays
            .get(id)
            .map_or_else(|| "Agent".to_string(), |d| d.agent_name().to_string())
    };
    let fallback = display
        .or_else(|| input.grant_display(&core.displays))
        .or_else(|| input.card_display(&core.displays))
        .map_or_else(|| "Agent".to_string(), agent_of);
    let active = input.queue.active().map(|r| r.id);
    let mut items: Vec<Item> = input
        .ran()
        .iter()
        .map(|(id, shown, plan)| Item {
            display: *shown,
            agent: agent_of(*shown),
            text: plan_text(plan),
            plan: Some(plan.clone()),
            step: if Some(*id) == active {
                Step::Now
            } else {
                Step::Done
            },
            takeover: false,
        })
        .collect();
    items.extend(
        input
            .queue
            .waiting()
            // Only what can run: not a request on a display in Takeover,
            // nor one whose call stopped waiting, except the preview's.
            .filter(|r| {
                input.queue.grant_covers(r)
                    && (input.queue.runnable(r) || RUN_PREVIEW.with(Cell::get))
            })
            .filter_map(|r| {
                Some(Item {
                    display: r.owner.display,
                    agent: agent_of(r.owner.display),
                    text: request_text(input, r),
                    plan: Some(input.plan(r.id)?.clone()),
                    step: Step::Pending,
                    takeover: false,
                })
            }),
    );
    // A request runs or waits to run; otherwise the grant idles toward
    // its end.
    items.extend(previewed(input, agent_of));
    let mut running = active.is_some() || input.idle_seconds().is_none();
    if RUN_PREVIEW.with(Cell::get) && active.is_none() && !items.is_empty() {
        let now = 1.min(items.len() - 1);
        for (i, item) in items.iter_mut().enumerate() {
            item.step = match i.cmp(&now) {
                std::cmp::Ordering::Less => Step::Done,
                std::cmp::Ordering::Equal => Step::Now,
                std::cmp::Ordering::Greater => Step::Pending,
            };
        }
        running = true;
    }
    let phase = if running {
        let done = items.iter().filter(|i| i.step == Step::Done).count();
        Phase::Running { step: done + 1 }
    } else {
        match input.popup_hold_seconds() {
            Some(held) => Phase::Waiting {
                idle: held,
                limit: agent_screen_model::popup_hold::POPUP_HOLD_CAP_MS / 1000,
                popup: true,
            },
            None => Phase::Waiting {
                idle: input.idle_seconds().unwrap_or(0),
                limit: IDLE_SECONDS,
                popup: false,
            },
        }
    };
    let (agent, agents) = match phase {
        // The agent whose step runs is the one using the mouse.
        Phase::Running { .. } => {
            let current = items
                .iter()
                .find(|i| i.step == Step::Now)
                .or_else(|| items.iter().find(|i| i.step == Step::Pending))
                .map_or(fallback, |i| i.agent.clone());
            (Some(current), 1)
        }
        _ => one_agent(&items, fallback),
    };
    QueueView {
        phase,
        agent,
        agents,
        items,
    }
}

/// The one agent the items come from, or None, with how many there are.
fn one_agent(items: &[Item], fallback: String) -> (Option<String>, usize) {
    let mut names: Vec<&str> = items.iter().map(|i| i.agent.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    match names[..] {
        [] => (Some(fallback), 1),
        [one] => (Some(one.to_string()), 1),
        _ => (None, names.len()),
    }
}

/// The card's title, which the Input Bar shares during a grant.
pub(crate) fn queue_title(view: &QueueView) -> String {
    let n = view.items.len();
    let k = view.agents;
    let kind = view.kind();
    match (&view.phase, view.agent.as_deref()) {
        (Phase::Asking { .. }, Some(agent)) if n <= 1 => {
            tf!("{agent} wants to use your mouse", "{agent} 想用你的鼠标")
        }
        (Phase::Asking { .. }, Some(agent)) if kind == Kind::Drags => tf!(
            "{agent} wants your mouse for {n} drags",
            "{agent} 想用你的鼠标做 {n} 次拖拽"
        ),
        (Phase::Asking { .. }, Some(agent)) if kind == Kind::Clicks => tf!(
            "{agent} wants your mouse for {n} clicks",
            "{agent} 想用你的鼠标做 {n} 次点击"
        ),
        (Phase::Asking { .. }, Some(agent)) => tf!(
            "{agent} wants your mouse for {n} actions",
            "{agent} 想用你的鼠标做 {n} 个操作"
        ),
        (Phase::Asking { .. }, None) if kind == Kind::Drags => tf!(
            "{k} agents want your mouse for {n} drags",
            "{k} 个 agent 想用你的鼠标做 {n} 次拖拽"
        ),
        (Phase::Asking { .. }, None) if kind == Kind::Clicks => tf!(
            "{k} agents want your mouse for {n} clicks",
            "{k} 个 agent 想用你的鼠标做 {n} 次点击"
        ),
        (Phase::Asking { .. }, None) => tf!(
            "{k} agents want your mouse for {n} actions",
            "{k} 个 agent 想用你的鼠标做 {n} 个操作"
        ),
        (Phase::Running { .. }, agent) => {
            let agent = agent.unwrap_or("Agent");
            tf!("{agent} is using your mouse", "{agent} 正在用你的鼠标")
        }
        (Phase::Waiting { .. }, Some(agent)) => {
            tf!(
                "{agent} can still use your mouse",
                "{agent} 还可以用你的鼠标"
            )
        }
        (Phase::Waiting { .. }, None) => tf!(
            "{k} agents can still use your mouse",
            "{k} 个 agent 还可以用你的鼠标"
        ),
    }
}
