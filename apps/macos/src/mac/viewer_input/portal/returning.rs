//! Ownership of the system pointer while the Viewer is active and during return.

use super::{MAX_RETURN_RETRIES, Point, PointerTurn, PortalToken, now};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Retry {
    serial: PortalToken,
    pub(super) target: Point,
    attempt: u8,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pointer {
    Idle,
    Active(PortalToken),
    AfterUp(PortalToken, Point),
    Retrying(Retry),
}

#[derive(Clone, Copy)]
pub(super) enum Return {
    Home,
    Exit,
    Preempt,
    Input,
    Timer(Retry),
}

#[derive(Debug, PartialEq)]
pub(super) enum Outcome {
    Returned,
    Schedule(Retry),
    Stop,
}

impl Pointer {
    pub(super) fn retry(self) -> Option<Retry> {
        match self {
            Self::Retrying(retry) => Some(retry),
            _ => None,
        }
    }

    pub(super) fn deferred(self) -> Option<Point> {
        match self {
            Self::AfterUp(_, to) => Some(to),
            _ => None,
        }
    }

    pub(super) fn defer(&mut self, turn: &mut PointerTurn, to: Point) {
        if let Self::Active(serial) = *self {
            *self = Self::AfterUp(serial, to);
            turn.update_portal_return(serial, to);
        }
    }

    pub(super) fn finish(
        &mut self,
        turn: &mut PointerTurn,
        to: Point,
        cause: Return,
        warp: impl FnOnce(Point) -> bool,
    ) -> Outcome {
        let serial = match *self {
            Self::Idle => return Outcome::Stop,
            Self::Active(serial) | Self::AfterUp(serial, _) => serial,
            Self::Retrying(retry) => retry.serial,
        };
        if let Return::Timer(ticket) = cause
            && self.retry() != Some(ticket)
        {
            return Outcome::Stop;
        }
        if turn.portal_serial() != Some(serial) {
            *self = Self::Idle;
            return Outcome::Stop;
        }
        if matches!(cause, Return::Home) || warp(to) {
            *self = Self::Idle;
            turn.update_portal_return(serial, to);
            turn.released(serial, Some(now()));
            return Outcome::Returned;
        }
        let attempt = match cause {
            Return::Input => return Outcome::Stop,
            Return::Timer(retry) if retry.attempt < MAX_RETURN_RETRIES => retry.attempt + 1,
            Return::Exit => 1,
            Return::Preempt | Return::Timer(_) | Return::Home => {
                *self = Self::Idle;
                turn.released(serial, None);
                return Outcome::Stop;
            }
        };
        turn.update_portal_return(serial, to);
        let retry = Retry {
            serial,
            target: to,
            attempt,
        };
        *self = Self::Retrying(retry);
        Outcome::Schedule(retry)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_screen_model::{model::Rect, pointer_turn::PointerLayout};

    const HOME: Point = (25., 35.);

    fn enter(turn: &mut PointerTurn) -> Pointer {
        let user = Rect::new(0., 0., 500., 500.);
        let layout = PointerLayout {
            generation: 1,
            users: &[user],
        };
        Pointer::Active(
            turn.enter_portal(user.offset(500., 0.), HOME, now(), layout)
                .unwrap(),
        )
    }

    fn fail(p: &mut Pointer, turn: &mut PointerTurn) -> Retry {
        p.defer(turn, HOME);
        assert_eq!(p.deferred(), Some(HOME));
        let Outcome::Schedule(ticket) = p.finish(turn, HOME, Return::Exit, |_| false) else {
            panic!("expected a retry")
        };
        ticket
    }

    #[test]
    fn old_timer_cannot_warp_a_later_visit_or_spend_another_attempt() {
        let mut turn = PointerTurn::default();
        let mut p = enter(&mut turn);
        let old = fail(&mut p, &mut turn);
        assert_eq!(
            p.finish(&mut turn, HOME, Return::Input, |_| false),
            Outcome::Stop
        );
        assert_eq!(p.retry(), Some(old));
        assert_eq!(
            p.finish(&mut turn, HOME, Return::Input, |_| true),
            Outcome::Returned
        );
        assert!(!turn.is_portal());
        let mut p = enter(&mut turn);
        let current = fail(&mut p, &mut turn);
        let stale = |_: Point| panic!("stale warp");
        assert_eq!(
            p.finish(&mut turn, HOME, Return::Timer(old), stale),
            Outcome::Stop
        );
        assert_eq!(p.retry(), Some(current));
        assert_eq!(turn.portal_serial(), Some(current.serial));
        let Outcome::Schedule(next) = p.finish(&mut turn, HOME, Return::Timer(current), |_| false)
        else {
            panic!("retry lost")
        };
        assert_eq!(
            p.finish(&mut turn, HOME, Return::Timer(current), stale),
            Outcome::Stop
        );
        assert_eq!(p.retry(), Some(next));
        assert_eq!(
            p.finish(&mut turn, HOME, Return::Home, stale),
            Outcome::Returned
        );
        assert_eq!(p, Pointer::Idle);
        assert!(!turn.is_portal());
    }

    #[test]
    fn preemption_and_exhaustion_release_without_a_successful_return() {
        for preempt in [true, false] {
            let mut turn = PointerTurn::default();
            let mut p = enter(&mut turn);
            let mut next = fail(&mut p, &mut turn);
            for _ in 0..MAX_RETURN_RETRIES {
                let cause = if preempt {
                    Return::Preempt
                } else {
                    Return::Timer(next)
                };
                let Outcome::Schedule(ticket) = p.finish(&mut turn, HOME, cause, |_| false) else {
                    break;
                };
                assert!(!preempt);
                next = ticket;
            }
            assert_eq!(p, Pointer::Idle);
            assert!(!turn.is_portal());
            assert!(!turn.has_returned());
        }
    }
}
