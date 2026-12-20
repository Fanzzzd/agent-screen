//! Which Agent Session holds a phone, and the Takeover, help and control
//! requests on it.

use crate::model::Owner;
use crate::phone::AttachAttempt;
use crate::phone::PhoneAccessRequest;
use crate::phone::PhoneCard;
use crate::phone::PhoneId;
use crate::phone::PhonePlatform;
use crate::phone::PhonePointer;
use crate::phone::Phones;
#[cfg(not(test))]
use crate::prelude::*;

/// Whether `(caller_key, caller_conn)` matches `(owner_key, owner_conn)`.
/// When both sides carry a non-empty `session_key`, session identity takes
/// precedence over `connection` because distinct sessions can share one
/// control connection (ADR 0016).
pub fn owner_matches(owner_key: &str, owner_conn: u64, caller_key: &str, caller_conn: u64) -> bool {
    if !caller_key.is_empty() && !owner_key.is_empty() {
        owner_key == caller_key
    } else {
        owner_conn == caller_conn
    }
}

impl Phones {
    /// Whether `(session_key, connection)` was the last owner of `phone_id` in
    /// this app run.
    pub fn was_owned_by(&self, phone_id: &str, session_key: &str, connection: u64) -> bool {
        self.last_owner
            .get(phone_id)
            .is_some_and(|(key, conn)| owner_matches(key, *conn, session_key, connection))
    }

    /// Attach `owner`, clearing Kept. Same-session retries share a generation
    /// but get distinct attempts so a late failure cannot undo a success.
    pub fn attach(
        &mut self,
        phone_id: &str,
        owner: Owner,
        user_instruction: Option<String>,
    ) -> Result<AttachAttempt, String> {
        if self.is_dismissed(phone_id) {
            return Err("phone has been removed".into());
        }
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return Err("phone not found".into());
        };
        // Discovery can time out while the approval card is open. For a USB
        // phone still listed, finish_usb_attach checks the live route.
        let same_session = phone.held_by(&owner.session_key, owner.connection);
        self.last_owner.insert(
            phone_id.to_string(),
            (owner.session_key.clone(), owner.connection),
        );
        phone.owner = Some(owner);
        if !same_session || phone.attachment_id == 0 {
            self.next_attachment_id += 1;
            phone.attachment_id = self.next_attachment_id;
            phone.attempts = crate::phone::attachment::Attempts::default();
        }
        if !same_session {
            phone.takeover = false;
            phone.help_reason = None;
            phone.help_steps.clear();
            phone.help_put_off = false;
            phone.control_request = None;
            phone.pointer = None;
            phone.user_instruction = None;
            phone.purpose = None;
            phone.expect_secs = None;
        }
        if user_instruction.is_some() {
            phone.user_instruction = user_instruction;
        }
        self.kept.remove(phone_id);
        Ok(phone
            .attempts
            .start(phone.attachment_id, phone.info.platform))
    }

    /// Update structured negotiation intent declared on `use_display` (#412).
    pub fn set_intent(
        &mut self,
        phone_id: &str,
        purpose: Option<String>,
        expect_secs: Option<u64>,
    ) {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return;
        };
        if purpose.is_some() {
            phone.purpose = purpose;
        }
        if expect_secs.is_some() {
            phone.expect_secs = expect_secs;
        }
    }

    /// Detach `phone_id`. When `by_user` is true, marks the phone as Kept so
    /// Auto/YOLO will not immediately re-claim it.
    pub fn detach(&mut self, phone_id: &str, by_user: bool) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        let had = phone.owner.take().is_some();
        phone.attachment_id = 0;
        phone.attempts = crate::phone::attachment::Attempts::default();
        phone.takeover = false;
        phone.help_reason = None;
        phone.help_steps.clear();
        phone.help_put_off = false;
        phone.control_request = None;
        phone.pointer = None;
        phone.user_instruction = None;
        phone.purpose = None;
        phone.expect_secs = None;
        if by_user {
            self.kept.insert(phone_id.to_string());
        }
        had
    }

    /// Release all phones owned by a closed control connection.
    pub fn release_connection(&mut self, connection: u64) -> Vec<PhoneId> {
        let ids: Vec<PhoneId> = self
            .devices
            .iter()
            .filter(|(_, p)| p.owner.as_ref().is_some_and(|o| o.connection == connection))
            .map(|(id, _)| id.clone())
            .collect();
        for id in &ids {
            self.detach(id, false);
        }
        self.requests.retain(|r| r.owner.connection != connection);
        ids
    }

    /// Enqueue a pending user approval card for `phone_id`.
    #[expect(
        clippy::too_many_arguments,
        reason = "a Phone Access Request carries each field the card shows"
    )]
    pub fn enqueue_request(
        &mut self,
        phone_id: PhoneId,
        phone_name: String,
        platform: PhonePlatform,
        is_physical: bool,
        owner: Owner,
        held_by: Option<String>,
        kept_note: bool,
        reason: Option<String>,
    ) -> u64 {
        self.next_request_id += 1;
        let id = self.next_request_id;
        self.requests.push_back(PhoneAccessRequest {
            id,
            phone_id,
            phone_name,
            platform,
            is_physical,
            owner,
            held_by,
            kept_note,
            reason,
        });
        id
    }

    pub fn front_request(&self) -> Option<&PhoneAccessRequest> {
        self.requests.front()
    }

    pub fn take_request(&mut self, request_id: u64) -> Option<PhoneAccessRequest> {
        let idx = self.requests.iter().position(|r| r.id == request_id)?;
        self.requests.remove(idx)
    }

    pub fn begin_takeover(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if phone.owner.is_none() || phone.takeover {
            return false;
        }
        phone.takeover = true;
        true
    }

    pub fn end_takeover(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if !phone.takeover {
            return false;
        }
        phone.takeover = false;
        phone.control_request = None;
        phone.help_reason = None;
        phone.help_steps.clear();
        phone.help_put_off = false;
        true
    }

    pub fn request_help(&mut self, phone_id: &str, reason: String, steps: Vec<String>) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if phone.owner.is_none() {
            return false;
        }
        phone.help_reason = Some(reason);
        phone.help_steps = steps;
        phone.help_put_off = false;
        true
    }

    /// Later on the Help Card: the card steps aside for this request; the
    /// orange icon and Peek still show it.
    pub fn put_off_help(&mut self, phone_id: &str) -> bool {
        match self.devices.get_mut(phone_id) {
            Some(phone) if phone.help_reason.is_some() => {
                phone.help_put_off = true;
                true
            }
            _ => false,
        }
    }

    /// Keep Control on a phone's Control Request card: the Takeover stays
    /// and the request goes.
    pub fn keep_control(&mut self, phone_id: &str) -> bool {
        self.devices
            .get_mut(phone_id)
            .is_some_and(|phone| phone.control_request.take().is_some())
    }

    /// What the Help Card shows for phones, if anything: the first Phone
    /// Access Request, then a Control Request, then a Help Request the user
    /// hasn't put off, whose phone the Viewer doesn't show and that no
    /// Takeover answers yet, as for a display.
    pub fn card(&self, viewing: Option<&str>) -> Option<PhoneCard> {
        if let Some(request) = self.requests.front() {
            return Some(PhoneCard::Access(request.id));
        }
        let live = || self.devices.values().filter(|p| p.is_live());
        live()
            .find(|p| p.takeover && p.control_request.is_some())
            .map(|p| PhoneCard::Control(p.info.id.clone()))
            .or_else(|| {
                live()
                    .find(|p| {
                        p.help_reason.is_some()
                            && !p.takeover
                            && !p.help_put_off
                            && viewing != Some(p.info.id.as_str())
                    })
                    .map(|p| PhoneCard::Help(p.info.id.clone()))
            })
    }

    /// How many phone requests wait on the user, for the menu bar icon's
    /// count: access requests, open Help Requests, put off or not, and
    /// Control Requests.
    pub fn asking_count(&self) -> usize {
        self.requests.len() + self.devices.values().filter(|p| p.asking()).count()
    }

    pub fn clear_help(&mut self, phone_id: &str) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        let had = phone.help_reason.take().is_some();
        phone.help_steps.clear();
        phone.help_put_off = false;
        had
    }

    pub fn request_control(&mut self, phone_id: &str, reason: String) -> bool {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return false;
        };
        if !phone.takeover {
            return false;
        }
        phone.control_request = Some(reason);
        true
    }

    pub fn note_pointer(&mut self, phone_id: &str, x: f64, y: f64, click: bool) {
        let Some(phone) = self.devices.get_mut(phone_id) else {
            return;
        };
        self.pointer_seq += 1;
        phone.pointer = Some(PhonePointer {
            x,
            y,
            click,
            seq: self.pointer_seq,
        });
    }

    pub fn update_screen_size(&mut self, phone_id: &str, size: (u32, u32)) {
        if size.0 == 0 || size.1 == 0 {
            return;
        }
        if let Some(phone) = self.devices.get_mut(phone_id) {
            phone.info.screen_size = size;
        }
    }
}
