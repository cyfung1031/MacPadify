use arrayvec::ArrayVec;
use serde::{Deserialize, Serialize};

use crate::device::DeviceId;
use crate::geom::Vec2;
use crate::time::Micros;

/// Most contacts one report or frame can hold. The PTP spec requires 5; some pads report up to 10.
/// Extra contacts are dropped by the parser (logged once per device).
pub const MAX_CONTACTS: usize = 10;

/// Inline contact lists: reports and frames are plain values, so the input → engine hot path
/// does no heap allocation (ARCHITECTURE.md §11).
pub type RawContacts = ArrayVec<RawContact, MAX_CONTACTS>;
pub type Contacts = ArrayVec<Contact, MAX_CONTACTS>;

/// One contact exactly as the HID report carried it (device units).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawContact {
    pub id: u32,
    pub x: i32,
    pub y: i32,
    /// HID Tip Switch (0x0D/0x42). `true` while the finger touches.
    pub tip: bool,
    /// HID Confidence (0x0D/0x47). `false` = device thinks it's a palm.
    pub confidence: bool,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

/// One WM_INPUT worth of data, before hybrid-mode stitching (docs/GESTURE_ENGINE.md §2).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawReport {
    pub device: DeviceId,
    pub t: Micros,
    /// HID Scan Time (0x0D/0x56), 100 µs units, wraps at u16.
    pub scan_time: Option<u16>,
    /// HID Contact Count (0x0D/0x54). `Some(0)` marks a continuation report in hybrid mode.
    pub contact_count: Option<u32>,
    pub contacts: RawContacts,
    /// Physical button (0x09/0x01).
    pub button: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContactPhase {
    /// First frame this id is seen.
    Down,
    Move,
    /// Last frame for this id (tip switch released or synthesized after silence).
    Up,
}

/// One contact in millimetres after assembly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Contact {
    pub id: u32,
    pub pos: Vec2,
    pub phase: ContactPhase,
    pub confidence: bool,
    pub size: Option<Vec2>,
}

/// A complete, consistent set of contacts at one instant — the engine's only input.
///
/// Snapshot contract: `contacts` lists every contact of the device still touching at `t`. A
/// contact that touched in the device's previous frame and is absent here has lifted; its `Up`
/// is included when there is room, but consumers must not rely on it. A frame may have no
/// contacts when only the physical `button` changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub device: DeviceId,
    pub t: Micros,
    pub contacts: Contacts,
    pub button: bool,
}

impl Frame {
    /// Contacts still touching (phase != Up).
    pub fn touching(&self) -> impl Iterator<Item = &Contact> {
        self.contacts.iter().filter(|c| c.phase != ContactPhase::Up)
    }
}
