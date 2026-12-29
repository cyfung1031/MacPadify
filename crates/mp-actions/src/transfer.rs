//! mm → pixels and mm → wheel units. Formulas: docs/GESTURE_ENGINE.md §6.
//!
//! Every public curve is total: non-finite inputs fall back to the SETTINGS_SPEC default
//! (sliders) or to zero (motion), out-of-range sliders are clamped, and outputs are always
//! finite. The curves are fed by user input and by sensor data, so none of them may panic
//! or produce NaN.

use mp_core::{Vec2, MM_PER_INCH};

/// DPI assumed when the context carries none (Windows' `USER_DEFAULT_SCREEN_DPI`).
pub const DEFAULT_DPI: f32 = 96.0;

/// Largest pixel delta (per axis, per frame) that is ever emitted. At 2^14 the f32 rounding of
/// `px + remainder` stays below 0.002 px, so the sub-pixel split in `SubpixelAccumulator` keeps
/// its fraction (at 1e9 a 0.3 px remainder is rounded away entirely).
pub const MAX_FRAME_PX: f32 = 16_384.0;

/// Upper bound of `dragging.smoothing_frames` (`mp-config::validate` clamps to 1‥=10).
pub const MAX_SMOOTHING_FRAMES: usize = 10;

/// Chunks of at most `MAX_FRAME_PX` per axis that a smoothing tail needs:
/// `ceil((MAX_SMOOTHING_FRAMES − 1) / 2)` plus one for the sub-pixel remainder.
pub const MAX_TAIL_CHUNKS: usize = MAX_SMOOTHING_FRAMES / 2 + 1;

/// Average finger speed in mm/ms, the centre of the reference acceleration curve.
pub const AVERAGE_FINGER_SPEED_MM_PER_MS: f32 = 0.08;

/// Settings slider in 0‥1. Non-finite input yields `default` (the SETTINGS_SPEC default).
fn slider(v: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, 1.0)
    } else {
        default
    }
}

/// Clamps a pixel component to ±`MAX_FRAME_PX`, mapping NaN to zero.
fn sanitize_px(v: f32) -> f32 {
    if v.is_nan() {
        0.0
    } else {
        v.clamp(-MAX_FRAME_PX, MAX_FRAME_PX)
    }
}

/// Speed slider (0‥1) → gain 0.5×‥2× (geometric, so the middle is 1×).
/// Non-finite input is treated as the default 0.5 (1×). Monotonic in `speed`.
pub fn gain(speed: f32) -> f32 {
    0.5 * 4f32.powf(slider(speed, 0.5))
}

/// Reference drag acceleration (DistanceManager.ApplySpeedAndAcc): output 0.7‥1.5,
/// `acceleration` slider 0‥1 maps to the reference's a ∈ 0‥2. a = 0 ⇒ 1.0 (linear).
///
/// `finger_speed_mm_per_ms` is clamped to 0‥4 × average speed; NaN counts as 0.
/// Monotonic non-decreasing in speed for every slider value.
///
/// Continuity at the slider's lowest end: the raw sigmoid tends to ≈0.959 as a → 0⁺, but a = 0 is
/// defined as exactly 1.0 (spec). To close that gap, the sigmoid's deviation from 1.0 is scaled by
/// `min(a, 1)`: a ≥ 1 (the default a = 1 included) is unchanged, and a → 0⁺ approaches 1.0.
/// Scaling a value in the band toward 1.0 keeps the output in 0.7‥1.5 and monotone in speed.
pub fn drag_acceleration(finger_speed_mm_per_ms: f32, acceleration: f32) -> f32 {
    let a = (slider(acceleration, 0.5) * 2.0) as f64;
    if a == 0.0 {
        return 1.0;
    }
    // NaN counts as standing still; ±inf clamp like any other out-of-range speed.
    let speed = if finger_speed_mm_per_ms.is_nan() {
        0.0
    } else {
        finger_speed_mm_per_ms
    };
    let v = (speed / AVERAGE_FINGER_SPEED_MM_PER_MS).clamp(0.0, 4.0) as f64;
    let offset = (3.0 - (0.8f64 / 0.3 - 1.0).log2()) / (2.6 * a);
    let x = 2.6 * a * (v - 1.0 + offset) - 3.0;
    let raw = 0.7 + 0.8 * sigmoid(x);
    (1.0 + a.min(1.0) * (raw - 1.0)) as f32
}

/// Logistic function, evaluated without overflow for any finite `x`.
fn sigmoid(x: f64) -> f64 {
    if x >= 0.0 {
        1.0 / (1.0 + (-x).exp())
    } else {
        let e = x.exp();
        e / (1.0 + e)
    }
}

/// One drag frame: finger delta (mm) → pixel delta (sub-pixel, not yet rounded).
/// `px = mm × dpi/25.4 × gain(cursor_speed) × drag_acceleration(speed, cursor_acceleration)`.
/// `speed_mm_per_ms` is the frame's finger speed; `dpi` falls back to `DEFAULT_DPI` when unusable.
/// The combined factor is applied before the single clamp, so the result is always within
/// ±`MAX_FRAME_PX` per axis.
pub fn drag_px(
    delta_mm: Vec2,
    speed_mm_per_ms: f32,
    cursor_speed: f32,
    cursor_acceleration: f32,
    dpi: f32,
) -> Vec2 {
    let k = px_per_mm(dpi)
        * gain(cursor_speed)
        * drag_acceleration(speed_mm_per_ms, cursor_acceleration);
    Vec2::new(sanitize_px(delta_mm.x * k), sanitize_px(delta_mm.y * k))
}

/// Pointer speed relative to the finger at the slowest: at the middle of the slider a finger moves
/// the pointer twice as far as it moves itself, on a screen of true size.
const POINTER_BASE: f32 = 2.0;
/// Below this finger speed (mm/ms) the pointer is not accelerated: aiming stays exact.
const POINTER_SLOW: f32 = 0.03;
/// From this finger speed on, acceleration is complete, mm/ms.
const POINTER_FAST: f32 = 0.4;
/// Acceleration adds up to this many times the slow speed, with the slider at its end.
const POINTER_MAX_BOOST: f32 = 4.0;

/// Pointer acceleration: 1 for a slow finger, rising smoothly to `1 + 4 × acceleration` for a fast
/// one. Monotonic in both. Non-finite speed counts as standing still.
pub fn pointer_acceleration(speed_mm_per_ms: f32, acceleration: f32) -> f32 {
    let v = if speed_mm_per_ms.is_finite() {
        speed_mm_per_ms
    } else {
        0.0
    };
    let x = ((v - POINTER_SLOW) / (POINTER_FAST - POINTER_SLOW)).clamp(0.0, 1.0);
    1.0 + POINTER_MAX_BOOST * slider(acceleration, 0.5) * x * x * (3.0 - 2.0 * x)
}

/// One pointer frame: finger delta (mm) → pixel delta (sub-pixel, not yet rounded).
/// `px = mm × dpi/25.4 × 2 × gain(tracking_speed) × pointer_acceleration(speed, acceleration)`,
/// within ±`MAX_FRAME_PX` per axis.
pub fn pointer_px(
    delta_mm: Vec2,
    speed_mm_per_ms: f32,
    tracking_speed: f32,
    acceleration: f32,
    dpi: f32,
) -> Vec2 {
    let k = px_per_mm(dpi)
        * POINTER_BASE
        * gain(tracking_speed)
        * pointer_acceleration(speed_mm_per_ms, acceleration);
    Vec2::new(sanitize_px(delta_mm.x * k), sanitize_px(delta_mm.y * k))
}

/// One scroll frame: finger delta (mm) → wheel units (1/120 notch): `x` for the horizontal wheel
/// (+ scrolls right), `y` for the vertical one (+ scrolls up). `natural`: the content follows the
/// fingers.
pub fn wheel_units(delta_mm: Vec2, scroll_speed: f32, natural: bool) -> Vec2 {
    let k = 120.0 / mm_per_notch(scroll_speed) * if natural { 1.0 } else { -1.0 };
    Vec2::new(sanitize_px(-delta_mm.x * k), sanitize_px(delta_mm.y * k))
}

/// A zoom by this factor is one notch of the wheel.
const ZOOM_PER_NOTCH: f32 = 1.2;

/// A pinch's scale change → wheel units (1/120 notch) with Ctrl, + zooms in. The logarithm makes
/// a pinch and its reverse cancel out. A scale that is not a positive number gives zero.
pub fn zoom_units(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 {
        sanitize_px(120.0 * scale.ln() / ZOOM_PER_NOTCH.ln())
    } else {
        0.0
    }
}

/// Pixels per millimetre at `dpi`; non-finite or non-positive DPI falls back to `DEFAULT_DPI`.
fn px_per_mm(dpi: f32) -> f32 {
    let dpi = if dpi.is_finite() && dpi > 0.0 {
        dpi
    } else {
        DEFAULT_DPI
    };
    dpi / MM_PER_INCH
}

/// Converts mm deltas to pixels at `dpi` (linear, sub-pixel). Non-finite or non-positive DPI
/// falls back to `DEFAULT_DPI`; NaN components become zero; magnitudes clamp to `MAX_FRAME_PX`.
pub fn mm_to_px(mm: Vec2, dpi: f32) -> Vec2 {
    let k = px_per_mm(dpi);
    Vec2::new(sanitize_px(mm.x * k), sanitize_px(mm.y * k))
}

/// Converts pixel deltas to whole pixels, carrying the fractional remainder (reference `_decimalX`).
/// Every unit of input is eventually emitted: `Σ output + remainder == Σ input` (up to f32 rounding).
#[derive(Debug, Default, Clone)]
pub struct SubpixelAccumulator {
    rem: Vec2,
}

impl SubpixelAccumulator {
    /// Adds `px` to the carried remainder and returns the whole pixels to send now.
    /// The remainder stays in (-1, 1) per axis. NaN input contributes zero; huge input is clamped.
    pub fn push_px(&mut self, px: Vec2) -> (i32, i32) {
        let total = Vec2::new(
            sanitize_px(px.x) + self.rem.x,
            sanitize_px(px.y) + self.rem.y,
        );
        let (x, y) = (total.x.trunc(), total.y.trunc());
        self.rem = Vec2::new(total.x - x, total.y - y);
        (x as i32, y as i32)
    }

    /// Emits the leftover remainder rounded to nearest and clears it, so a finished gesture
    /// is within half a pixel of its exact total per axis.
    pub fn finish(&mut self) -> (i32, i32) {
        let out = (self.rem.x.round() as i32, self.rem.y.round() as i32);
        self.rem = Vec2::ZERO;
        out
    }

    /// Drops the remainder (new gesture).
    pub fn reset(&mut self) {
        self.rem = Vec2::ZERO;
    }
}

/// `dragging.smoothing_frames`: averages the last N frames of pixel motion.
///
/// The windowed average lags the input, so the motion not yet emitted is tracked in `owed`.
/// `flush` hands that out when the drag ends, so smoothing never drops distance. With inputs
/// bounded by `MAX_FRAME_PX`, `owed` is at most `(N − 1) / 2 × MAX_FRAME_PX` per axis (4.5× for
/// N = 10), so the tail can exceed one frame's bound: callers emit it in chunks
/// ([`MAX_TAIL_CHUNKS`]).
#[derive(Debug, Default, Clone)]
pub struct FrameSmoother {
    history: [Vec2; MAX_SMOOTHING_FRAMES],
    next: usize,
    owed: Vec2,
}

impl FrameSmoother {
    /// Records one frame and returns the average of the last `frames` frames (clamped to 1‥=10).
    /// Frames before the first push count as zero, so the output ramps up from rest.
    pub fn push(&mut self, px: Vec2, frames: usize) -> Vec2 {
        // NaN must not reach `owed`, where it would stick for the rest of the gesture.
        let px = Vec2::new(sanitize_px(px.x), sanitize_px(px.y));
        let n = frames.clamp(1, MAX_SMOOTHING_FRAMES);
        self.history[self.next] = px;
        self.next = (self.next + 1) % MAX_SMOOTHING_FRAMES;
        let mut sum = Vec2::ZERO;
        for back in 1..=n {
            sum += self.history[(self.next + MAX_SMOOTHING_FRAMES - back) % MAX_SMOOTHING_FRAMES];
        }
        let avg = sum.scale(1.0 / n as f32);
        self.owed += px;
        self.owed = self.owed - avg;
        avg
    }

    /// Returns the motion still owed by the window and clears it. Call at End.
    pub fn flush(&mut self) -> Vec2 {
        std::mem::take(&mut self.owed)
    }

    /// Clears the window and the owed motion (new gesture).
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

/// mm → wheel units per notch (120). Scroll speed slider → mm of finger travel per notch;
/// faster = fewer mm. Always in 4‥16 mm for valid sliders.
pub fn mm_per_notch(scroll_speed: f32) -> f32 {
    8.0 / gain(scroll_speed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic sample set: boundaries, specials, and a dense sweep.
    fn samples() -> Vec<f32> {
        let mut v = vec![
            0.0,
            -0.0,
            1e-30,
            -1e-30,
            0.5,
            -0.5,
            1.0,
            -1.0,
            2.0,
            1e6,
            -1e6,
            1e30,
            -1e30,
            f32::MAX,
            f32::MIN,
            f32::MIN_POSITIVE,
            f32::EPSILON,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
        ];
        v.extend((0..=200).map(|i| -0.25 + i as f32 * 0.0125));
        v
    }

    fn assert_finite(v: f32, what: &str) {
        assert!(v.is_finite(), "{what} produced {v}");
    }

    // ── gain ──

    #[test]
    fn gain_midpoint_is_identity() {
        assert!((gain(0.5) - 1.0).abs() < 1e-6);
        assert!((gain(0.0) - 0.5).abs() < 1e-6);
        assert!((gain(1.0) - 2.0).abs() < 1e-6);
    }

    #[test]
    fn gain_clamps_out_of_range_sliders_to_endpoints() {
        assert_eq!(gain(-5.0), gain(0.0));
        assert_eq!(gain(42.0), gain(1.0));
        assert_eq!(gain(f32::MAX), gain(1.0));
        assert_eq!(gain(f32::MIN), gain(0.0));
    }

    #[test]
    fn gain_non_finite_slider_uses_neutral_default() {
        assert_eq!(gain(f32::NAN), gain(0.5));
        assert_eq!(gain(f32::INFINITY), gain(0.5));
        assert_eq!(gain(f32::NEG_INFINITY), gain(0.5));
    }

    #[test]
    fn gain_is_finite_positive_and_monotonic_over_samples() {
        let mut prev = 0.0f32;
        for s in samples() {
            let g = gain(s);
            assert_finite(g, "gain");
            assert!((0.5..=2.0).contains(&g), "gain({s}) = {g}");
        }
        for i in 0..=1000 {
            let g = gain(i as f32 / 1000.0);
            assert!(g >= prev, "gain not monotonic at {i}");
            prev = g;
        }
    }

    // ── drag acceleration ──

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
    fn acceleration_approaches_one_as_slider_goes_to_zero() {
        for v in samples() {
            let k = drag_acceleration(v, 1e-6);
            assert!((k - 1.0).abs() < 1e-3, "speed {v}: {k}");
        }
    }

    #[test]
    fn acceleration_at_default_slider_matches_raw_sigmoid() {
        // Slider 0.5 ⇒ a = 1 ⇒ min(a, 1) = 1: the blend leaves the reference curve untouched.
        let a = 1.0f64;
        let offset = (3.0 - (0.8f64 / 0.3 - 1.0).log2()) / (2.6 * a);
        for v in samples() {
            // NaN counts as standing still, as in drag_acceleration.
            let speed = if v.is_nan() { 0.0 } else { f64::from(v) };
            let norm = (speed / f64::from(AVERAGE_FINGER_SPEED_MM_PER_MS)).clamp(0.0, 4.0);
            let x = 2.6 * a * (norm - 1.0 + offset) - 3.0;
            let raw = 0.7 + 0.8 / (1.0 + (-x).exp());
            let k = f64::from(drag_acceleration(v, 0.5));
            assert!((k - raw).abs() < 1e-5, "speed {v}: {k} vs {raw}");
        }
    }

    #[test]
    fn zero_acceleration_slider_is_exactly_linear_at_any_speed() {
        for v in samples() {
            assert_eq!(drag_acceleration(v, 0.0), 1.0, "speed {v}");
        }
    }

    #[test]
    fn acceleration_is_finite_and_in_band_for_all_inputs() {
        for s in samples() {
            for v in samples() {
                let k = drag_acceleration(v, s);
                assert_finite(k, "drag_acceleration");
                assert!((0.7..=1.5).contains(&k), "speed={v} accel={s} k={k}");
            }
        }
    }

    #[test]
    fn acceleration_is_monotonic_in_speed_for_every_slider_value() {
        for i in 0..=20 {
            let accel = i as f32 / 20.0;
            let mut prev = f32::MIN;
            for j in 0..=400 {
                let speed = j as f32 * 0.005; // 0 ‥ 2 mm/ms, covers the 4× clamp
                let k = drag_acceleration(speed, accel);
                assert!(k >= prev, "accel={accel} speed={speed}: {k} < {prev}");
                prev = k;
            }
        }
    }

    #[test]
    fn acceleration_is_continuous_in_speed() {
        // Largest step between adjacent 0.1 %-of-average samples must be tiny.
        for i in 0..=20 {
            let accel = i as f32 / 20.0;
            let mut prev = drag_acceleration(0.0, accel);
            for j in 1..=4000 {
                let speed = j as f32 * AVERAGE_FINGER_SPEED_MM_PER_MS * 0.001;
                let k = drag_acceleration(speed, accel);
                // Steepest slope at a = 2 is ≈ 0.2 × 5.2 per (0.001 × average speed) step.
                assert!(
                    (k - prev).abs() < 2e-3,
                    "accel={accel} jump {prev} -> {k} at speed {speed}"
                );
                prev = k;
            }
        }
    }

    #[test]
    fn acceleration_speed_is_clamped_to_four_times_average() {
        for accel in [0.1f32, 0.5, 1.0] {
            let at_cap = drag_acceleration(4.0 * AVERAGE_FINGER_SPEED_MM_PER_MS, accel);
            assert!((drag_acceleration(100.0, accel) - at_cap).abs() < 1e-6);
            assert!((drag_acceleration(f32::INFINITY, accel) - at_cap).abs() < 1e-6);
        }
    }

    #[test]
    fn acceleration_negative_or_nan_speed_behaves_as_zero_speed() {
        for accel in [0.1f32, 0.5, 1.0] {
            let zero = drag_acceleration(0.0, accel);
            assert_eq!(drag_acceleration(-3.0, accel), zero);
            assert_eq!(drag_acceleration(f32::NAN, accel), zero);
            assert_eq!(drag_acceleration(f32::NEG_INFINITY, accel), zero);
        }
    }

    #[test]
    fn acceleration_non_finite_slider_uses_neutral_default() {
        for v in [0.0f32, 0.08, 0.5] {
            assert_eq!(drag_acceleration(v, f32::NAN), drag_acceleration(v, 0.5));
            assert_eq!(
                drag_acceleration(v, f32::INFINITY),
                drag_acceleration(v, 0.5)
            );
        }
    }

    #[test]
    fn acceleration_at_largest_slider_stays_finite() {
        // a = 2: the sigmoid argument is largest here; it must not overflow to NaN.
        assert_finite(drag_acceleration(f32::MAX, 1.0), "max speed");
        assert!(
            (drag_acceleration(4.0 * AVERAGE_FINGER_SPEED_MM_PER_MS, 1.0)
                - drag_acceleration(1e9, 1.0))
            .abs()
                < 1e-6
        );
    }

    // ── pixel conversion ──

    #[test]
    fn mm_to_px_uses_dpi_over_25_4() {
        let px = mm_to_px(Vec2::new(25.4, -25.4), 96.0);
        assert!(
            (px.x - 96.0).abs() < 1e-4 && (px.y + 96.0).abs() < 1e-4,
            "{px:?}"
        );
    }

    #[test]
    fn mm_to_px_falls_back_to_default_dpi_when_unusable() {
        let expected = mm_to_px(Vec2::new(10.0, 10.0), DEFAULT_DPI);
        for dpi in [0.0, -120.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(mm_to_px(Vec2::new(10.0, 10.0), dpi), expected, "dpi {dpi}");
        }
    }

    #[test]
    fn mm_to_px_is_finite_and_bounded_for_all_inputs() {
        for x in samples() {
            for dpi in [0.0, 96.0, 1e9, f32::MAX, f32::NAN, f32::INFINITY] {
                let px = mm_to_px(Vec2::new(x, -x), dpi);
                for c in [px.x, px.y] {
                    assert_finite(c, "mm_to_px");
                    assert!(c.abs() <= MAX_FRAME_PX, "{c}");
                }
            }
        }
    }

    #[test]
    fn mm_to_px_nan_component_becomes_zero_without_affecting_other_axis() {
        let px = mm_to_px(Vec2::new(f32::NAN, 25.4), 96.0);
        assert_eq!(px.x, 0.0);
        assert!((px.y - 96.0).abs() < 1e-4);
    }

    #[test]
    fn drag_px_is_finite_for_all_inputs() {
        for d in samples() {
            for speed in samples() {
                for cs in [0.0f32, 0.5, 1.0, f32::NAN] {
                    let px = drag_px(Vec2::new(d, d), speed, cs, 0.5, 96.0);
                    assert_finite(px.x, "drag_px.x");
                    assert_finite(px.y, "drag_px.y");
                }
            }
        }
    }

    #[test]
    fn drag_px_scales_linearly_with_distance_at_fixed_speed() {
        let one = drag_px(Vec2::new(1.0, 0.0), 0.08, 0.5, 0.0, 96.0);
        let three = drag_px(Vec2::new(3.0, 0.0), 0.08, 0.5, 0.0, 96.0);
        assert!((three.x - 3.0 * one.x).abs() < 1e-3);
    }

    #[test]
    fn drag_px_applies_gain_and_acceleration_multiplicatively() {
        let base = mm_to_px(Vec2::new(2.0, 0.0), 96.0);
        let k = gain(0.8) * drag_acceleration(0.2, 0.7);
        let got = drag_px(Vec2::new(2.0, 0.0), 0.2, 0.8, 0.7, 96.0);
        assert!((got.x - base.x * k).abs() < 1e-3);
    }

    #[test]
    fn mm_per_notch_is_finite_and_within_spec_range() {
        for s in samples() {
            let m = mm_per_notch(s);
            assert_finite(m, "mm_per_notch");
            assert!((4.0..=16.0).contains(&m), "mm_per_notch({s}) = {m}");
        }
        assert!(
            mm_per_notch(1.0) < mm_per_notch(0.0),
            "faster slider = fewer mm per notch"
        );
    }

    // ── sub-pixel accumulation ──

    #[test]
    fn subpixel_remainder_is_carried() {
        let mut acc = SubpixelAccumulator::default();
        assert_eq!(acc.push_px(Vec2::new(0.6, -0.6)), (0, 0));
        assert_eq!(acc.push_px(Vec2::new(0.6, -0.6)), (1, -1));
    }

    #[test]
    fn subpixel_sum_is_conserved_over_many_frames() {
        // Irregular fractional steps must add up exactly: no motion is lost.
        let mut acc = SubpixelAccumulator::default();
        let (mut sx, mut sy) = (0.0f64, 0.0f64);
        let (mut ox, mut oy) = (0i64, 0i64);
        for i in 0..5000u32 {
            let px = Vec2::new(
                (i as f32 * 0.37).sin() * 3.3 + 0.11,
                (i as f32 * 0.91).cos() * -2.7 - 0.05,
            );
            let (dx, dy) = acc.push_px(px);
            sx += px.x as f64;
            sy += px.y as f64;
            ox += dx as i64;
            oy += dy as i64;
        }
        let (rx, ry) = (acc.rem.x as f64, acc.rem.y as f64);
        assert!(
            (sx - (ox as f64 + rx)).abs() < 1e-2,
            "x: in {sx} out {ox} rem {rx}"
        );
        assert!(
            (sy - (oy as f64 + ry)).abs() < 1e-2,
            "y: in {sy} out {oy} rem {ry}"
        );
        assert!(rx.abs() < 1.0 && ry.abs() < 1.0);
    }

    #[test]
    fn subpixel_split_stays_exact_at_the_frame_clamp() {
        // A carried fraction must survive a frame at the clamp (rounding < 0.002 px).
        let mut acc = SubpixelAccumulator::default();
        let (x0, _) = acc.push_px(Vec2::new(0.3, 0.0));
        let (x1, _) = acc.push_px(Vec2::new(MAX_FRAME_PX, 0.0));
        let total = f64::from(x0) + f64::from(x1) + f64::from(acc.rem.x);
        assert!(
            (total - (0.3 + f64::from(MAX_FRAME_PX))).abs() < 2e-3,
            "total {total}"
        );
    }

    #[test]
    fn subpixel_slow_constant_motion_eventually_moves() {
        let mut acc = SubpixelAccumulator::default();
        let moved: i32 = (0..100).map(|_| acc.push_px(Vec2::new(0.1, 0.0)).0).sum();
        assert_eq!(moved, 10);
    }

    #[test]
    fn subpixel_nan_is_dropped_and_never_poisons_later_frames() {
        let mut acc = SubpixelAccumulator::default();
        assert_eq!(acc.push_px(Vec2::new(f32::NAN, f32::NAN)), (0, 0));
        assert_eq!(acc.push_px(Vec2::new(2.0, 2.0)), (2, 2));
        assert_eq!(acc.push_px(Vec2::new(0.5, 0.5)), (0, 0));
    }

    #[test]
    fn subpixel_infinite_input_is_clamped_and_state_stays_finite() {
        let mut acc = SubpixelAccumulator::default();
        let (x, y) = acc.push_px(Vec2::new(f32::INFINITY, f32::NEG_INFINITY));
        assert_eq!((x, y), (MAX_FRAME_PX as i32, -(MAX_FRAME_PX as i32)));
        assert_eq!(acc.push_px(Vec2::new(0.25, 0.25)), (0, 0));
        assert!(acc.rem.x.is_finite() && acc.rem.y.is_finite());
    }

    #[test]
    fn subpixel_finish_rounds_remainder_and_clears_it() {
        let mut acc = SubpixelAccumulator::default();
        acc.push_px(Vec2::new(0.7, -0.4));
        assert_eq!(acc.finish(), (1, 0));
        assert_eq!(acc.finish(), (0, 0));
    }

    #[test]
    fn subpixel_reset_drops_remainder() {
        let mut acc = SubpixelAccumulator::default();
        acc.push_px(Vec2::new(0.9, 0.9));
        acc.reset();
        assert_eq!(acc.push_px(Vec2::new(0.2, 0.2)), (0, 0));
        assert_eq!(acc.finish(), (0, 0));
    }

    // ── frame smoothing ──

    #[test]
    fn smoother_with_one_frame_is_identity_and_owes_nothing() {
        let mut s = FrameSmoother::default();
        for v in [1.5f32, -2.0, 0.0, 7.25] {
            assert_eq!(s.push(Vec2::new(v, -v), 1), Vec2::new(v, -v));
        }
        assert_eq!(s.flush(), Vec2::ZERO);
    }

    #[test]
    fn smoother_spreads_an_impulse_over_the_window() {
        let mut s = FrameSmoother::default();
        let out: Vec<f32> = (0..4)
            .map(|i| s.push(Vec2::new(if i == 0 { 8.0 } else { 0.0 }, 0.0), 4).x)
            .collect();
        assert_eq!(out, vec![2.0, 2.0, 2.0, 2.0]);
        assert_eq!(s.flush(), Vec2::ZERO);
    }

    #[test]
    fn smoother_ramps_up_from_rest_for_constant_input() {
        let mut s = FrameSmoother::default();
        let out: Vec<f32> = (0..5).map(|_| s.push(Vec2::new(4.0, 0.0), 4).x).collect();
        assert_eq!(out, vec![1.0, 2.0, 3.0, 4.0, 4.0]);
    }

    #[test]
    fn smoother_conserves_distance_including_flushed_tail() {
        for frames in 1..=MAX_SMOOTHING_FRAMES + 3 {
            let mut s = FrameSmoother::default();
            let (mut total_in, mut total_out) = (Vec2::ZERO, Vec2::ZERO);
            for i in 0..237u32 {
                let px = Vec2::new((i as f32 * 0.7).sin() * 5.0, (i as f32 * 0.3).cos() * -4.0);
                total_in += px;
                total_out += s.push(px, frames);
            }
            total_out += s.flush();
            assert!(
                (total_in.x - total_out.x).abs() < 1e-2,
                "frames={frames}: {total_in:?} vs {total_out:?}"
            );
            assert!(
                (total_in.y - total_out.y).abs() < 1e-2,
                "frames={frames}: {total_in:?} vs {total_out:?}"
            );
        }
    }

    #[test]
    fn smoother_clamps_window_length() {
        let mut zero = FrameSmoother::default();
        let mut one = FrameSmoother::default();
        let mut big = FrameSmoother::default();
        let mut max = FrameSmoother::default();
        for v in [3.0f32, -1.0, 2.0] {
            let p = Vec2::new(v, v);
            assert_eq!(zero.push(p, 0), one.push(p, 1), "0 frames behaves like 1");
            assert_eq!(
                big.push(p, 99),
                max.push(p, MAX_SMOOTHING_FRAMES),
                "oversized window clamps to max"
            );
        }
    }

    #[test]
    fn smoother_output_never_exceeds_largest_input() {
        let mut s = FrameSmoother::default();
        for i in 0..500u32 {
            let v = if i % 7 == 0 { 9.0 } else { -3.0 };
            let out = s.push(Vec2::new(v, v), 10);
            assert!(out.x.abs() <= 9.0 + 1e-4, "{out:?}");
        }
    }

    #[test]
    fn smoother_nan_input_is_dropped_and_does_not_poison_the_tail() {
        let mut s = FrameSmoother::default();
        s.push(Vec2::new(f32::NAN, 2.0), 4);
        let flushed = s.flush();
        assert!(
            flushed.x.is_finite() && flushed.y.is_finite(),
            "{flushed:?}"
        );
        assert_eq!(s.push(Vec2::new(3.0, 0.0), 1), Vec2::new(3.0, 0.0));
    }

    #[test]
    fn smoother_reset_forgets_history_and_owed_motion() {
        let mut s = FrameSmoother::default();
        s.push(Vec2::new(10.0, 10.0), 5);
        s.reset();
        assert_eq!(s.flush(), Vec2::ZERO);
        assert_eq!(s.push(Vec2::new(5.0, 0.0), 1), Vec2::new(5.0, 0.0));
    }

    #[test]
    fn drag_px_bound_holds_after_gain_and_acceleration() {
        // Review ACT-01: the clamp applies to the combined factor, not before it.
        for mm in [1.0e3f32, 1.0e6, f32::MAX, f32::INFINITY] {
            let px = drag_px(Vec2::new(mm, -mm), 4.0, 1.0, 1.0, 400.0);
            assert_eq!(px.x, MAX_FRAME_PX, "{mm}");
            assert_eq!(px.y, -MAX_FRAME_PX, "{mm}");
        }
    }
}
