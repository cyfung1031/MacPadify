use serde::{Deserialize, Serialize};

use crate::geom::Vec2;

/// Opaque per-session handle (Windows: the raw input `hDevice` value). Not stable across boots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct DeviceId(pub u64);

/// Stable identity used as settings key: `"vid:pid:hash"` where hash = FNV-1a 64 of the
/// device interface path (docs/SETTINGS_SPEC.md §7).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DeviceKey(pub String);

impl DeviceKey {
    pub fn new(vendor_id: u16, product_id: u16, device_path: &str) -> Self {
        DeviceKey(format!(
            "{vendor_id:04x}:{product_id:04x}:{:016x}",
            fnv1a64(device_path.as_bytes())
        ))
    }
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Logical → physical mapping of one HID axis (from HIDP_VALUE_CAPS).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct AxisInfo {
    pub logical_min: i32,
    pub logical_max: i32,
    /// Physical extent of the axis in millimetres.
    pub extent_mm: f32,
}

impl AxisInfo {
    pub fn to_mm(&self, raw: i32) -> f32 {
        let span = (self.logical_max - self.logical_min).max(1) as f32;
        (raw - self.logical_min) as f32 / span * self.extent_mm
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: DeviceId,
    pub key: DeviceKey,
    pub display_name: String,
    pub vendor_id: u16,
    pub product_id: u16,
    pub x: AxisInfo,
    pub y: AxisInfo,
    /// True when the device reported no physical units and we assumed 100 × 65 mm.
    pub size_is_guess: bool,
    pub max_contacts: u8,
    pub reports_tip_switch: bool,
    pub reports_confidence: bool,
    pub reports_contact_size: bool,
    pub has_button: bool,
}

impl DeviceInfo {
    pub fn size_mm(&self) -> Vec2 {
        Vec2::new(self.x.extent_mm, self.y.extent_mm)
    }

    /// Device used by the mock platform and tests: 1000 × 650 logical units over 100 × 65 mm.
    pub fn mock() -> Self {
        DeviceInfo {
            id: DeviceId(1),
            key: DeviceKey::new(0x0000, 0x0001, "mock"),
            display_name: "Mock Touchpad".into(),
            vendor_id: 0,
            product_id: 1,
            x: AxisInfo {
                logical_min: 0,
                logical_max: 1000,
                extent_mm: 100.0,
            },
            y: AxisInfo {
                logical_min: 0,
                logical_max: 650,
                extent_mm: 65.0,
            },
            size_is_guess: false,
            max_contacts: 5,
            reports_tip_switch: true,
            reports_confidence: true,
            reports_contact_size: false,
            has_button: true,
        }
    }
}
