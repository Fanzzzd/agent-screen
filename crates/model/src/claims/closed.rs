use super::{Claims, Publication};

/// Evidence after publishing the release of an ordered-out window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AfterRelease {
    GoneOrElsewhere,
    SameWindow,
    UnknownOwner,
}

impl Claims {
    /// Never release another display's claim or a claim changed during the lookup.
    pub fn closed_before_return(
        &mut self,
        display: u32,
        window: u32,
        observed: Option<u64>,
    ) -> bool {
        self.display_of(window).is_none_or(|id| id == display)
            && !self.is_moving(window)
            && self.returned(window, observed)
    }

    /// None resumes the ordinary move home with the claim restored.
    /// A new claim or move supersedes this return, even on the same display.
    fn reconcile_return(&mut self, display: u32, window: u32, after: AfterRelease) -> Option<bool> {
        if self.display_of(window).is_some() || self.is_moving(window) {
            return Some(false);
        }
        match after {
            AfterRelease::GoneOrElsewhere => Some(true),
            AfterRelease::SameWindow if self.claim(window, display) => None,
            AfterRelease::SameWindow | AfterRelease::UnknownOwner => Some(false),
        }
    }
}

impl Publication {
    /// An ordinary return can resume only after its restored claim is published.
    pub fn reconcile_return<E>(
        &mut self,
        display: u32,
        window: u32,
        after: AfterRelease,
        persist: impl FnOnce(&Claims) -> Result<(), E>,
    ) -> Result<Option<bool>, E> {
        let result = self.desired.reconcile_return(display, window, after);
        // One provider may have withdrawn the claim before another failed.
        // Restoring the old set then looks clean but still needs a write.
        self.publish(result.is_none(), |_| false, persist)?;
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reclaim_republishes_even_if_only_one_provider_accepted_the_release() {
        let mut state = Publication::new();
        state
            .publish(
                false,
                |c| {
                    c.add_display(3);
                    c.claim(7, 3)
                },
                |_| Ok::<_, ()>(()),
            )
            .unwrap();
        let mut first_provider = state.published().clone();
        let observed = state.desired().generation_of(7);
        let release = state.publish(
            false,
            |c| c.closed_before_return(3, 7, observed),
            |c| {
                first_provider = c.clone();
                Err("second provider failed")
            },
        );
        assert!(release.is_err());
        assert_eq!(first_provider.display_of(7), None);
        assert_eq!(state.published().display_of(7), Some(3));
        let result = state.reconcile_return(3, 7, AfterRelease::SameWindow, |c| {
            first_provider = c.clone();
            Ok::<_, ()>(())
        });
        assert_eq!(result, Ok(None));
        assert_eq!(first_provider.display_of(7), Some(3));
    }

    #[test]
    fn a_failed_reclaim_cannot_resume_the_move() {
        let mut state = Publication::new();
        state
            .publish(false, |c| c.add_display(3), |_| Ok::<_, ()>(()))
            .unwrap();
        let result =
            state.reconcile_return(3, 7, AfterRelease::SameWindow, |_| Err("write failed"));
        assert_eq!(result, Err("write failed"));
        assert_eq!(state.published().display_of(7), None);
        assert_eq!(state.desired().display_of(7), Some(3));
        assert!(state.is_dirty());
    }

    #[test]
    fn a_window_that_reappears_during_release_gets_its_claim_back_before_the_move() {
        let mut claims = Claims::new();
        claims.add_display(3);
        claims.claim(7, 3);
        let observed = claims.generation_of(7);
        assert!(claims.closed_before_return(3, 7, observed));
        assert_eq!(claims.display_of(7), None);
        assert_eq!(
            claims.reconcile_return(3, 7, AfterRelease::SameWindow),
            None
        );
        assert_eq!(claims.display_of(7), Some(3));
        assert_ne!(claims.generation_of(7), observed);
    }

    #[test]
    fn rechecking_never_takes_a_replacement_or_interrupts_another_move() {
        let mut claims = Claims::new();
        claims.add_display(3);
        claims.add_display(4);
        assert_eq!(
            claims.reconcile_return(3, 7, AfterRelease::UnknownOwner),
            Some(false)
        );
        assert_eq!(claims.display_of(7), None);
        assert_eq!(
            claims.reconcile_return(3, 7, AfterRelease::GoneOrElsewhere),
            Some(true)
        );
        claims.begin_move(7);
        assert_eq!(
            claims.reconcile_return(3, 7, AfterRelease::SameWindow),
            Some(false)
        );
        claims.end_move(7);
        claims.claim(7, 4);
        for after in [AfterRelease::SameWindow, AfterRelease::GoneOrElsewhere] {
            assert_eq!(claims.reconcile_return(3, 7, after), Some(false));
            assert_eq!(claims.display_of(7), Some(4));
        }
    }
}
