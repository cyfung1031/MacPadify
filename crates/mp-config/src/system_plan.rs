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

/// Whether MacPadify's pointer engine works. It does not yet: the `Pointer` recognizer is a
/// stub until ROADMAP P5. While this is `false`, `pointer_engine = macpadify` is kept in the
/// settings file but Windows keeps moving the pointer: nothing suppresses its motion
/// ([`runs_macpadify_pointer`]), and the settings window shows the row as unavailable.
pub const ENGINE_POINTER_READY: bool = false;

/// Whether MacPadify's scroll engine works. It does not yet: the `Scroll` recognizer is a stub
/// until ROADMAP P5. While this is `false`, `scroll_engine = macpadify` is kept in the settings
/// file but Windows keeps two-finger scrolling on and nothing suppresses the wheel
/// ([`runs_macpadify_scroll`]).
pub const ENGINE_SCROLL_READY: bool = false;

// Pinch belongs to the scroll engine: it cannot be ready while scrolling is not.
const _: () = assert!(!ENGINE_PINCH_READY || ENGINE_SCROLL_READY);

/// Whether MacPadify, rather than Windows, moves the pointer for `s`: selected and working.
/// The agent's suppressor, the engine configuration and the system plan all use this, so an
/// unfinished engine can never take the pointer away from Windows.
pub fn runs_macpadify_pointer(s: &Settings) -> bool {
    ENGINE_POINTER_READY && s.point_click.pointer_engine == Engine::Macpadify
}

/// Whether MacPadify, rather than Windows, scrolls for `s`: selected and working.
pub fn runs_macpadify_scroll(s: &Settings) -> bool {
    scroll_with(s, ENGINE_SCROLL_READY)
}

fn scroll_with(s: &Settings, scroll_ready: bool) -> bool {
    scroll_ready && s.scroll_zoom.scroll_engine == Engine::Macpadify
}

/// Whether MacPadify's engine performs pinch zoom (`GESTURE_ENGINE.md` §3, `Pinch`). It does not
/// yet: the `Pinch` recognizer is a stub until ROADMAP P5. So this stays `false`, and Windows
/// keeps pinch zoom in both engines. Flip it in ROADMAP P5, when the Pinch recognizer and the
/// mapper emit zoom, then re-check the zoom gate, the advisory and SETTINGS_SPEC §3 and §9 rule 4.
pub const ENGINE_PINCH_READY: bool = false;

/// Whether the engine, rather than Windows, performs pinch zoom for `s`: zoom is wanted, the
/// MacPadify scroll engine is selected, the master switch is on, and the engine can pinch
/// (`pinch_ready`, see [`ENGINE_PINCH_READY`]).
pub fn engine_takes_pinch(s: &Settings, pinch_ready: bool) -> bool {
    s.general.enabled
        && s.scroll_zoom.zoom_in_out
        && s.scroll_zoom.scroll_engine == Engine::Macpadify
        && pinch_ready
}

/// Key → desired DWORD value. Keys absent from the plan are left untouched.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SystemPlan(pub BTreeMap<SystemTouchpadKey, u32>);

/// Whether the engine's `Click` recognizer works. It does not yet: it is a stub until ROADMAP P5.
/// Three settings need it: the three-finger click (`bindings.click_three`), force click for look
/// up (`look_up = force_click`) and the bottom-left right-click corner
/// (`secondary_click = bottom_left`). Until then the settings window marks them "later version",
/// and with `bottom_left` Windows keeps its two-finger tap right-click, so right-click still works.
pub const ENGINE_CLICK_READY: bool = false;

/// Whether the engine's `Rotate` recognizer works. It does not yet (ROADMAP P5): the settings
/// window shows `scroll_zoom.rotate` and the rotate bindings as "later version".
pub const ENGINE_ROTATE_READY: bool = false;

/// Whether the engine's `ThumbPinch` recognizer works. It does not yet (ROADMAP P5): the settings
/// window shows Launchpad and Show Desktop as "later version".
pub const ENGINE_THUMB_PINCH_READY: bool = false;

/// Whether drag lock works. It does not yet: `double_tap_lock` sets the same Windows bit as
/// `double_tap`, so the settings window marks the choice "later version" (ROADMAP P5).
pub const DRAG_LOCK_READY: bool = false;

/// Whether strict palm rejection differs from normal. It does not yet (ROADMAP P5), so the
/// settings window marks the choice "later version".
pub const STRICT_PALM_READY: bool = false;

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
    pub fn without_gesture_ownership(mut self) -> SystemPlan {
        use SystemTouchpadKey as K;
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
    /// `general.enabled = false` yields an empty plan (the agent restores originals instead).
    pub fn from_settings(s: &Settings) -> SystemPlan {
        plan_with(s, ENGINE_SCROLL_READY, ENGINE_PINCH_READY)
    }
}

/// [`SystemPlan::from_settings`] with the engine's scroll and pinch readiness passed in, so both
/// states of [`ENGINE_SCROLL_READY`] and [`ENGINE_PINCH_READY`] can be tested.
fn plan_with(s: &Settings, scroll_ready: bool, pinch_ready: bool) -> SystemPlan {
    use SystemTouchpadKey as K;
    let mut m = BTreeMap::new();
    if !s.general.enabled {
        return SystemPlan(m);
    }
    let on = |b: bool| u32::from(b);
    let p = &s.point_click;
    let z = &s.scroll_zoom;
    let macpadify_scroll = scroll_with(s, scroll_ready);

    m.insert(K::TapEnabled, on(p.tap_to_click));
    m.insert(
        K::TapAndDragEnabled,
        on(matches!(
            s.dragging.style,
            DragStyle::DoubleTap | DragStyle::DoubleTapLock
        )),
    );
    // The bottom-left corner needs the engine's click recognizer. Until it works, Windows'
    // two-finger tap stands in, so a user who picks it still has a right-click.
    let bottom_left_fallback =
        p.secondary_click == SecondaryClick::BottomLeft && !ENGINE_CLICK_READY;
    m.insert(
        K::TwoFingerTapEnabled,
        on(p.secondary_click == SecondaryClick::TwoFinger || bottom_left_fallback),
    );
    m.insert(
        K::RightClickZoneEnabled,
        on(p.secondary_click == SecondaryClick::BottomRight),
    );
    m.insert(K::PanEnabled, on(!macpadify_scroll));
    // Once the engine can pinch, it owns pinch and Windows pinch zoom must be off, or both
    // zoom. Until then Windows keeps pinch zoom. SETTINGS_SPEC §3 and §9 rule 4 explain it.
    m.insert(
        K::ZoomEnabled,
        on(z.zoom_in_out && !engine_takes_pinch(s, pinch_ready)),
    );
    // VERIFY on hardware: Windows' default ("down motion scrolls up") already matches macOS
    // natural scrolling, so natural = not reversed.
    m.insert(K::ScrollDirectionReversed, on(!z.natural_scrolling));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_take_three_and_four_finger_gestures_from_windows() {
        let plan = SystemPlan::from_settings(&Settings::default());
        for key in [
            SystemTouchpadKey::ThreeFingerSlideEnabled,
            SystemTouchpadKey::FourFingerSlideEnabled,
        ] {
            assert_eq!(plan.0.get(&key), Some(&0), "{key:?}");
        }
        // Look up has no Windows equivalent yet, so its tap stays with Windows (MP-12).
        assert_eq!(plan.0.get(&SystemTouchpadKey::ThreeFingerTapEnabled), None);
        assert_eq!(plan.0.get(&SystemTouchpadKey::FourFingerTapEnabled), None);
        assert_eq!(plan.0.get(&SystemTouchpadKey::TapAndDragEnabled), Some(&0));
        assert_eq!(plan.0.get(&SystemTouchpadKey::PanEnabled), Some(&1));
        assert_eq!(plan.0.get(&SystemTouchpadKey::CursorSpeed), Some(&10));
    }

    /// MP-12: the three-finger tap is claimed only when something will happen: a custom Look up
    /// action, or a `tap_three` action behind an unavailable Look up.
    #[test]
    fn the_three_finger_tap_is_claimed_only_for_an_effective_action() {
        let claimed = |s: &Settings| {
            SystemPlan::from_settings(s)
                .0
                .contains_key(&SystemTouchpadKey::ThreeFingerTapEnabled)
        };
        assert!(!claimed(&Settings::default()));
        let mut custom = Settings::default();
        custom.bindings.look_up = keys();
        assert!(claimed(&custom));
        custom.point_click.look_up = LookUp::Off;
        assert!(!claimed(&custom), "look_up is not on the tap");
        let mut fallback = Settings::default();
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

    /// MP-30: until drag lock works, both double-tap choices ask Windows for the same thing. When
    /// it does, this fails until `DRAG_LOCK_READY` (and with it the label) is changed too.
    #[test]
    fn drag_lock_differs_from_double_tap_only_once_it_is_ready() {
        let plan = |style| {
            let mut s = Settings::default();
            s.dragging.style = style;
            SystemPlan::from_settings(&s)
        };
        let differs = plan(DragStyle::DoubleTap) != plan(DragStyle::DoubleTapLock);
        assert_eq!(differs, DRAG_LOCK_READY);
        assert_ne!(plan(DragStyle::DoubleTap), plan(DragStyle::Off));
    }

    #[test]
    fn a_plan_can_leave_the_gestures_with_windows() {
        let plan = SystemPlan::from_settings(&Settings::default()).without_gesture_ownership();
        assert!(!plan
            .0
            .contains_key(&SystemTouchpadKey::ThreeFingerSlideEnabled));
        assert!(plan.0.contains_key(&SystemTouchpadKey::TapEnabled));
    }

    #[test]
    fn bottom_left_keeps_a_windows_right_click_until_the_engine_can_click() {
        let mut s = Settings::default();
        s.point_click.secondary_click = SecondaryClick::BottomLeft;
        let plan = SystemPlan::from_settings(&s);
        assert_eq!(
            plan.0.get(&SystemTouchpadKey::RightClickZoneEnabled),
            Some(&0)
        );
        let two_finger_tap = plan.0.get(&SystemTouchpadKey::TwoFingerTapEnabled);
        assert_eq!(two_finger_tap, Some(&u32::from(!ENGINE_CLICK_READY)));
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

    /// `scroll_engine = macpadify` hands pinch to the engine only once it can pinch
    /// (`ENGINE_PINCH_READY`). Both states are tested through `plan_with`.
    #[test]
    fn pinch_zoom_moves_to_the_engine_only_when_it_is_ready() {
        use SystemTouchpadKey as K;
        type Edit = fn(&mut Settings);
        let macpadify: Edit = |s| s.scroll_zoom.scroll_engine = Engine::Macpadify;
        let cases: &[(&str, Edit, bool, Option<u32>)] = &[
            ("windows engine, not ready", |_| {}, false, Some(1)),
            ("windows engine, ready", |_| {}, true, Some(1)),
            (
                "macpadify, not ready: Windows keeps pinch",
                macpadify,
                false,
                Some(1),
            ),
            (
                "macpadify, ready: engine takes pinch",
                macpadify,
                true,
                Some(0),
            ),
            (
                "macpadify, zoom off, not ready",
                |s| {
                    s.scroll_zoom.scroll_engine = Engine::Macpadify;
                    s.scroll_zoom.zoom_in_out = false;
                },
                false,
                Some(0),
            ),
            (
                "macpadify, zoom off, ready",
                |s| {
                    s.scroll_zoom.scroll_engine = Engine::Macpadify;
                    s.scroll_zoom.zoom_in_out = false;
                },
                true,
                Some(0),
            ),
            (
                "master switch off plans no zoom, ready",
                |s| {
                    s.scroll_zoom.scroll_engine = Engine::Macpadify;
                    s.general.enabled = false;
                },
                true,
                None,
            ),
        ];
        for (case, edit, ready, want) in cases {
            let mut s = Settings::default();
            edit(&mut s);
            assert_eq!(
                plan_with(&s, *ready, *ready)
                    .0
                    .get(&K::ZoomEnabled)
                    .copied(),
                *want,
                "{case}"
            );
        }
    }

    /// Shipped state: the engine cannot pinch yet, so the MacPadify scroll engine leaves Windows
    /// pinch zoom on. This fails once `ENGINE_PINCH_READY` is flipped, which is intended: the
    /// ROADMAP P5 exit step re-checks this expectation.
    #[test]
    fn shipped_plan_keeps_windows_pinch_zoom_under_macpadify() {
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        assert_eq!(
            SystemPlan::from_settings(&s)
                .0
                .get(&SystemTouchpadKey::ZoomEnabled),
            Some(&1)
        );
    }

    /// The MacPadify scroll engine turns Windows two-finger scrolling off only once it works;
    /// the shipped build keeps Windows scrolling whatever the setting says.
    #[test]
    fn windows_keeps_scrolling_until_the_scroll_engine_is_ready() {
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        let pan = |scroll_ready| {
            plan_with(&s, scroll_ready, false)
                .0
                .get(&SystemTouchpadKey::PanEnabled)
                .copied()
        };
        assert_eq!(pan(true), Some(0));
        assert_eq!(pan(false), Some(1));
        assert_eq!(
            SystemPlan::from_settings(&s)
                .0
                .get(&SystemTouchpadKey::PanEnabled),
            Some(&1),
            "shipped build: the scroll engine is not ready"
        );
        assert!(!runs_macpadify_scroll(&s));
        s.point_click.pointer_engine = Engine::Macpadify;
        assert!(!runs_macpadify_pointer(&s));
    }
}
