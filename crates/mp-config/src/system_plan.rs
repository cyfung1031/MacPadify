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
    /// Tap to click.
    TapEnabled,
    /// Tap twice and drag.
    TapAndDragEnabled,
    /// Two-finger tap for a right click.
    TwoFingerTapEnabled,
    /// Press the bottom-right corner for a right click.
    RightClickZoneEnabled,
    /// Two-finger scrolling.
    PanEnabled,
    /// Pinch to zoom.
    ZoomEnabled,
    /// Scrolling direction: down motion scrolls down when set.
    ScrollDirectionReversed,
    /// 1‥20 (`TOUCHPAD_PARAMETERS_V1::cursorSpeed`)
    CursorSpeed,
    /// Leave the touchpad on when a mouse is connected.
    AllowActiveWhenMousePresent,
    /// Haptic feedback, on pads that have it.
    FeedbackEnabled,
    /// 0‥100
    FeedbackIntensity,
    /// 0‥100
    ClickForceSensitivity,
    /// Three-finger swipes (Windows gesture set).
    ThreeFingerSlideEnabled,
    /// Three-finger tap (Windows gesture set).
    ThreeFingerTapEnabled,
    /// Four-finger swipes (Windows gesture set).
    FourFingerSlideEnabled,
    /// Four-finger tap (Windows gesture set).
    FourFingerTapEnabled,
}

/// Whether MacPadify, rather than Windows, moves the pointer for `s`. The agent's suppressor,
/// the engine configuration and the system plan all use this and the functions below, so they
/// cannot disagree about who does what.
pub fn runs_macpadify_pointer(s: &Settings) -> bool {
    s.point_click.pointer_engine == Engine::Macpadify
}

/// Whether MacPadify, rather than Windows, scrolls for `s`.
pub fn runs_macpadify_scroll(s: &Settings) -> bool {
    s.scroll_zoom.scroll_engine == Engine::Macpadify
}

/// Whether the engine, rather than Windows, performs pinch zoom for `s`.
pub fn engine_takes_pinch(s: &Settings) -> bool {
    s.general.enabled
        && s.scroll_zoom.zoom_in_out
        && s.scroll_zoom.pinch_engine == Engine::Macpadify
}

/// Whether Windows performs pinch zoom for `s`.
pub fn windows_takes_pinch(s: &Settings) -> bool {
    s.scroll_zoom.zoom_in_out && s.scroll_zoom.pinch_engine == Engine::Windows
}

/// Whether a two-finger double tap does something: smart zoom is on and has an action.
pub fn uses_smart_zoom(s: &Settings) -> bool {
    s.scroll_zoom.smart_zoom && binding_in_use(s, "smart_zoom", &s.bindings.smart_zoom)
}

/// Whether MacPadify makes the secondary click of a two-finger tap itself. With smart zoom it
/// must: Windows clicks on the first tap at once, so every double tap would open a menu
/// (SETTINGS_SPEC §9 rule 7). Otherwise Windows does it.
pub fn owns_two_finger_tap(s: &Settings) -> bool {
    s.point_click.secondary_click == SecondaryClick::TwoFinger && uses_smart_zoom(s)
}

/// Key → desired DWORD value. Keys absent from the plan are left untouched.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SystemPlan(pub BTreeMap<SystemTouchpadKey, u32>);

/// Whether binding `key` (a [`Bindings`] field name) can fire for at least one app: `global` is
/// effective, or an app rule that can match and does not `disable_all` overrides it with an
/// effective action. A shadowed rule never matches and a disabled app fires nothing, so neither
/// counts. The system plan (what is taken from Windows) and the engine configuration (what is
/// recognized) both use this, so they cannot disagree.
pub fn binding_in_use(s: &Settings, key: &str, global: &crate::Action) -> bool {
    global.is_effective()
        || reachable_app_rules(&s.app_rules)
            .filter(|r| !r.disable_all)
            .any(|r| r.bindings.get(key).is_some_and(crate::Action::is_effective))
}

/// Whether MacPadify uses the three-finger tap: Look up when it is on that tap and has an
/// effective action, otherwise (and in apps where Look up has none) `tap_three`.
pub fn uses_tap_three(s: &Settings) -> bool {
    (s.point_click.look_up == LookUp::ThreeFingerTap
        && binding_in_use(s, "look_up", &s.bindings.look_up))
        || binding_in_use(s, "tap_three", &s.bindings.tap_three)
}

/// Whether MacPadify uses the four-finger tap.
pub fn uses_tap_four(s: &Settings) -> bool {
    binding_in_use(s, "tap_four", &s.bindings.tap_four)
}

/// Windows' `cursorSpeed` (1‥20) for a tracking speed of 0‥1. The scale is `speed × 20`, so the
/// midpoint is Windows' default of 10; the lowest position is 1, because 0 is outside the
/// documented range of `TOUCHPAD_PARAMETERS_V1`.
pub fn cursor_speed(tracking_speed: f32) -> u32 {
    ((tracking_speed * 20.0).round() as u32).clamp(1, 20)
}

impl SystemPlan {
    /// The plan without the keys that take three- and four-finger gestures from Windows. Used
    /// until a touchpad can actually be read: until then MacPadify has nothing to replace them.
    /// Scrolling, zoom, and the secondary click stay with Windows as well, as `s` wants them.
    pub fn without_gesture_ownership(mut self, s: &Settings) -> SystemPlan {
        use SystemTouchpadKey as K;
        let two_finger = matches!(
            s.point_click.secondary_click,
            SecondaryClick::TwoFinger | SecondaryClick::BottomLeft
        );
        for (key, on) in [
            (K::PanEnabled, true),
            (K::ZoomEnabled, s.scroll_zoom.zoom_in_out),
            (K::TwoFingerTapEnabled, two_finger),
        ] {
            if let Some(v) = self.0.get_mut(&key) {
                *v = u32::from(on);
            }
        }
        self.0.retain(|k, _| {
            !matches!(
                k,
                K::ThreeFingerSlideEnabled
                    | K::ThreeFingerTapEnabled
                    | K::FourFingerSlideEnabled
                    | K::FourFingerTapEnabled
            )
        });
        self
    }

    /// The plan without the keys the touchpad has no hardware for: feedback needs a haptic pad,
    /// click force a pad that measures it.
    pub fn without_unsupported(mut self, haptics: bool, click_force: bool) -> SystemPlan {
        use SystemTouchpadKey as K;
        self.0.retain(|k, _| match k {
            K::FeedbackEnabled | K::FeedbackIntensity => haptics,
            K::ClickForceSensitivity => click_force,
            _ => true,
        });
        self
    }

    /// Build the plan for `s`. When `general.enabled` is false or
    /// `manage_windows_gestures` is false, only the plain mirrored settings (tap, speed …) are
    /// planned and ownership-driven keys (3/4-finger slide/tap) are omitted so originals stay.
    /// `general.enabled = false` yields an empty plan (the agent restores originals instead), and
    /// a group of features that is off has no keys in it, for the same reason.
    pub fn from_settings(s: &Settings) -> SystemPlan {
        use SystemTouchpadKey as K;
        let mut m = BTreeMap::new();
        if !s.general.enabled {
            return SystemPlan(m);
        }
        let s = &s.in_effect();
        let on = |b: bool| u32::from(b);
        let p = &s.point_click;
        let z = &s.scroll_zoom;

        if p.enabled {
            m.insert(K::TapEnabled, on(p.tap_to_click));
            m.insert(
                K::TwoFingerTapEnabled,
                on(p.secondary_click == SecondaryClick::TwoFinger && !owns_two_finger_tap(s)),
            );
            m.insert(
                K::RightClickZoneEnabled,
                on(p.secondary_click == SecondaryClick::BottomRight),
            );
            m.insert(K::CursorSpeed, cursor_speed(p.tracking_speed));
            m.insert(
                K::AllowActiveWhenMousePresent,
                on(!p.ignore_when_mouse_present),
            );
            // Only for pads that have them: the agent filters with `without_unsupported`.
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
        }
        // Windows has no drag lock, so MacPadify does that style itself. The three-finger drag
        // does not get in the way of Windows' own, which stays when taps are left to Windows.
        let tap_drags = matches!(
            s.dragging.style,
            DragStyle::DoubleTap | DragStyle::DoubleTapLock
        );
        if s.dragging.enabled && (p.enabled || tap_drags) {
            m.insert(
                K::TapAndDragEnabled,
                on(s.dragging.style == DragStyle::DoubleTap),
            );
        }
        if z.enabled {
            m.insert(K::PanEnabled, on(!runs_macpadify_scroll(s)));
            // Only one of the two may zoom (SETTINGS_SPEC §9 rule 4).
            m.insert(K::ZoomEnabled, on(z.zoom_in_out && !engine_takes_pinch(s)));
            // VERIFY on hardware: Windows' default ("down motion scrolls up") already matches macOS
            // natural scrolling, so natural = not reversed.
            m.insert(K::ScrollDirectionReversed, on(!z.natural_scrolling));
        }

        if s.general.manage_windows_gestures {
            let g = &s.gestures;
            let b = &s.bindings;
            // Windows gestures are global, so a binding claims its finger count when any app can
            // fire it ([`binding_in_use`]). Per-app overrides cannot give a gesture back to
            // Windows: see SETTINGS_SPEC §7.
            let used = |key: &str, global: &crate::Action| binding_in_use(s, key, global);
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
            // 0 = Windows does nothing for that gesture; ownership-free keys stay untouched.
            for (owned, key) in [
                (owns_three_motion, K::ThreeFingerSlideEnabled),
                (uses_tap_three(s), K::ThreeFingerTapEnabled),
                (owns_four_motion, K::FourFingerSlideEnabled),
                (uses_tap_four(s), K::FourFingerTapEnabled),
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

    fn only_dragging() -> Settings {
        let mut s = Settings::default();
        s.point_click.enabled = false;
        s.scroll_zoom.enabled = false;
        s.gestures.enabled = false;
        s
    }

    /// For somebody who wants the three-finger drag and nothing else: one Windows setting changes,
    /// the swipe that the drag replaces.
    #[test]
    fn with_dragging_alone_only_the_three_finger_swipe_is_taken() {
        use SystemTouchpadKey as K;
        let plan = |s: &Settings| {
            SystemPlan::from_settings(s)
                .0
                .into_iter()
                .collect::<Vec<_>>()
        };
        let mut s = only_dragging();
        assert_eq!(plan(&s), [(K::ThreeFingerSlideEnabled, 0)]);
        // Nor do choices kept in the groups that are off, or actions of their gestures.
        s.point_click.pointer_engine = Engine::Macpadify;
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        s.bindings.tap_four = keys();
        s.app_rules = vec![AppRule {
            process: "a.exe".into(),
            bindings: [("tap_three".to_string(), keys())].into(),
            ..AppRule::default()
        }];
        assert_eq!(plan(&s), [(K::ThreeFingerSlideEnabled, 0)]);
        s.dragging.style = DragStyle::DoubleTap;
        assert_eq!(plan(&s), [(K::TapAndDragEnabled, 1)]);
        s.dragging.enabled = false;
        assert_eq!(plan(&s), [], "all left to Windows");
    }

    /// Each group has its own keys: all four plans together are the whole plan.
    #[test]
    fn a_group_that_is_off_has_no_keys_in_the_plan() {
        let whole = SystemPlan::from_settings(&Settings::default()).0;
        type Off = fn(&mut Settings);
        let groups: [(Off, &[SystemTouchpadKey]); 4] = {
            use SystemTouchpadKey as K;
            [
                (
                    |s| s.point_click.enabled = false,
                    &[
                        K::TapEnabled,
                        K::TapAndDragEnabled,
                        K::TwoFingerTapEnabled,
                        K::RightClickZoneEnabled,
                        K::CursorSpeed,
                        K::AllowActiveWhenMousePresent,
                        K::FeedbackEnabled,
                        K::FeedbackIntensity,
                        K::ClickForceSensitivity,
                        K::ThreeFingerTapEnabled,
                    ],
                ),
                (
                    |s| s.scroll_zoom.enabled = false,
                    &[K::PanEnabled, K::ZoomEnabled, K::ScrollDirectionReversed],
                ),
                (|s| s.gestures.enabled = false, &[K::FourFingerSlideEnabled]),
                (
                    |s| s.dragging.enabled = false,
                    &[K::TapAndDragEnabled, K::ThreeFingerSlideEnabled],
                ),
            ]
        };
        for (off, gone) in groups {
            let mut s = Settings::default();
            off(&mut s);
            let left = SystemPlan::from_settings(&s).0;
            let missing: Vec<_> = whole.keys().filter(|k| !left.contains_key(k)).collect();
            assert_eq!(missing, gone.iter().collect::<Vec<_>>());
        }
    }

    /// Without Point & Click, Windows makes the secondary click at the first tap, so smart zoom
    /// would open a menu each time. Without Scroll & Zoom, Windows makes it at once.
    #[test]
    fn smart_zoom_needs_both_of_its_groups() {
        let mut s = Settings::default();
        assert!(uses_smart_zoom(&s.in_effect()) && owns_two_finger_tap(&s.in_effect()));
        s.point_click.enabled = false;
        assert!(!uses_smart_zoom(&s.in_effect()));
        s.point_click.enabled = true;
        s.scroll_zoom.enabled = false;
        assert!(!uses_smart_zoom(&s.in_effect()));
        let plan = SystemPlan::from_settings(&s).0;
        assert_eq!(plan[&SystemTouchpadKey::TwoFingerTapEnabled], 1);
    }

    #[test]
    fn what_is_in_effect_is_everything_while_all_groups_are_on() {
        let mut s = Settings::default();
        assert_eq!(s.in_effect(), s);
        assert!(!s.leaves_features_to_windows());
        s = only_dragging();
        assert!(s.leaves_features_to_windows());
        assert_eq!(s.in_effect().in_effect(), s.in_effect());
        s.dragging.enabled = false;
        let e = s.in_effect();
        // Every action left belongs to a gesture whose option is off.
        for key in BINDING_KEYS.iter().filter(|k| is_more_gesture(k)) {
            let named = [
                "swipe_pages_left",
                "swipe_pages_right",
                "desktops_left",
                "desktops_right",
                "notification_center",
                "mission_control",
                "app_expose",
                "launchpad",
                "show_desktop",
            ];
            let table = toml::Table::try_from(&e.bindings).unwrap();
            let none = table[*key].get("type").and_then(|v| v.as_str()) == Some("none");
            assert!(none || named.contains(key), "{key}");
        }
    }

    #[test]
    fn defaults_take_three_and_four_finger_gestures_from_windows() {
        let plan = SystemPlan::from_settings(&Settings::default());
        for key in [
            SystemTouchpadKey::ThreeFingerSlideEnabled,
            SystemTouchpadKey::FourFingerSlideEnabled,
        ] {
            assert_eq!(plan.0.get(&key), Some(&0), "{key:?}");
        }
        // Look up is on the three-finger tap.
        assert_eq!(
            plan.0.get(&SystemTouchpadKey::ThreeFingerTapEnabled),
            Some(&0)
        );
        assert_eq!(plan.0.get(&SystemTouchpadKey::FourFingerTapEnabled), None);
        assert_eq!(plan.0.get(&SystemTouchpadKey::TapAndDragEnabled), Some(&0));
        assert_eq!(plan.0.get(&SystemTouchpadKey::PanEnabled), Some(&1));
        assert_eq!(plan.0.get(&SystemTouchpadKey::CursorSpeed), Some(&10));
    }

    /// MP-12: the three-finger tap is claimed only when something will happen: a Look up action,
    /// or a `tap_three` action behind a Look up without one.
    #[test]
    fn the_three_finger_tap_is_claimed_only_for_an_effective_action() {
        let claimed = |s: &Settings| {
            SystemPlan::from_settings(s)
                .0
                .contains_key(&SystemTouchpadKey::ThreeFingerTapEnabled)
        };
        assert!(claimed(&Settings::default()));
        let mut idle = Settings::default();
        idle.bindings.look_up = crate::Action::None;
        assert!(!claimed(&idle));
        let mut custom = Settings::default();
        custom.bindings.look_up = keys();
        assert!(claimed(&custom));
        custom.point_click.look_up = LookUp::Off;
        assert!(!claimed(&custom), "look_up is not on the tap");
        let mut fallback = idle;
        fallback.bindings.tap_three = keys();
        assert!(claimed(&fallback));
    }

    /// MP-13: Windows documents 1 through 20.
    #[test]
    fn cursor_speed_stays_in_the_documented_range() {
        for (speed, want) in [(0.0, 1), (0.01, 1), (0.025, 1), (0.5, 10), (1.0, 20)] {
            assert_eq!(cursor_speed(speed), want, "{speed}");
        }
        let mut last = 0;
        for i in 0..=1000 {
            let v = cursor_speed(i as f32 / 1000.0);
            assert!((1..=20).contains(&v) && v >= last);
            last = v;
        }
    }

    /// Windows drags after a double tap; drag lock is MacPadify's, so Windows must not also drag.
    #[test]
    fn windows_drags_only_for_the_plain_double_tap() {
        for (style, want) in [
            (DragStyle::Off, 0),
            (DragStyle::ThreeFinger, 0),
            (DragStyle::DoubleTap, 1),
            (DragStyle::DoubleTapLock, 0),
        ] {
            let mut s = Settings::default();
            s.dragging.style = style;
            assert_eq!(
                SystemPlan::from_settings(&s).0[&SystemTouchpadKey::TapAndDragEnabled],
                want,
                "{style:?}"
            );
        }
    }

    #[test]
    fn a_plan_can_leave_the_gestures_with_windows() {
        use SystemTouchpadKey as K;
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        s.scroll_zoom.pinch_engine = Engine::Macpadify;
        let owned = SystemPlan::from_settings(&s);
        let plan = owned.clone().without_gesture_ownership(&s);
        assert!(!plan.0.contains_key(&K::ThreeFingerSlideEnabled));
        assert!(plan.0.contains_key(&K::TapEnabled));
        for key in [K::PanEnabled, K::ZoomEnabled, K::TwoFingerTapEnabled] {
            assert_eq!((owned.0[&key], plan.0[&key]), (0, 1), "{key:?}");
        }
    }

    /// Review finding 1: a double tap must not open a menu on its first tap, so Windows leaves the
    /// two-finger tap alone while smart zoom can use it, and only then.
    #[test]
    fn smart_zoom_takes_the_two_finger_tap_from_windows() {
        let tap = |edit: fn(&mut Settings)| {
            let mut s = Settings::default();
            edit(&mut s);
            let v = SystemPlan::from_settings(&s).0[&SystemTouchpadKey::TwoFingerTapEnabled];
            (v, owns_two_finger_tap(&s))
        };
        assert_eq!(tap(|_| {}), (0, true));
        assert_eq!(tap(|s| s.scroll_zoom.smart_zoom = false), (1, false));
        assert_eq!(
            tap(|s| s.bindings.smart_zoom = crate::Action::None),
            (1, false)
        );
        for other in [
            SecondaryClick::Off,
            SecondaryClick::BottomLeft,
            SecondaryClick::BottomRight,
        ] {
            let mut s = Settings::default();
            s.point_click.secondary_click = other;
            let plan = SystemPlan::from_settings(&s);
            assert_eq!(plan.0[&SystemTouchpadKey::TwoFingerTapEnabled], 0);
            assert!(!owns_two_finger_tap(&s), "{other:?}");
        }
        assert_eq!(
            tap(|s| s.general.manage_windows_gestures = false),
            (0, true),
            "a menu on every smart zoom would be wrong there too"
        );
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

    /// Appends an app rule for `process` with the given binding overrides.
    fn add_rule(
        s: &mut Settings,
        process: &str,
        disable_all: bool,
        overrides: &[(&str, crate::Action)],
    ) {
        s.app_rules.push(AppRule {
            process: process.into(),
            disable_all,
            bindings: overrides
                .iter()
                .map(|(k, a)| ((*k).to_owned(), a.clone()))
                .collect(),
        });
    }

    /// Every binding key that feeds ownership, with the Windows key it claims.
    const OWNED_BY_BINDING: [(&str, SystemTouchpadKey); 10] = [
        ("swipe_up_three", SystemTouchpadKey::ThreeFingerSlideEnabled),
        (
            "swipe_down_three",
            SystemTouchpadKey::ThreeFingerSlideEnabled,
        ),
        (
            "swipe_left_three",
            SystemTouchpadKey::ThreeFingerSlideEnabled,
        ),
        (
            "swipe_right_three",
            SystemTouchpadKey::ThreeFingerSlideEnabled,
        ),
        ("swipe_up_four", SystemTouchpadKey::FourFingerSlideEnabled),
        ("swipe_down_four", SystemTouchpadKey::FourFingerSlideEnabled),
        ("swipe_left_four", SystemTouchpadKey::FourFingerSlideEnabled),
        (
            "swipe_right_four",
            SystemTouchpadKey::FourFingerSlideEnabled,
        ),
        ("tap_three", SystemTouchpadKey::ThreeFingerTapEnabled),
        ("tap_four", SystemTouchpadKey::FourFingerTapEnabled),
    ];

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

    /// Each binding key claims its own Windows gesture from an app rule. A typo in a key would
    /// name no real binding, so the test also checks every key against `BINDING_KEYS`.
    #[test]
    fn each_app_rule_binding_claims_its_windows_gesture() {
        for (binding, owned) in OWNED_BY_BINDING {
            assert!(
                BINDING_KEYS.contains(&binding),
                "{binding} is not a binding key"
            );
            let mut s = quiet_settings();
            add_rule(&mut s, "photoshop.exe", false, &[(binding, keys())]);
            assert_eq!(
                SystemPlan::from_settings(&s).0.get(&owned).copied(),
                Some(0),
                "{binding}"
            );
        }
    }

    /// Windows gestures are global, so a binding claims its finger count if it is set globally
    /// or in an app rule that can match and does not `disable_all`. A `disable_all` rule and a
    /// rule shadowed by an earlier rule for the same process (first match wins) claim nothing.
    #[test]
    fn ownership_follows_the_rules_an_app_can_reach() {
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
                "app-rule 3-finger swipe leaves 4-finger slide to Windows",
                |s| add_rule(s, "photoshop.exe", false, &[("swipe_left_three", keys())]),
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "app-rule override to none claims nothing",
                |s| {
                    add_rule(
                        s,
                        "photoshop.exe",
                        false,
                        &[("swipe_up_four", crate::Action::None)],
                    )
                },
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "global binding with a none override in an app still claims",
                |s| {
                    s.bindings.swipe_up_four = keys();
                    add_rule(
                        s,
                        "photoshop.exe",
                        false,
                        &[("swipe_up_four", crate::Action::None)],
                    );
                },
                K::FourFingerSlideEnabled,
                Some(0),
            ),
            (
                "disable_all rule does not claim its bindings",
                |s| add_rule(s, "photoshop.exe", true, &[("swipe_up_four", keys())]),
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "disable_all rule does not release a global binding",
                |s| {
                    s.bindings.swipe_up_four = keys();
                    add_rule(s, "photoshop.exe", true, &[]);
                },
                K::FourFingerSlideEnabled,
                Some(0),
            ),
            (
                "rule shadowed by a disable_all rule claims nothing",
                |s| {
                    add_rule(s, "x.exe", true, &[]);
                    add_rule(s, "x.exe", false, &[("swipe_up_four", keys())]);
                },
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "shadowing is case-insensitive",
                |s| {
                    add_rule(s, "X.EXE", true, &[]);
                    add_rule(s, "x.exe", false, &[("swipe_up_four", keys())]);
                },
                K::FourFingerSlideEnabled,
                None,
            ),
            (
                "shadowed rule's 3-finger binding claims nothing",
                |s| {
                    add_rule(s, "x.exe", false, &[("swipe_up_four", keys())]);
                    add_rule(s, "x.exe", false, &[("swipe_left_three", keys())]);
                },
                K::ThreeFingerSlideEnabled,
                None,
            ),
            (
                "shadowing only applies within one process",
                |s| {
                    add_rule(s, "a.exe", true, &[]);
                    add_rule(s, "b.exe", false, &[("swipe_up_four", keys())]);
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

    /// Exactly one of Windows and MacPadify scrolls, and one zooms. The user picks each on its own.
    #[test]
    fn scrolling_and_pinch_are_taken_from_windows_separately() {
        use SystemTouchpadKey as K;
        for scroll in [Engine::Windows, Engine::Macpadify] {
            for pinch in [Engine::Windows, Engine::Macpadify] {
                for zoom in [true, false] {
                    let mut s = Settings::default();
                    s.scroll_zoom.scroll_engine = scroll;
                    s.scroll_zoom.pinch_engine = pinch;
                    s.scroll_zoom.zoom_in_out = zoom;
                    let case = format!("{scroll:?} {pinch:?} {zoom}");
                    let plan = SystemPlan::from_settings(&s);
                    let windows = pinch == Engine::Windows && zoom;
                    assert_eq!(
                        plan.0[&K::PanEnabled],
                        u32::from(scroll == Engine::Windows),
                        "{case}"
                    );
                    assert_eq!(plan.0[&K::ZoomEnabled], u32::from(windows), "{case}");
                    assert_eq!(windows_takes_pinch(&s), windows, "{case}");
                    assert_eq!(engine_takes_pinch(&s), zoom && !windows, "{case}");
                    s.general.enabled = false;
                    assert!(!engine_takes_pinch(&s));
                }
            }
        }
    }
}
