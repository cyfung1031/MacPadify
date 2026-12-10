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
        // The MacPadify scroll engine owns pinch (GESTURE_ENGINE §3, `Pinch`), so Windows pinch
        // zoom is off then. SETTINGS_SPEC §3 and §9 tell the user; validate raises an advisory.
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
            // Windows gestures are global, so a binding claims its finger count if it is set
            // globally or in any app rule that does not `disable_all`. A disabled app fires
            // nothing, so its overrides claim nothing. Per-app overrides cannot give a gesture
            // back to Windows: see SETTINGS_SPEC §7.
            let live_rules: Vec<&AppRule> = s.app_rules.iter().filter(|r| !r.disable_all).collect();
            let none = crate::Action::None;
            let used = |key: &str, global: &crate::Action| {
                *global != none
                    || live_rules
                        .iter()
                        .any(|r| r.bindings.get(key).is_some_and(|a| *a != none))
            };
            let choices = [g.swipe_between_desktops, g.mission_control, g.app_expose];
            let owns_three_motion = s.dragging.style == DragStyle::ThreeFinger
                || choices.contains(&FingerChoice::Three)
                || matches!(
                    g.swipe_between_pages,
                    PageSwipe::Three | PageSwipe::TwoOrThree
                )
                || used("swipe_up_three", &b.swipe_up_three)
                || used("swipe_down_three", &b.swipe_down_three)
                || used("swipe_left_three", &b.swipe_left_three)
                || used("swipe_right_three", &b.swipe_right_three);
            let owns_four_motion = choices.contains(&FingerChoice::Four)
                || used("swipe_up_four", &b.swipe_up_four)
                || used("swipe_down_four", &b.swipe_down_four)
                || used("swipe_left_four", &b.swipe_left_four)
                || used("swipe_right_four", &b.swipe_right_four);
            let owns_three_tap =
                p.look_up == LookUp::ThreeFingerTap || used("tap_three", &b.tap_three);
            let owns_four_tap = used("tap_four", &b.tap_four);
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

    /// Settings that claim no Windows gesture: dragging, page swipes, the 3- and 4-finger
    /// gesture choices, the three-finger look-up tap and every binding are off or none. Each
    /// ownership test adds exactly one source on top of this.
    fn quiet_settings() -> Settings {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.swipe_between_pages = PageSwipe::Off;
        s.gestures.swipe_between_desktops = FingerChoice::Off;
        s.gestures.mission_control = FingerChoice::Off;
        s.gestures.app_expose = FingerChoice::Off;
        s.point_click.look_up = LookUp::Off;
        s
    }

    fn keys() -> crate::Action {
        crate::Action::Keys {
            chord: crate::KeyChord::new("Ctrl+Shift+Esc"),
        }
    }

    /// Appends one app rule (process `photoshop.exe`) with the given binding overrides.
    fn add_rule(s: &mut Settings, disable_all: bool, overrides: &[(&str, crate::Action)]) {
        s.app_rules.push(AppRule {
            process: "photoshop.exe".into(),
            disable_all,
            bindings: overrides
                .iter()
                .map(|(k, a)| ((*k).to_owned(), a.clone()))
                .collect(),
        });
    }

    #[test]
    fn quiet_settings_claim_no_windows_gesture() {
        let plan = SystemPlan::from_settings(&quiet_settings());
        for key in [
            SystemTouchpadKey::ThreeFingerSlideEnabled,
            SystemTouchpadKey::ThreeFingerTapEnabled,
            SystemTouchpadKey::FourFingerSlideEnabled,
            SystemTouchpadKey::FourFingerTapEnabled,
        ] {
            assert_eq!(plan.0.get(&key), None, "{key:?}");
        }
    }

    /// Windows gestures are global, so a binding in any app rule that is not `disable_all` makes
    /// MacPadify own that finger count. A `disable_all` rule never fires, so it claims nothing.
    #[test]
    fn ownership_counts_app_rule_bindings_and_skips_disabled_apps() {
        use SystemTouchpadKey as K;
        type Edit = fn(&mut Settings);
        let cases: &[(&str, Edit, K, Option<u32>)] = &[
            (
                "global 4-finger swipe",
                |s| s.bindings.swipe_up_four = keys(),
                K::FourFingerSlideEnabled,
                Some(0),
            ),
            (
                "app-rule 4-finger swipe",
                |s| add_rule(s, false, &[("swipe_up_four", keys())]),
                K::FourFingerSlideEnabled,
                Some(0),
            ),
            (
                "app-rule 4-finger tap",
                |s| add_rule(s, false, &[("tap_four", keys())]),
                K::FourFingerTapEnabled,
                Some(0),
            ),
            (
                "app-rule 3-finger swipe",
                |s| add_rule(s, false, &[("swipe_left_three", keys())]),
                K::ThreeFingerSlideEnabled,
                Some(0),
            ),
            (
                "app-rule 3-finger tap",
                |s| add_rule(s, false, &[("tap_three", keys())]),
                K::ThreeFingerTapEnabled,
                Some(0),
            ),
            (
                "app-rule 3-finger swipe leaves 4-finger slide to Windows",
                |s| add_rule(s, false, &[("swipe_left_three", keys())]),
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "app-rule override to none claims nothing",
                |s| add_rule(s, false, &[("swipe_up_four", crate::Action::None)]),
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "disable_all rule does not claim its bindings",
                |s| add_rule(s, true, &[("swipe_up_four", keys())]),
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "disable_all rule does not release a global binding",
                |s| {
                    s.bindings.swipe_up_four = keys();
                    add_rule(s, true, &[]);
                },
                K::FourFingerSlideEnabled,
                Some(0),
            ),
        ];
        for (case, edit, key, want) in cases {
            let mut s = quiet_settings();
            edit(&mut s);
            assert_eq!(
                SystemPlan::from_settings(&s).0.get(key).copied(),
                *want,
                "{case}"
            );
        }
    }

    /// `scroll_engine = macpadify` hands pinch to MacPadify's engine (GESTURE_ENGINE §3 `Pinch`),
    /// so Windows pinch zoom is off then, and only when zoom is wanted at all.
    #[test]
    fn scroll_engine_takes_pinch_zoom_from_windows() {
        use SystemTouchpadKey as K;
        type Edit = fn(&mut Settings);
        let cases: &[(&str, Edit, Option<u32>)] = &[
            ("windows engine keeps Windows pinch", |_| {}, Some(1)),
            (
                "macpadify engine takes pinch",
                |s| s.scroll_zoom.scroll_engine = Engine::Macpadify,
                Some(0),
            ),
            (
                "zoom off stays off under windows engine",
                |s| s.scroll_zoom.zoom_in_out = false,
                Some(0),
            ),
            (
                "zoom off stays off under macpadify engine",
                |s| {
                    s.scroll_zoom.scroll_engine = Engine::Macpadify;
                    s.scroll_zoom.zoom_in_out = false;
                },
                Some(0),
            ),
            (
                "disabled MacPadify plans no zoom at all",
                |s| {
                    s.scroll_zoom.scroll_engine = Engine::Macpadify;
                    s.general.enabled = false;
                },
                None,
            ),
        ];
        for (case, edit, want) in cases {
            let mut s = Settings::default();
            edit(&mut s);
            assert_eq!(
                SystemPlan::from_settings(&s)
                    .0
                    .get(&K::ZoomEnabled)
                    .copied(),
                *want,
                "{case}"
            );
        }
    }
}
