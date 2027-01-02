mod attribute;
mod insert;
mod popup;

use super::*;
use std::collections::VecDeque;

fn unless_stopped<T>(stopped: impl Fn() -> bool, act: impl FnOnce() -> T) -> Option<T> {
    (!stopped()).then(act)
}

/// Stands in for the element and the display's input. `stop_at` names
/// the step during which the user takes over.
struct Fake {
    role: Option<&'static str>,
    subrole: Option<&'static str>,
    set: Set,
    confirm: Confirm,
    reads: VecDeque<Option<&'static str>>,
    stop_at: Option<&'static str>,
    stopped: bool,
    secure: bool,
    clock: Duration,
    read_cost: Duration,
    hop_delay: Duration,
    read_budgets: Vec<Duration>,
    pauses: Vec<Duration>,
    facts: PopupFacts,
    page: SelectChoice,
    typed: Option<Typed>,
    keys: Option<String>,
    trace: Vec<&'static str>,
}

impl Fake {
    fn new(role: &'static str) -> Self {
        Self {
            role: Some(role),
            subrole: None,
            set: Set::Sent,
            confirm: Confirm::Done,
            reads: VecDeque::from([Some("Cherry")]),
            stop_at: None,
            stopped: false,
            secure: false,
            clock: Duration::ZERO,
            read_cost: Duration::ZERO,
            hop_delay: Duration::ZERO,
            read_budgets: Vec::new(),
            pauses: Vec::new(),
            facts: PopupFacts {
                in_web_page: Some(false),
                engine: Some(Engine::WebKit),
                cocoa: Some(true),
                posts: true,
                shared: false,
                holds_menu: false,
            },
            page: SelectChoice::Unpiped,
            typed: None,
            keys: None,
            trace: Vec::new(),
        }
    }

    fn step(&mut self, name: &'static str) {
        self.trace.push(name);
        if self.stop_at == Some(name) {
            self.stopped = true;
        }
    }
}

impl Fake {
    fn role_now(&mut self) -> (Option<String>, Option<String>) {
        self.step("role");
        (self.role.map(Into::into), self.subrole.map(Into::into))
    }
    fn popup_facts_now(&mut self) -> PopupFacts {
        self.step("facts");
        self.facts.clone()
    }
    fn choose_in_page_now(&mut self) -> SelectChoice {
        self.step("pipe");
        if self.stopped {
            return SelectChoice::Stopped;
        }
        self.page.clone()
    }
    fn type_popup_now(&mut self, keys: &str) -> Typed {
        self.step("type");
        self.keys = Some(keys.into());
        self.typed.take().unwrap_or(Typed::All)
    }
    fn set_now(&mut self) -> Set {
        self.step("set");
        let set = self.set;
        unless_stopped(|| self.stopped, || set).unwrap_or(Set::Stopped)
    }
    fn read_now(&mut self) -> Option<String> {
        self.step("read");
        self.clock += self.read_cost;
        let next = self.reads.pop_front().flatten();
        // The last answer holds.
        if self.reads.is_empty() {
            self.reads.push_back(next);
        }
        next.map(Into::into)
    }
    fn confirm_now(&mut self) -> Confirm {
        self.step("confirm");
        let confirm = self.confirm;
        unless_stopped(|| self.stopped, || confirm).unwrap_or(Confirm::Stopped)
    }
    fn pause_now(&mut self, duration: Duration) {
        self.step("pause");
        self.clock += duration;
        self.pauses.push(duration);
    }
    fn read_until_now(&mut self, deadline: Duration) -> StringRead {
        self.step("read");
        // Simulate scheduling delay BEFORE the worker computes remaining budget.
        self.clock += self.hop_delay;
        let remaining = deadline.saturating_sub(self.clock);
        if remaining < MIN_READ_BUDGET {
            return StringRead::Unavailable;
        }
        // Keep one AX read in flight up to the FULL remaining budget (so a
        // 150 ms read completes on attempt #1 instead of restarting every
        // 100 ms), while checking Takeover at `READ_SLICE` (100 ms) steps.
        self.read_budgets.push(remaining);
        let target_spent = self.read_cost.min(remaining);
        let mut waited = Duration::ZERO;
        while waited < target_spent {
            let chunk = READ_SLICE.min(target_spent.saturating_sub(waited));
            self.clock += chunk;
            waited += chunk;
            if self.stopped && waited < target_spent {
                return StringRead::Unavailable;
            }
        }
        let next = self.reads.pop_front().flatten();
        // The last answer holds.
        if self.reads.is_empty() {
            self.reads.push_back(next);
        }
        if self.read_cost > remaining {
            // Simulated AX messaging timeout at the remaining budget.
            return StringRead::Unavailable;
        }
        match next {
            Some(s) => StringRead::Text(s.into()),
            None => StringRead::NoValue,
        }
    }
}

impl ValueAccess for Fake {
    fn role(&mut self) -> impl Future<Output = (Option<String>, Option<String>)> {
        std::future::ready(self.role_now())
    }
    fn stopped(&self) -> bool {
        self.stopped
    }
    fn popup_facts(&mut self) -> impl Future<Output = PopupFacts> {
        std::future::ready(self.popup_facts_now())
    }
    fn choose_in_page(&mut self, _: &str, _: &str) -> impl Future<Output = SelectChoice> {
        std::future::ready(self.choose_in_page_now())
    }
    fn type_popup(&mut self, keys: &str) -> impl Future<Output = Typed> {
        std::future::ready(self.type_popup_now(keys))
    }
    fn set(&mut self, _: &str) -> impl Future<Output = Set> {
        std::future::ready(self.set_now())
    }
    fn read(&mut self) -> impl Future<Output = Option<String>> {
        std::future::ready(self.read_now())
    }
    fn read_until(&mut self, deadline: Duration) -> impl Future<Output = StringRead> {
        std::future::ready(self.read_until_now(deadline))
    }
    fn confirm(&mut self) -> impl Future<Output = Confirm> {
        std::future::ready(self.confirm_now())
    }
    fn pause(&mut self, duration: Duration) -> impl Future<Output = ()> {
        self.pause_now(duration);
        std::future::ready(())
    }
    fn now(&self) -> Duration {
        self.clock
    }
    fn is_secure(&self) -> bool {
        self.secure
    }
}

fn run(fake: &mut Fake, value: &str) -> Result<Option<String>, ControlError> {
    futures::executor::block_on(set_value(fake, 1, value))
}
