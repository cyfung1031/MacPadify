//! Desired Windows touchpad settings derived from `Settings`.
//! docs/WINDOWS_INTEGRATION.md §4–5. Pure; `mp-platform::SystemTouchpad` applies it.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::schema::*;

/// Every Windows touchpad setting MacPadify may manage. Names follow `TOUCHPAD_PARAMETERS`
/// fields / PrecisionTouchPad registry values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemTouchpadKey {
    TapEnabled,
    TapAndDragEnabled,
    TwoFingerTapEnabled,
    RightClickZoneEnabled,
    PanEnabled,
    ZoomEnabled,
    ScrollDirectionReversed,
    /// 0‥20
    CursorSpeed,
    AllowActiveWhenMousePresent,
    FeedbackEnabled,
    /// 0‥100
    FeedbackIntensity,
    /// 0‥100
    ClickForceSensitivity,
    ThreeFingerSlideEnabled,
    ThreeFingerTapEnabled,
    FourFingerSlideEnabled,
    FourFingerTapEnabled,
}

/// Key → desired DWORD value. Keys absent from the plan are left untouched.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SystemPlan(pub BTreeMap<SystemTouchpadKey, u32>);

impl SystemPlan {
    /// Build the plan for `s`. When `general.enabled` is false or
    /// `manage_windows_gestures` is false, only the plain mirrored settings (tap, speed …) are
    /// planned and ownership-driven keys (3/4-finger slide/tap) are omitted so originals stay.
    /// `general.enabled = false` yields an empty plan (the agent restores originals instead).
    pub fn from_settings(s: &Settings) -> SystemPlan {
        use SystemTouchpadKey as K;
        let mut m = BTreeMap::new();
        if !s.general.enabled {
            return SystemPlan(m);
        }
        let on = |b: bool| u32::from(b);
        let p = &s.point_click;
        let z = &s.scroll_zoom;
        let macpadify_scroll = z.scroll_engine == Engine::Macpadify;

        m.insert(K::TapEnabled, on(p.tap_to_click));
        m.insert(
            K::TapAndDragEnabled,
            on(matches!(
                s.dragging.style,
                DragStyle::DoubleTap | DragStyle::DoubleTapLock
            )),
        );
        m.insert(
            K::TwoFingerTapEnabled,
            on(p.secondary_click == SecondaryClick::TwoFinger),
        );
        m.insert(
            K::RightClickZoneEnabled,
            on(p.secondary_click == SecondaryClick::BottomRight),
        );
        m.insert(K::PanEnabled, on(!macpadify_scroll));
        m.insert(K::ZoomEnabled, on(z.zoom_in_out && !macpadify_scroll));
        // VERIFY on hardware: Windows' default ("down motion scrolls up") already matches macOS
        // natural scrolling, so natural = not reversed.
        m.insert(K::ScrollDirectionReversed, on(!z.natural_scrolling));
        m.insert(K::CursorSpeed, (p.tracking_speed * 20.0).round() as u32);
        m.insert(
            K::AllowActiveWhenMousePresent,
            on(!p.ignore_when_mouse_present),
        );
        // Haptic keys are skipped by the platform when the device lacks the capability.
        m.insert(K::FeedbackEnabled, on(p.force_click_haptics));
        m.insert(
            K::FeedbackIntensity,
            (p.haptic_intensity * 100.0).round() as u32,
        );
        m.insert(
            K::ClickForceSensitivity,
            match p.click_pressure {
                ClickPressure::Light => 0,
                ClickPressure::Medium => 50,
                ClickPressure::Firm => 100,
            },
        );

        if s.general.manage_windows_gestures {
            let g = &s.gestures;
            let b = &s.bindings;
            let choices = [g.swipe_between_desktops, g.mission_control, g.app_expose];
            let none = crate::Action::None;
            let owns_three_motion = s.dragging.style == DragStyle::ThreeFinger
                || choices.contains(&FingerChoice::Three)
                || matches!(
                    g.swipe_between_pages,
                    PageSwipe::Three | PageSwipe::TwoOrThree
                )
                || [
                    &b.swipe_up_three,
                    &b.swipe_down_three,
                    &b.swipe_left_three,
                    &b.swipe_right_three,
                ]
                .iter()
                .any(|a| **a != none);
            let owns_four_motion = choices.contains(&FingerChoice::Four)
                || [
                    &b.swipe_up_four,
                    &b.swipe_down_four,
                    &b.swipe_left_four,
                    &b.swipe_right_four,
                ]
                .iter()
                .any(|a| **a != none);
            let owns_three_tap = p.look_up == LookUp::ThreeFingerTap || b.tap_three != none;
            let owns_four_tap = b.tap_four != none;
            // 0 = Windows does nothing for that gesture; ownership-free keys stay untouched.
            for (owned, key) in [
                (owns_three_motion, K::ThreeFingerSlideEnabled),
                (owns_three_tap, K::ThreeFingerTapEnabled),
                (owns_four_motion, K::FourFingerSlideEnabled),
                (owns_four_tap, K::FourFingerTapEnabled),
            ] {
                if owned {
                    m.insert(key, 0);
                }
            }
        }
        SystemPlan(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_take_three_and_four_finger_gestures_from_windows() {
        let plan = SystemPlan::from_settings(&Settings::default());
        for key in [
            SystemTouchpadKey::ThreeFingerSlideEnabled,
            SystemTouchpadKey::ThreeFingerTapEnabled,
            SystemTouchpadKey::FourFingerSlideEnabled,
        ] {
            assert_eq!(plan.0.get(&key), Some(&0), "{key:?}");
        }
        assert_eq!(plan.0.get(&SystemTouchpadKey::FourFingerTapEnabled), None);
        assert_eq!(plan.0.get(&SystemTouchpadKey::TapAndDragEnabled), Some(&0));
        assert_eq!(plan.0.get(&SystemTouchpadKey::PanEnabled), Some(&1));
        assert_eq!(plan.0.get(&SystemTouchpadKey::CursorSpeed), Some(&10));
    }

    #[test]
    fn unmanaged_or_disabled_leaves_ownership_keys_alone() {
        let mut s = Settings::default();
        s.general.manage_windows_gestures = false;
        assert!(!SystemPlan::from_settings(&s)
            .0
            .contains_key(&SystemTouchpadKey::ThreeFingerSlideEnabled));
        s.general.enabled = false;
        assert!(SystemPlan::from_settings(&s).0.is_empty());
    }
}
