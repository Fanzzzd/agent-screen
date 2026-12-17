use super::{Grant, Point, PointerLayout, PointerTurn, ReleasePointer, visible};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug)]
enum Source {
    Viewer(ReleasePointer),
    Grant(Grant, bool),
    Guard(Point),
}

/// A failed warp can produce one retry. Run each attempt under Pointer Turn.
#[derive(Debug)]
pub struct PointerReturn {
    source: Source,
    retry: Option<Sample>,
}

#[derive(Debug, PartialEq)]
struct Sample {
    generation: u64,
    current: Option<Point>,
    touched: bool,
}

#[derive(Debug)]
pub enum ReturnResult {
    Returned(Point),
    Retry(PointerReturn),
    Failed,
}

impl ReturnResult {
    /// Finish a synchronous return without holding the turn across a wait.
    pub fn finish(self, retry: impl FnOnce(PointerReturn) -> Self) -> Option<Point> {
        let result = match self {
            Self::Retry(attempt) => retry(attempt),
            result => result,
        };
        match result {
            Self::Returned(point) => Some(point),
            _ => None,
        }
    }
}

impl PointerReturn {
    pub fn viewer(serial: ReleasePointer) -> Self {
        Self::new(Source::Viewer(serial))
    }

    pub fn grant(id: Grant, by_mode: bool) -> Self {
        Self::new(Source::Grant(id, by_mode))
    }

    pub fn guard(to: Point) -> Self {
        Self::new(Source::Guard(to))
    }

    fn new(source: Source) -> Self {
        Self {
            source,
            retry: None,
        }
    }

    /// Viewer motion follows the gesture across layout changes. Grant and
    /// guard retries require the same live cursor and display generation.
    pub fn execute(
        self,
        turn: &PointerTurn,
        layout: PointerLayout<'_>,
        current: Option<Point>,
        warp: impl FnOnce(Point) -> bool,
        associate: impl FnOnce() -> bool,
    ) -> ReturnResult {
        use ReturnResult::{Failed, Retry, Returned};
        let users = layout.users;
        let sample = Sample {
            generation: layout.generation,
            current,
            touched: turn.touched(),
        };
        if !matches!(self.source, Source::Viewer(_))
            && let Some(previous) = &self.retry
            && (*previous != sample || current.is_none())
        {
            return Failed;
        }
        let target = match self.source {
            Source::Viewer(serial) => {
                if turn.placement() != Some(serial) {
                    return Failed;
                }
                if let Some(at) = current.filter(|at| users.iter().any(|r| r.contains(*at))) {
                    return Returned(at);
                }
                turn.return_point(serial, users)
            }
            Source::Grant(id, by_mode) => {
                let Some(home) = turn.restore(id, by_mode, users) else {
                    return Failed;
                };
                Some(home)
            }
            Source::Guard(to) => {
                if !current.is_some_and(|at| turn.guards(at))
                    || (self.retry.is_some() && !turn.available())
                {
                    return Failed;
                }
                visible(to, users)
            }
        };
        if let Some(to) = target
            && warp(to)
        {
            if matches!(self.source, Source::Guard(_)) && !associate() {
                return Failed;
            }
            return Returned(to);
        }
        if self.retry.is_some() {
            return Failed;
        }
        Retry(Self {
            retry: Some(sample),
            ..self
        })
    }
}
