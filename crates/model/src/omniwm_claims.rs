//! The `omniwm.external-claims` version 1 wire contract. `OmniWM` reads these
//! documents and acknowledgements; Agent Screen writes them.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::time::Duration;
use serde::{Deserialize, Serialize};

pub const PROTOCOL: &str = "omniwm.external-claims";
pub const VERSION: u32 = 1;
/// A window `OmniWM` skips for now and keeps retrying. It acknowledges the same
/// generation again without the skip once the window settles.
pub const WINDOW_NOT_SETTLED: &str = "windowNotSettled";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartTime {
    pub seconds: u64,
    pub microseconds: u64,
}

/// Could any running instance have written the capability file?
/// Unknown timestamps cannot rule out a live writer.
pub fn capability_is_current(modified: Option<Duration>, starts: &[Option<StartTime>]) -> bool {
    starts.iter().any(|start| {
        let (Some(time), Some(start)) = (modified, start) else {
            return true;
        };
        // HFS+ truncates modification times to whole seconds.
        if time.subsec_nanos() == 0 {
            time.as_secs() >= start.seconds
        } else {
            (time.as_secs(), u64::from(time.subsec_micros())) >= (start.seconds, start.microseconds)
        }
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProducerIdentity {
    pub id: String,
    pub pid: i32,
    pub start_time: StartTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayClaim {
    pub id: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uuid: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowClaim {
    pub id: u32,
    #[serde(rename = "ownerPID")]
    pub owner_pid: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WindowOwnerReservation {
    pub token: String,
    #[serde(rename = "ownerPID")]
    pub owner_pid: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DisplayReservation {
    pub token: String,
    #[serde(rename = "vendorID")]
    pub vendor_id: u32,
    #[serde(rename = "productID")]
    pub product_id: u32,
    pub serial_number: u32,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ClaimDocument {
    #[serde(rename = "protocol")]
    pub protocol: String,
    pub version: u32,
    pub session: String,
    pub producer: ProducerIdentity,
    pub generation: u64,
    #[serde(default)]
    pub display_reservations: Vec<DisplayReservation>,
    #[serde(default)]
    pub displays: Vec<DisplayClaim>,
    #[serde(default)]
    pub windows: Vec<WindowClaim>,
    #[serde(default)]
    pub window_owner_reservations: Vec<WindowOwnerReservation>,
}

impl ClaimDocument {
    pub fn json(&self) -> String {
        serde_json::to_string(self).expect("claim document serializes")
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Capability {
    #[serde(rename = "protocol")]
    pub protocol: String,
    pub versions: Vec<u32>,
    pub session: String,
    pub claims_directory: String,
    #[serde(default)]
    pub window_owner_reservations: bool,
}

impl Capability {
    pub fn supports_version(&self) -> bool {
        self.protocol == PROTOCOL
            && self.versions.contains(&VERSION)
            && self.claims_directory == "v1/claims"
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkippedResource {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<u32>,
    #[serde(rename = "ownerPID", default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Acknowledgement {
    #[serde(rename = "protocol")]
    pub protocol: String,
    pub version: u32,
    pub session: String,
    #[serde(rename = "producerID")]
    pub producer_id: String,
    pub generation: u64,
    pub state: String,
    #[serde(default)]
    pub skipped: Vec<SkippedResource>,
}

impl Acknowledgement {
    pub fn is_applied(&self, session: &str, producer_id: &str, generation: u64) -> bool {
        self.protocol == PROTOCOL
            && self.version == VERSION
            && self.session == session
            && self.producer_id == producer_id
            && self.generation == generation
            && self.state == "applied"
    }

    pub fn display_skip(&self, id: u32) -> Option<&str> {
        self.skipped
            .iter()
            .find(|s| s.kind == "display" && s.id == Some(id))
            .map(|s| s.reason.as_str())
    }

    pub fn window_skip(&self, id: u32, owner_pid: i32) -> Option<&str> {
        self.skipped
            .iter()
            .find(|s| s.kind == "window" && s.id == Some(id) && s.owner_pid == Some(owner_pid))
            .map(|s| s.reason.as_str())
    }

    pub fn reservation_skip(&self, token: &str) -> Option<&str> {
        self.skipped
            .iter()
            .find(|s| s.kind == "reservation" && s.token.as_deref() == Some(token))
            .map(|s| s.reason.as_str())
    }
}

/// A version 4 UUID in the canonical uppercase spelling Foundation's `UUID` emits.
pub fn uuid_v4(mut bytes: [u8; 16]) -> String {
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15],
    )
}

/// An eight-character suffix for display names that different producers can share.
pub fn short_nonce(bytes: [u8; 4]) -> String {
    format!(
        "{:02X}{:02X}{:02X}{:02X}",
        bytes[0], bytes[1], bytes[2], bytes[3]
    )
}

#[cfg(test)]
mod tests;
