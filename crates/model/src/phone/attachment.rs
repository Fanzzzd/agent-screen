use super::Phones;
use alloc::string::String;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachAttempt {
    pub generation: u64,
    pub(super) sequence: u64,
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
    /// Decide rollback while Core still owns the resources for this generation.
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
        if let Some(reason) = unavailable {
            // A later call has already proved this same connection usable.
            if attempt.sequence < phone.confirmed_attempt {
                return Err(UsbAttachError::Keep(reason.into()));
            }
            phone.info.available = false;
            phone.info.status_note = Some(reason.into());
        }
        if phone.info.available {
            phone.confirmed_attempt = phone.confirmed_attempt.max(attempt.sequence);
            return Ok(());
        }
        let reason = phone
            .info
            .status_note
            .clone()
            .unwrap_or_else(|| "USB phone is unavailable".into());
        if attempt.reused() || phone.confirmed_attempt != 0 {
            Err(UsbAttachError::Keep(reason))
        } else {
            Err(UsbAttachError::Disconnect(reason))
        }
    }
}
