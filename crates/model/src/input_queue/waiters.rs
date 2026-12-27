/// The agent's calls that wait for one request. A Takeover of its display
/// outdates the calls of a front request that wait by then: what they saw
/// is out of date, so only a call that comes after it may start the action.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Waiters {
    current: u32,
    outdated: u32,
    takeovers: u64,
}

/// One call's place among a request's waiters. It is given up once, with
/// `Waiters::leave`.
#[derive(Debug, PartialEq, Eq)]
pub struct Seat {
    takeovers: u64,
}

impl Waiters {
    /// The call that asks for the request waits for it.
    pub(super) fn submitter() -> Self {
        Self {
            current: 1,
            outdated: 0,
            takeovers: 0,
        }
    }

    pub(super) fn join(&mut self) -> Seat {
        self.current += 1;
        self.latest()
    }

    /// The place of a call counted since the last Takeover, as the one that
    /// just submitted the request.
    pub(super) fn latest(&self) -> Seat {
        Seat {
            takeovers: self.takeovers,
        }
    }

    pub(super) fn leave(&mut self, Seat { takeovers }: Seat) {
        let count = if takeovers == self.takeovers {
            &mut self.current
        } else {
            &mut self.outdated
        };
        *count = count.saturating_sub(1);
    }

    /// The display's Takeover started or ended.
    pub(super) fn outdate(&mut self) {
        self.takeovers += 1;
        self.outdated += core::mem::take(&mut self.current);
    }

    pub(super) fn is_outdated(&self, seat: &Seat) -> bool {
        seat.takeovers != self.takeovers
    }

    /// How many calls may start the request.
    pub fn current(&self) -> u32 {
        self.current
    }

    /// How many calls have yet to read how the request ends, outdated ones
    /// too.
    pub fn count(&self) -> u32 {
        self.current + self.outdated
    }
}
