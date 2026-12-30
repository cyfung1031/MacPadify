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
    /// Builds the key from the HID vendor and product ids and the device interface path.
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
    /// Logical value at one end of the axis (HID logical minimum).
    pub logical_min: i32,
    /// Logical value at the other end (HID logical maximum). May be below `logical_min`.
    pub logical_max: i32,
    /// Physical extent of the axis in millimetres.
    pub extent_mm: f32,
}

impl AxisInfo {
    /// Ordered logical bounds `(lo, hi)`, widened to `i64` so no `i32` pair overflows. A reversed
    /// range (`min > max`) is read over its ordered span.
    fn ordered_bounds(&self) -> (i64, i64) {
        let (a, b) = (i64::from(self.logical_min), i64::from(self.logical_max));
        (a.min(b), a.max(b))
    }

    /// Logical units across the axis, at least 1. A degenerate range (`min == max`) counts as
    /// one unit, so every conversion stays defined.
    pub fn logical_span(&self) -> i64 {
        let (lo, hi) = self.ordered_bounds();
        (hi - lo).max(1)
    }

    /// Position of `raw` along the axis, in millimetres from the logical-minimum end.
    ///
    /// Total for every input: `raw` is clamped to the logical range, arithmetic is 64-bit, a
    /// degenerate logical range maps everything to 0, and a physical extent that is not a finite
    /// positive number (no size known) maps to 0 mm. The result is always finite and within
    /// `0..=extent_mm`.
    pub fn to_mm(&self, raw: i32) -> f32 {
        let (lo, hi) = self.ordered_bounds();
        let offset = i64::from(raw).clamp(lo, hi) - lo;
        self.fraction_to_mm(offset as f64 / self.logical_span() as f64)
    }

    /// Length of `raw` logical units along the axis, in millimetres (contact width or height: a
    /// size, so there is no origin offset). Clamped to `0..=span`; a degenerate range gives 0;
    /// total like [`Self::to_mm`].
    pub fn size_to_mm(&self, raw: i32) -> f32 {
        let (lo, hi) = self.ordered_bounds();
        if hi == lo {
            // No range to measure against: a size on a degenerate axis is unknown, not full.
            return 0.0;
        }
        let span = self.logical_span();
        let units = i64::from(raw).clamp(0, span);
        self.fraction_to_mm(units as f64 / span as f64)
    }

    /// `fraction` (0..=1 of the axis) as millimetres. Non-positive or non-finite extents give 0.
    fn fraction_to_mm(&self, fraction: f64) -> f32 {
        let extent = f64::from(self.extent_mm);
        if extent.is_finite() && extent > 0.0 {
            (fraction * extent) as f32
        } else {
            0.0
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// A precision touchpad as the platform layer found it: identity, axes and capabilities.
pub struct DeviceInfo {
    /// Handle for this session.
    pub id: DeviceId,
    /// Stable identity, used to key per-device settings.
    pub key: DeviceKey,
    /// Name shown in the device picker.
    pub display_name: String,
    /// HID vendor id.
    pub vendor_id: u16,
    /// HID product id.
    pub product_id: u16,
    /// Horizontal axis (HID usage X).
    pub x: AxisInfo,
    /// Vertical axis (HID usage Y), +y towards the user.
    pub y: AxisInfo,
    /// True when the device reported no physical units and we assumed 100 × 65 mm.
    pub size_is_guess: bool,
    /// Most simultaneous contacts the device reports (HID Contact Count Maximum).
    pub max_contacts: u8,
    /// The device reports Tip Switch per contact.
    pub reports_tip_switch: bool,
    /// The device reports Confidence per contact (palm detection).
    pub reports_confidence: bool,
    /// The device reports contact width and height.
    pub reports_contact_size: bool,
    /// The device reports how hard each contact presses.
    #[serde(default)]
    pub reports_pressure: bool,
    /// The pad has a physical button (a clickpad).
    pub has_button: bool,
}

impl DeviceInfo {
    /// Physical size of the pad, millimetres.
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
            reports_pressure: false,
            has_button: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(lo: i32, hi: i32, extent_mm: f32) -> AxisInfo {
        AxisInfo {
            logical_min: lo,
            logical_max: hi,
            extent_mm,
        }
    }

    #[test]
    fn to_mm_maps_the_ends_and_middle_of_a_normal_range() {
        let a = axis(0, 1000, 100.0);
        assert_eq!(a.to_mm(0), 0.0);
        assert_eq!(a.to_mm(500), 50.0);
        assert_eq!(a.to_mm(1000), 100.0);
    }

    #[test]
    fn to_mm_does_not_overflow_on_the_full_i32_range() {
        // `max - min` and `raw - min` overflow i32 here; the conversion must still be exact.
        let a = axis(i32::MIN, i32::MAX, 100.0);
        assert_eq!(a.logical_span(), 4_294_967_295);
        assert_eq!(a.to_mm(i32::MIN), 0.0);
        assert!((a.to_mm(0) - 50.0).abs() < 1e-3);
        assert!((a.to_mm(i32::MAX) - 100.0).abs() < 1e-3);
    }

    #[test]
    fn to_mm_with_a_negative_minimum_does_not_overflow() {
        // `max - min` = i32::MAX + 1 overflows i32.
        let a = axis(-1, i32::MAX, 10.0);
        assert!((a.to_mm(i32::MAX) - 10.0).abs() < 1e-3);
        assert_eq!(a.to_mm(-1), 0.0);
    }

    #[test]
    fn to_mm_clamps_raw_values_outside_the_logical_range() {
        let a = axis(0, 1000, 100.0);
        assert_eq!(a.to_mm(-5), 0.0);
        assert_eq!(a.to_mm(i32::MIN), 0.0);
        assert_eq!(a.to_mm(1001), 100.0);
        assert_eq!(a.to_mm(i32::MAX), 100.0);
    }

    #[test]
    fn to_mm_on_a_degenerate_range_is_zero_and_finite() {
        for raw in [i32::MIN, -1, 0, 7, i32::MAX] {
            assert_eq!(axis(5, 5, 100.0).to_mm(raw), 0.0, "raw {raw}");
        }
        assert_eq!(axis(i32::MAX, i32::MAX, 100.0).logical_span(), 1);
    }

    #[test]
    fn reversed_range_converts_over_its_ordered_span() {
        // Measured from the ordered minimum (0), as the assembler always has.
        let a = axis(1000, 0, 100.0);
        assert_eq!(a.logical_span(), 1000);
        assert_eq!(a.to_mm(250), 25.0);
        assert_eq!(a.to_mm(1000), 100.0);
    }

    #[test]
    fn zero_or_negative_physical_extent_gives_zero_mm() {
        assert_eq!(axis(0, 1000, 0.0).to_mm(500), 0.0);
        assert_eq!(axis(0, 1000, -65.0).to_mm(500), 0.0);
        assert_eq!(axis(0, 1000, 0.0).size_to_mm(500), 0.0);
    }

    #[test]
    fn non_finite_physical_extent_gives_zero_mm_never_nan() {
        for extent in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let a = axis(0, 1000, extent);
            assert_eq!(a.to_mm(500), 0.0, "extent {extent}");
            assert_eq!(a.size_to_mm(500), 0.0, "extent {extent}");
        }
    }

    #[test]
    fn largest_finite_extent_stays_finite() {
        let a = axis(i32::MIN, i32::MAX, f32::MAX);
        for raw in [i32::MIN, 0, i32::MAX] {
            assert!(a.to_mm(raw).is_finite(), "raw {raw}");
        }
        assert_eq!(a.to_mm(i32::MAX), f32::MAX);
    }

    #[test]
    fn size_to_mm_is_clamped_to_zero_and_the_span() {
        let a = axis(0, 1000, 100.0);
        assert_eq!(a.size_to_mm(500), 50.0);
        assert_eq!(
            a.size_to_mm(-500),
            0.0,
            "a size has no origin: negative is 0"
        );
        assert_eq!(a.size_to_mm(i32::MIN), 0.0);
        assert_eq!(a.size_to_mm(i32::MAX), 100.0);
    }

    #[test]
    fn size_on_reversed_extreme_and_invalid_axes_stays_in_range() {
        let a = axis(i32::MAX, i32::MIN, 100.0);
        assert_eq!(a.size_to_mm(0), 0.0);
        assert_eq!(
            a.size_to_mm(i32::MAX),
            100.0 * (i32::MAX as f64 / u32::MAX as f64) as f32
        );
        for extent in [f32::NAN, f32::INFINITY, -5.0, 0.0] {
            let a = axis(0, 1000, extent);
            assert_eq!(a.size_to_mm(500), 0.0, "extent {extent}");
        }
    }

    #[test]
    fn size_on_a_degenerate_axis_is_zero() {
        let a = axis(5, 5, 100.0);
        for raw in [0, 1, 5, 6, i32::MAX] {
            assert_eq!(a.size_to_mm(raw), 0.0, "raw {raw}");
        }
    }
}
