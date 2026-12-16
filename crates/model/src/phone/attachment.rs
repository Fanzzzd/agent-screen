use super::{PhonePlatform, Phones};
use alloc::collections::BTreeSet;
use alloc::string::String;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Attempts {
    sequence: u64,
    // These order WDA responses, independently of request starts and UI commits.
    confirmed_at: u64,
    // Discovery can overwrite the phone's status while an older shot is decoding.
    latest_loss: Option<(u64, String)>,
    // Only attempts already in flight when discovery missed need a status check.
    probe_missed_through: u64,
    pending_usb: BTreeSet<u64>,
}

impl Attempts {
    pub(super) fn note_probe_miss(&mut self) {
        self.probe_missed_through = self.sequence;
    }

    pub(super) fn start(&mut self, generation: u64, platform: PhonePlatform) -> AttachAttempt {
        self.sequence += 1;
        if platform == PhonePlatform::IosUsb {
            self.pending_usb.insert(self.sequence);
        }
        AttachAttempt {
            generation,
            sequence: self.sequence,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachAttempt {
    pub generation: u64,
    sequence: u64,
}

impl AttachAttempt {
    pub fn reused(self) -> bool {
        self.sequence > 1
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum UsbAttachError {
    /// Core must disconnect the owner, wake waiters and release idle tunnels.
    Disconnect(String),
    /// Fail only this call. Ownership is unchanged.
    Keep(String),
}

impl Phones {
    /// A missed discovery probe during capture or a loss after the shot
    /// calls for a fresh status check on the original route.
    pub fn usb_needs_recheck(
        &self,
        phone_id: &str,
        attempt: AttachAttempt,
        observed_at: u64,
    ) -> bool {
        self.devices.get(phone_id).is_some_and(|p| {
            p.attachment_id == attempt.generation
                && p.attempts.pending_usb.contains(&attempt.sequence)
                && (attempt.sequence <= p.attempts.probe_missed_through
                    || p.attempts
                        .latest_loss
                        .as_ref()
                        .is_some_and(|(lost, _)| observed_at < *lost))
        })
    }

    /// A successful first shot or live status check supersedes a discovery
    /// timeout. A removed phone or replacement generation cannot be revived.
    pub fn finish_usb_attach(
        &mut self,
        phone_id: &str,
        attempt: AttachAttempt,
        observed_at: u64,
        unavailable: Option<&str>,
    ) -> Result<(), UsbAttachError> {
        let phone = self
            .devices
            .get_mut(phone_id)
            .filter(|p| p.attachment_id == attempt.generation && p.owner.is_some())
            .ok_or_else(|| UsbAttachError::Keep("phone attachment ended".into()))?;
        let attempts = &mut phone.attempts;
        if !attempts.pending_usb.remove(&attempt.sequence) {
            return Err(UsbAttachError::Keep(
                "phone attachment attempt ended".into(),
            ));
        }
        if let Some(reason) = unavailable {
            if observed_at < attempts.confirmed_at {
                return Err(UsbAttachError::Keep(reason.into()));
            }
            if attempts
                .latest_loss
                .as_ref()
                .is_none_or(|(lost, _)| observed_at > *lost)
            {
                attempts.latest_loss = Some((observed_at, reason.into()));
            }
        }
        // A screenshot taken before a later loss cannot confirm the attachment.
        if let Some((lost, reason)) = &attempts.latest_loss
            && observed_at <= *lost
        {
            if *lost > attempts.confirmed_at {
                phone.info.available = false;
                phone.info.status_note = Some(reason.clone());
            }
            let error = unavailable.unwrap_or(reason).into();
            return Err(
                if attempts.confirmed_at == 0 && attempts.pending_usb.is_empty() {
                    UsbAttachError::Disconnect(error)
                } else {
                    UsbAttachError::Keep(error)
                },
            );
        }
        attempts.confirmed_at = attempts.confirmed_at.max(observed_at);
        phone.info.available = true;
        phone.info.status_note = None;
        Ok(())
    }
}
