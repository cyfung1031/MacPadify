//! Clamping + conflict resolution. docs/SETTINGS_SPEC.md §9.
//! Run after every load and every edit; the UI renders the returned warnings under the rows.

use serde::{Deserialize, Serialize};

use crate::schema::*;

/// A forced change. `key` is the TOML path of the row the UI shows the note under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    pub key: String,
    /// i18n message id (`crates/mp-settings/i18n/*.ftl`).
    pub message_id: String,
}

impl Warning {
    fn new(key: &str, message_id: &str) -> Self {
        Warning {
            key: key.into(),
            message_id: message_id.into(),
        }
    }
}

/// Clamp every numeric field into range and resolve cross-field conflicts in place.
pub fn normalize(s: &mut Settings) -> Vec<Warning> {
    let mut w = Vec::new();
    clamp_ranges(s);

    // Rule 1: three-finger drag owns three-finger motion.
    if s.dragging.style == DragStyle::ThreeFinger {
        let g = &mut s.gestures;
        for (key, choice) in [
            (
                "gestures.swipe_between_desktops",
                &mut g.swipe_between_desktops,
            ),
            ("gestures.mission_control", &mut g.mission_control),
            ("gestures.app_expose", &mut g.app_expose),
        ] {
            if *choice == FingerChoice::Three {
                *choice = FingerChoice::Four;
                w.push(Warning::new(key, "warn-moved-to-four-fingers-drag"));
            }
        }
        if matches!(
            g.swipe_between_pages,
            PageSwipe::Three | PageSwipe::TwoOrThree
        ) {
            g.swipe_between_pages = PageSwipe::TwoFingerScroll;
            w.push(Warning::new(
                "gestures.swipe_between_pages",
                "warn-pages-two-fingers-drag",
            ));
        }
    }

    // Rule 2: only one horizontal gesture per finger count; desktops win over pages.
    // (Mission Control = up, App Exposé = down, so vertical gestures never collide.)
    let g = &mut s.gestures;
    if g.swipe_between_desktops == FingerChoice::Three
        && matches!(
            g.swipe_between_pages,
            PageSwipe::Three | PageSwipe::TwoOrThree
        )
    {
        g.swipe_between_pages = PageSwipe::TwoFingerScroll;
        w.push(Warning::new(
            "gestures.swipe_between_pages",
            "warn-pages-conflict-desktops",
        ));
    }

    // Rule 5 is runtime (hook install failure) and reported by the agent, not here.
    w
}

fn clamp_ranges(s: &mut Settings) {
    fn unit(v: &mut f32) {
        *v = if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.5
        };
    }
    fn range(v: &mut f32, lo: f32, hi: f32, default: f32) {
        *v = if v.is_finite() {
            v.clamp(lo, hi)
        } else {
            default
        };
    }

    let p = &mut s.point_click;
    unit(&mut p.tracking_speed);
    unit(&mut p.acceleration);
    unit(&mut p.haptic_intensity);
    unit(&mut s.scroll_zoom.scroll_speed);

    let d = &mut s.dragging;
    unit(&mut d.cursor_speed);
    unit(&mut d.cursor_acceleration);
    d.release_delay_ms = d.release_delay_ms.min(2000);
    range(&mut d.start_distance_mm, 0.5, 10.0, 2.0);
    range(&mut d.max_jump_mm, 0.0, 30.0, 0.0);
    d.smoothing_frames = d.smoothing_frames.clamp(1, 10);

    for dev in s.devices.values_mut() {
        if let Some(v) = dev.tracking_speed.as_mut() {
            unit(v);
        }
        if let Some(v) = dev.dragging_cursor_speed.as_mut() {
            unit(v);
        }
    }

    let a = &mut s.advanced;
    a.tap_max_duration_ms = a.tap_max_duration_ms.clamp(50, 500);
    range(&mut a.tap_max_travel_mm, 0.2, 5.0, 1.5);
    a.double_tap_window_ms = a.double_tap_window_ms.clamp(100, 800);
    a.finger_settle_ms = a.finger_settle_ms.clamp(0, 200);
    range(&mut a.swipe_min_distance_mm, 3.0, 50.0, 12.0);
    range(&mut a.swipe_direction_ratio, 1.0, 5.0, 1.6);
    range(&mut a.edge_zone_mm, 1.0, 20.0, 6.0);
    range(&mut a.pinch_min_scale, 0.02, 1.0, 0.12);
    range(&mut a.rotate_min_deg, 5.0, 90.0, 20.0);
    range(&mut a.thumb_zone_mm, 0.0, 40.0, 15.0);
    a.gesture_cooldown_ms = a.gesture_cooldown_ms.min(2000);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_already_normal() {
        let mut s = Settings::default();
        let before = s.clone();
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s, before);
    }

    #[test]
    fn three_finger_drag_forces_four_finger_swipes() {
        let mut s = Settings::default();
        s.gestures.mission_control = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::TwoOrThree;
        let w = normalize(&mut s);
        assert_eq!(s.gestures.mission_control, FingerChoice::Four);
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
        assert_eq!(w.len(), 2);
    }

    #[test]
    fn three_fingers_allowed_without_drag() {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.mission_control = FingerChoice::Three;
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s.gestures.mission_control, FingerChoice::Three);
    }

    #[test]
    fn out_of_range_values_are_clamped() {
        let mut s = Settings::default();
        s.point_click.tracking_speed = 7.0;
        s.dragging.start_distance_mm = f32::NAN;
        normalize(&mut s);
        assert_eq!(s.point_click.tracking_speed, 1.0);
        assert_eq!(s.dragging.start_distance_mm, 2.0);
    }
}
