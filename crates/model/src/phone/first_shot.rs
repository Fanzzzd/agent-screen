//! What `use_display` does when the first screenshot after attaching a
//! phone fails (#452).
//!
//! Discovery calls a phone ready from what it last knew of the connection.
//! The first screenshot is the attach's live check: when it shows the phone
//! is no longer ready (its USB connection lost), the attach fails and the
//! phone reads as unavailable, so the agent never gets a display that fails
//! every call.

/// The answer to a failed first screenshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirstShotFailure {
    /// The attach stands; the reply carries the screenshot error.
    Report,
    /// The attach fails. `detach` ends the attachment this call made (an
    /// attachment the caller already held stays). `unavailable` marks the
    /// phone not ready with the route's reason, so listings stop offering
    /// it until discovery sees it ready again.
    Refuse { detach: bool, unavailable: bool },
}

/// Decide after a failed first screenshot. `available`: discovery listed
/// the phone ready. `prepares_on_capture`: its route prepares inside the
/// capture (iOS 27+ `CoreDevice`). `not_ready`: the route's own state, read
/// after the capture, says the phone is not ready (its USB connection lost,
/// or locked on reconnect). `already_mine`: the caller held the phone before
/// this call.
#[must_use]
pub fn first_shot_failure(
    available: bool,
    prepares_on_capture: bool,
    not_ready: bool,
    already_mine: bool,
) -> FirstShotFailure {
    if !available && prepares_on_capture {
        // Preparation ran inside the capture and did not finish: the phone
        // already reads as not ready, and the error names the setup step.
        return FirstShotFailure::Refuse {
            detach: !already_mine,
            unavailable: false,
        };
    }
    if not_ready {
        return FirstShotFailure::Refuse {
            detach: !already_mine,
            unavailable: true,
        };
    }
    FirstShotFailure::Report
}

#[cfg(test)]
mod tests {
    use super::{FirstShotFailure, first_shot_failure};

    #[test]
    fn a_lost_connection_refuses_a_phone_discovery_called_ready() {
        // #452: listed available, the capture found the USB connection gone.
        assert_eq!(
            first_shot_failure(true, true, true, false),
            FirstShotFailure::Refuse {
                detach: true,
                unavailable: true
            }
        );
    }

    #[test]
    fn a_lost_connection_keeps_an_attachment_the_caller_already_held() {
        assert_eq!(
            first_shot_failure(true, true, true, true),
            FirstShotFailure::Refuse {
                detach: false,
                unavailable: true
            }
        );
    }

    #[test]
    fn a_lost_connection_refuses_on_every_route() {
        assert_eq!(
            first_shot_failure(true, false, true, false),
            FirstShotFailure::Refuse {
                detach: true,
                unavailable: true
            }
        );
    }

    #[test]
    fn unfinished_preparation_refuses_with_its_own_error() {
        for not_ready in [false, true] {
            assert_eq!(
                first_shot_failure(false, true, not_ready, false),
                FirstShotFailure::Refuse {
                    detach: true,
                    unavailable: false
                }
            );
            assert_eq!(
                first_shot_failure(false, true, not_ready, true),
                FirstShotFailure::Refuse {
                    detach: false,
                    unavailable: false
                }
            );
        }
    }

    #[test]
    fn other_capture_errors_keep_the_attach() {
        // A phone still ready after its screenshot failed for another
        // reason stays attached, and the reply carries the error.
        assert_eq!(
            first_shot_failure(true, true, false, false),
            FirstShotFailure::Report
        );
        assert_eq!(
            first_shot_failure(true, false, false, false),
            FirstShotFailure::Report
        );
    }
}
