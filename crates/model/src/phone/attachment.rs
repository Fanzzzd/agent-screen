use super::{PhonePlatform, Phones};
use alloc::collections::BTreeSet;
use alloc::string::String;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Attempts {
    sequence: u64,
    confirmed: u64,
    // Discovery can overwrite the phone's status while an older shot is decoding.
    latest_loss: Option<(u64, String)>,
    pending_usb: BTreeSet<u64>,
}

impl Attempts {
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
    /// A successful first shot or live status check supersedes a discovery
    /// timeout. A removed phone or replacement generation cannot be revived.
    pub fn finish_usb_attach(
        &mut self,
        phone_id: &str,
        attempt: AttachAttempt,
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
            if attempt.sequence < attempts.confirmed {
                return Err(UsbAttachError::Keep(reason.into()));
            }
            if attempts
                .latest_loss
                .as_ref()
                .is_none_or(|(seq, _)| attempt.sequence > *seq)
            {
                attempts.latest_loss = Some((attempt.sequence, reason.into()));
            }
        }
        // A screenshot taken before a later loss cannot confirm the attachment.
        if let Some((lost, reason)) = &attempts.latest_loss
            && attempt.sequence <= *lost
        {
            if *lost > attempts.confirmed {
                phone.info.available = false;
                phone.info.status_note = Some(reason.clone());
            }
            let error = unavailable.unwrap_or(reason).into();
            return Err(
                if attempts.confirmed == 0 && attempts.pending_usb.is_empty() {
                    UsbAttachError::Disconnect(error)
                } else {
                    UsbAttachError::Keep(error)
                },
            );
        }
        attempts.confirmed = attempts.confirmed.max(attempt.sequence);
        phone.info.available = true;
        phone.info.status_note = None;
        Ok(())
    }
}
