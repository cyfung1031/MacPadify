//! mm → pixels and mm → wheel units. Formulas: docs/GESTURE_ENGINE.md §6.

use mp_core::{Vec2, MM_PER_INCH};

/// Speed slider (0‥1) → gain 0.5×‥2× (geometric, so the middle is 1×).
pub fn gain(speed: f32) -> f32 {
    0.5 * 4f32.powf(speed.clamp(0.0, 1.0))
}

/// Finger speed (mm/ms) at which the reference curve is centred ("1 = average speed").
pub const AVERAGE_FINGER_SPEED_MM_PER_MS: f32 = 0.08;

/// Reference drag acceleration (DistanceManager.ApplySpeedAndAcc): output 0.7‥1.5,
/// `acceleration` slider 0‥1 maps to the reference's a ∈ 0‥2. a = 0 ⇒ 1.0 (linear).
pub fn drag_acceleration(finger_speed_mm_per_ms: f32, acceleration: f32) -> f32 {
    let a = (acceleration.clamp(0.0, 1.0) * 2.0) as f64;
    if a == 0.0 {
        return 1.0;
    }
    let v = (finger_speed_mm_per_ms / AVERAGE_FINGER_SPEED_MM_PER_MS).clamp(0.0, 4.0) as f64;
    let offset = (3.0 - (0.8f64 / 0.3 - 1.0).log2()) / (2.6 * a);
    let x = 2.6 * a * (v - 1.0 + offset) - 3.0;
    (0.7 + 0.8 * sigmoid(x)) as f32
}

fn sigmoid(x: f64) -> f64 {
    let k = x.exp();
    k / (1.0 + k)
}

/// Converts mm deltas to whole pixels, carrying the fractional remainder (reference `_decimalX`).
#[derive(Debug, Default, Clone)]
pub struct SubpixelAccumulator {
    rem: Vec2,
}

impl SubpixelAccumulator {
    pub fn push_px(&mut self, px: Vec2) -> (i32, i32) {
        let total = px + self.rem;
        let (x, y) = (total.x.trunc(), total.y.trunc());
        self.rem = Vec2::new(total.x - x, total.y - y);
        (x as i32, y as i32)
    }

    pub fn reset(&mut self) {
        self.rem = Vec2::ZERO;
    }
}

pub fn mm_to_px(mm: Vec2, dpi: f32) -> Vec2 {
    mm.scale(dpi / MM_PER_INCH)
}

/// Scroll speed slider → mm of finger travel per wheel notch (120 units). Faster = fewer mm.
pub fn mm_per_notch(scroll_speed: f32) -> f32 {
    8.0 / gain(scroll_speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gain_midpoint_is_identity() {
        assert!((gain(0.5) - 1.0).abs() < 1e-6);
        assert!((gain(0.0) - 0.5).abs() < 1e-6);
        assert!((gain(1.0) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn acceleration_stays_in_reference_band() {
        for v in [0.0, 0.04, 0.08, 0.2, 1.0] {
            let k = drag_acceleration(v, 0.5);
            assert!((0.7..=1.5).contains(&k), "v={v} k={k}");
        }
        assert_eq!(drag_acceleration(0.3, 0.0), 1.0);
        assert!(drag_acceleration(0.3, 0.5) > drag_acceleration(0.01, 0.5));
    }

    #[test]
    fn subpixel_remainder_is_carried() {
        let mut acc = SubpixelAccumulator::default();
        assert_eq!(acc.push_px(Vec2::new(0.6, -0.6)), (0, 0));
        assert_eq!(acc.push_px(Vec2::new(0.6, -0.6)), (1, -1));
    }
}
