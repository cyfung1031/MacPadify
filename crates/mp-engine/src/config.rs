//! Settings compiled into engine units once per settings change (GESTURE_ENGINE.md §7).
//! The engine never reads `mp_config::Settings` directly.

use mp_config::{
    DragStyle, FingerChoice, LookUp, Momentum, PageSwipe, PalmRejection, SecondaryClick, Settings,
};
use mp_core::{DeviceInfo, Micros, Vec2};

#[derive(Debug, Clone, PartialEq)]
/// Settings compiled for one device: what the engine recognizes and its thresholds in engine units.
pub struct EngineConfig {
    /// Physical size of the pad.
    pub pad_size_mm: Vec2,
    /// Width of one horizontal device unit, mm.
    pub x_unit_mm: f32,

    // Tracker
    /// How long a new contact is quarantined before it counts as settled.
    pub settle: Micros,
    /// Palm rejection mode.
    pub palm_rejection: PalmRejection,
    /// Height of the band above the bottom edge where a contact may be a thumb, mm.
    pub thumb_zone_mm: f32,

    // Recognizer enables (a disabled recognizer is never constructed)
    /// One-finger pointer motion (`pointer_engine = macpadify`).
    pub pointer: bool,
    /// Three-finger tap (Look up, or a `tap_three` binding).
    pub tap_three_finger: bool,
    /// Four-finger tap (a `tap_four` binding).
    pub tap_four_finger: bool,
    /// Two-finger double tap for smart zoom.
    pub smart_zoom: bool,
    /// Two-finger tap for the secondary click, made here instead of by Windows
    /// (`mp_config::owns_two_finger_tap`).
    pub secondary_tap: bool,
    /// Secondary click by clicking in the bottom-left corner.
    pub secondary_click_bottom_left: bool,
    /// Physical click with three fingers (a `click_three` binding).
    pub middle_click_three: bool,
    /// Force click for Look up.
    pub force_click_look_up: bool,
    /// Two-finger scrolling (`scroll_engine = macpadify`).
    pub scroll: bool,
    /// Two-finger pinch zoom (MacPadify scroll engine with zoom on).
    pub pinch: bool,
    /// Windows pinches: a scroll keeps out of it.
    pub windows_pinch: bool,
    /// Two-finger rotate.
    pub rotate: bool,
    /// Two-finger horizontal page swipe.
    pub page_swipe_two: bool,
    /// Three-finger horizontal page swipe.
    pub page_swipe_three: bool,
    /// Finger counts on which `Swipe` listens (3 and/or 4).
    pub swipe_fingers: Vec<u8>,
    /// Swipes left and right with this many fingers are followed: desktops move with them.
    pub follow_sideways: Option<u8>,
    /// Swipes up with this many fingers are followed: going back closes what they opened.
    pub follow_up: Option<u8>,
    /// Two-finger swipe in from the right edge (Notification Center).
    pub edge_swipe: bool,
    /// Thumb and three fingers pinch or spread (Launchpad, Show Desktop).
    pub thumb_pinch: bool,
    /// Three-finger drag.
    pub three_finger_drag: bool,
    /// Tap and drag with drag lock.
    pub tap_drag_lock: bool,

    // Thresholds
    /// Longest touch that still counts as a tap.
    pub tap_max_duration: Micros,
    /// Most a finger may move during a tap, mm.
    pub tap_max_travel_mm: f32,
    /// Longest gap between the taps of a double tap.
    pub double_tap_window: Micros,
    /// Travel that commits a swipe, mm.
    pub swipe_min_distance_mm: f32,
    /// How much the main axis must dominate the other for a swipe to have a direction.
    pub swipe_direction_ratio: f32,
    /// Width of the edge band an edge swipe starts in, mm.
    pub edge_zone_mm: f32,
    /// Relative scale change that commits a pinch.
    pub pinch_min_scale: f32,
    /// Angle that commits a rotate, degrees.
    pub rotate_min_deg: f32,
    /// After a swipe, how long further swipes of the same finger count are ignored.
    pub cooldown: Micros,
    /// Momentum decay time constant; `None` = momentum off.
    pub momentum_tau: Option<Micros>,

    // Three-finger drag
    /// Finger travel that starts a three-finger drag, mm.
    pub drag_start_mm: f32,
    /// How long the button stays down after the fingers drop below three.
    pub drag_release_delay: Micros,
    /// Two fingers keep a started drag going.
    pub drag_continue_with_two: bool,
    /// One finger keeps a started drag going (`dragging.continue_with_one_finger`).
    pub drag_continue_with_one: bool,
    /// While one finger continues a drag, the drag moves the cursor. False while Windows moves
    /// the pointer for one finger (the Windows pointer engine): both moving it would double it.
    pub drag_one_finger_moves: bool,
    /// A one-frame step larger than this is a sensor glitch, not motion, mm (0 = no limit).
    pub drag_max_jump_mm: f32,
}

/// Finger counts that have at least one custom swipe binding (`swipe_<dir>_three|four`) that
/// can fire, globally or in an app rule (`mp_config::binding_in_use`, shared with the system
/// plan). Three fingers are left out under the three-finger drag (`drag`): a three-finger swipe
/// starts a drag there, so the binding could never fire (GESTURE_ENGINE.md §4.2).
fn custom_swipe_fingers(s: &Settings, drag: bool) -> impl Iterator<Item = u8> {
    let b = &s.bindings;
    let used = |keys: [(&str, &mp_config::Action); 4]| {
        keys.iter()
            .any(|(key, action)| mp_config::binding_in_use(s, key, action))
    };
    let three = !drag
        && used([
            ("swipe_up_three", &b.swipe_up_three),
            ("swipe_down_three", &b.swipe_down_three),
            ("swipe_left_three", &b.swipe_left_three),
            ("swipe_right_three", &b.swipe_right_three),
        ]);
    let four = used([
        ("swipe_up_four", &b.swipe_up_four),
        ("swipe_down_four", &b.swipe_down_four),
        ("swipe_left_four", &b.swipe_left_four),
        ("swipe_right_four", &b.swipe_right_four),
    ]);
    [(three, 3u8), (four, 4u8)]
        .into_iter()
        .filter_map(|(on, n)| on.then_some(n))
}

impl EngineConfig {
    /// Compiles `s` for `device`. Pure; call it again whenever settings or the device change.
    pub fn compile(s: &Settings, device: &DeviceInfo) -> EngineConfig {
        let s = &s.in_effect();
        let a = &s.advanced;
        let g = &s.gestures;
        let mut swipe_fingers: Vec<u8> =
            [g.swipe_between_desktops, g.mission_control, g.app_expose]
                .into_iter()
                .filter_map(FingerChoice::fingers)
                .collect();
        if matches!(
            g.swipe_between_pages,
            PageSwipe::Three | PageSwipe::TwoOrThree
        ) {
            swipe_fingers.push(3);
        }
        // Custom direction bindings (global or in any app rule) make their finger count
        // eligible too, so a custom swipe is reachable with every named swipe off. The mapper
        // resolves the binding for the foreground app; the recognizer only decides the count.
        // The three-finger drag, unless this touchpad turns it off (SETTINGS_SPEC.md §7).
        let three_finger_drag = s.dragging.style == DragStyle::ThreeFinger
            && s.devices
                .get(&device.key)
                .is_none_or(|o| o.three_finger_drag);
        swipe_fingers.extend(custom_swipe_fingers(s, three_finger_drag));
        swipe_fingers.sort_unstable();
        swipe_fingers.dedup();

        let macpadify_scroll = mp_config::runs_macpadify_scroll(s);

        EngineConfig {
            pad_size_mm: device.size_mm(),
            x_unit_mm: device.x.extent_mm / device.x.logical_span() as f32,
            settle: Micros::from_ms(a.finger_settle_ms.into()),
            palm_rejection: a.palm_rejection,
            thumb_zone_mm: a.thumb_zone_mm,

            pointer: mp_config::runs_macpadify_pointer(s),
            tap_three_finger: mp_config::uses_tap_three(s),
            tap_four_finger: mp_config::uses_tap_four(s),
            smart_zoom: mp_config::uses_smart_zoom(s),
            secondary_tap: mp_config::owns_two_finger_tap(s),
            secondary_click_bottom_left: s.point_click.secondary_click
                == SecondaryClick::BottomLeft,
            middle_click_three: mp_config::binding_in_use(
                s,
                "click_three",
                &s.bindings.click_three,
            ),
            force_click_look_up: s.point_click.look_up == LookUp::ForceClick,
            scroll: macpadify_scroll,
            pinch: s.scroll_zoom.zoom_in_out && !mp_config::windows_takes_pinch(s),
            windows_pinch: mp_config::windows_takes_pinch(s),
            rotate: s.scroll_zoom.rotate,
            page_swipe_two: macpadify_scroll
                && matches!(
                    g.swipe_between_pages,
                    PageSwipe::TwoFingerScroll | PageSwipe::TwoOrThree
                ),
            page_swipe_three: matches!(
                g.swipe_between_pages,
                PageSwipe::Three | PageSwipe::TwoOrThree
            ),
            swipe_fingers,
            follow_sideways: g.swipe_between_desktops.fingers(),
            follow_up: g.mission_control.fingers(),
            edge_swipe: g.notification_center,
            thumb_pinch: g.launchpad || g.show_desktop,
            three_finger_drag,
            tap_drag_lock: s.dragging.style == DragStyle::DoubleTapLock,

            tap_max_duration: Micros::from_ms(a.tap_max_duration_ms.into()),
            tap_max_travel_mm: a.tap_max_travel_mm,
            double_tap_window: Micros::from_ms(a.double_tap_window_ms.into()),
            swipe_min_distance_mm: a.swipe_min_distance_mm,
            swipe_direction_ratio: a.swipe_direction_ratio,
            edge_zone_mm: a.edge_zone_mm,
            pinch_min_scale: a.pinch_min_scale,
            rotate_min_deg: a.rotate_min_deg,
            cooldown: Micros::from_ms(a.gesture_cooldown_ms.into()),
            momentum_tau: match s.scroll_zoom.momentum {
                Momentum::Off => None,
                Momentum::Short => Some(Micros::from_ms(120)),
                Momentum::Natural => Some(Micros::from_ms(325)),
                Momentum::Long => Some(Micros::from_ms(600)),
            },

            drag_start_mm: s.dragging.start_distance_mm,
            drag_release_delay: Micros::from_ms(s.dragging.release_delay_ms.into()),
            drag_continue_with_two: s.dragging.continue_with_two_fingers,
            drag_continue_with_one: s.dragging.continue_with_one_finger,
            drag_one_finger_moves: mp_config::runs_macpadify_pointer(s),
            drag_max_jump_mm: s.dragging.max_jump_mm,
        }
    }

    /// Only what Windows was told to leave to MacPadify and a user cannot do without: pointer,
    /// scrolling, pinch zoom and the secondary click. For a pause, and for a touchpad whose
    /// gestures are off, while Windows' own settings stay as they are.
    pub fn basics(self) -> EngineConfig {
        EngineConfig {
            tap_three_finger: false,
            tap_four_finger: false,
            // Without smart zoom the two-finger tap need not wait for a second one.
            smart_zoom: false,
            middle_click_three: false,
            force_click_look_up: false,
            rotate: false,
            page_swipe_two: false,
            page_swipe_three: false,
            swipe_fingers: Vec::new(),
            edge_swipe: false,
            thumb_pinch: false,
            three_finger_drag: false,
            tap_drag_lock: false,
            ..self
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_compile_to_macos_like_set() {
        let c = EngineConfig::compile(&Settings::default(), &DeviceInfo::mock());
        assert!(c.three_finger_drag);
        assert_eq!(c.swipe_fingers, vec![4]);
        assert!(c.tap_three_finger, "look up");
        assert!(c.smart_zoom && c.secondary_tap);
        assert!(
            !c.scroll && !c.pointer,
            "Windows owns pointer and scroll by default"
        );
        assert!(c.edge_swipe && c.thumb_pinch);
    }

    /// With only the Dragging group on, three fingers drag and nothing else is recognized.
    #[test]
    fn dragging_alone_recognizes_only_the_drag() {
        let mut s = Settings::default();
        s.point_click.pointer_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.pinch_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.rotate = true;
        s.point_click.enabled = false;
        s.scroll_zoom.enabled = false;
        s.gestures.enabled = false;
        let c = EngineConfig::compile(&s, &DeviceInfo::mock());
        assert!(c.three_finger_drag && !c.drag_one_finger_moves);
        assert!(!c.pointer && !c.scroll && !c.pinch && !c.secondary_tap);
        assert_eq!(
            c.clone().basics(),
            EngineConfig {
                three_finger_drag: false,
                ..c
            },
            "nothing besides"
        );
        s.dragging.enabled = false;
        assert!(!EngineConfig::compile(&s, &DeviceInfo::mock()).three_finger_drag);
    }

    /// What a pause leaves running is exactly what the plan keeps from Windows meanwhile.
    #[test]
    fn the_basics_are_what_windows_no_longer_does() {
        let mut s = Settings::default();
        s.point_click.pointer_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.scroll_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.pinch_engine = mp_config::Engine::Macpadify;
        s.scroll_zoom.rotate = true;
        let c = EngineConfig::compile(&s, &DeviceInfo::mock()).basics();
        assert!(c.pointer && c.scroll && c.pinch && c.secondary_tap);
        assert!(!c.smart_zoom && !c.tap_three_finger && !c.tap_four_finger);
        assert!(!c.three_finger_drag && !c.tap_drag_lock && !c.edge_swipe);
        assert!(!c.thumb_pinch && !c.rotate && !c.page_swipe_two);
        assert!(!c.middle_click_three && !c.force_click_look_up);
        assert!(c.swipe_fingers.is_empty());
        let c = EngineConfig::compile(&Settings::default(), &DeviceInfo::mock()).basics();
        assert!(!c.pointer && !c.scroll && !c.pinch, "Windows does these");
    }

    /// MP-11: the engine recognizes a tap exactly when the system plan takes it from Windows,
    /// also when only an app rule binds it.
    #[test]
    fn taps_are_recognized_exactly_when_the_plan_claims_them() {
        use mp_config::{Action, AppRule, SystemAction, SystemPlan, SystemTouchpadKey as K};
        let rule = |key: &str, disable_all: bool| AppRule {
            process: "editor.exe".into(),
            disable_all,
            bindings: [(key.to_string(), Action::system(SystemAction::Copy))]
                .into_iter()
                .collect(),
        };
        let mut off = Settings::default();
        off.point_click.look_up = LookUp::Off;
        for (key, plan_key) in [
            ("tap_three", K::ThreeFingerTapEnabled),
            ("tap_four", K::FourFingerTapEnabled),
        ] {
            for (rules, want) in [
                (vec![], false),
                (vec![rule(key, false)], true),
                (vec![rule(key, true)], false),
                (vec![rule("tap_none", false), rule(key, false)], false),
            ] {
                let mut s = off.clone();
                s.app_rules = rules;
                let c = EngineConfig::compile(&s, &DeviceInfo::mock());
                let on = if key == "tap_three" {
                    c.tap_three_finger
                } else {
                    c.tap_four_finger
                };
                assert_eq!(on, want, "{key} {:?}", s.app_rules);
                assert_eq!(
                    SystemPlan::from_settings(&s).0.contains_key(&plan_key),
                    want
                );
            }
        }
    }

    #[test]
    fn custom_swipe_bindings_make_their_count_eligible() {
        // Review DISC-02: every named swipe off, one custom four-finger binding.
        use mp_config::{Action, AppRule, FingerChoice, PageSwipe};
        let mut s = Settings::default();
        s.gestures.swipe_between_desktops = FingerChoice::Off;
        s.gestures.mission_control = FingerChoice::Off;
        s.gestures.app_expose = FingerChoice::Off;
        s.gestures.swipe_between_pages = PageSwipe::Off;
        let c = EngineConfig::compile(&s, &DeviceInfo::mock());
        assert!(c.swipe_fingers.is_empty());

        let mut global = s.clone();
        global.bindings.swipe_left_four = Action::None;
        global.bindings.swipe_up_four = Action::system(mp_config::SystemAction::NextDesktop);
        let c = EngineConfig::compile(&global, &DeviceInfo::mock());
        assert_eq!(c.swipe_fingers, vec![4]);

        let mut per_app = s.clone();
        per_app.app_rules.push(AppRule {
            process: "x.exe".into(),
            disable_all: false,
            bindings: [(
                "swipe_down_three".to_string(),
                Action::system(mp_config::SystemAction::NextDesktop),
            )]
            .into_iter()
            .collect(),
        });
        // Under the three-finger drag the three-finger count is the drag's (see the test below),
        // so the app-only binding is only reachable with the drag off.
        per_app.dragging.style = DragStyle::Off;
        let c = EngineConfig::compile(&per_app, &DeviceInfo::mock());
        assert_eq!(
            c.swipe_fingers,
            vec![3],
            "app-only custom binding is reachable"
        );
    }

    #[test]
    fn a_touchpad_can_turn_the_three_finger_drag_off() {
        use mp_config::{Action, DeviceOverrides, SystemAction};
        let mut s = Settings::default();
        s.bindings.swipe_up_three = Action::system(SystemAction::NextDesktop);
        let pad = DeviceInfo::mock();
        s.devices.insert(
            pad.key.clone(),
            DeviceOverrides {
                three_finger_drag: false,
                ..DeviceOverrides::default()
            },
        );
        let off = EngineConfig::compile(&s, &pad);
        assert!(!off.three_finger_drag);
        assert!(
            off.swipe_fingers.contains(&3),
            "three fingers swipe there instead"
        );

        let other = DeviceInfo {
            key: mp_core::DeviceKey::new(9, 9, "other"),
            ..DeviceInfo::mock()
        };
        let on = EngineConfig::compile(&s, &other);
        assert!(on.three_finger_drag, "other touchpads keep the drag");
        assert!(!on.swipe_fingers.contains(&3));
    }

    #[test]
    fn three_finger_drag_keeps_custom_three_finger_swipes_out() {
        // Review E-03: under the three-finger drag, a three-finger swipe starts a drag, so a
        // custom three-finger binding could never fire (GESTURE_ENGINE §4.2). Only four fingers
        // listen, globally or in an app rule.
        use mp_config::{Action, AppRule, SystemAction};
        let mut s = Settings::default();
        assert_eq!(s.dragging.style, DragStyle::ThreeFinger);
        s.bindings.swipe_up_three = Action::system(SystemAction::NextDesktop);
        let c = EngineConfig::compile(&s, &DeviceInfo::mock());
        assert_eq!(c.swipe_fingers, vec![4]);

        s.app_rules.push(AppRule {
            process: "x.exe".into(),
            disable_all: false,
            bindings: [(
                "swipe_down_three".to_string(),
                Action::system(SystemAction::NextDesktop),
            )]
            .into_iter()
            .collect(),
        });
        let c = EngineConfig::compile(&s, &DeviceInfo::mock());
        assert_eq!(c.swipe_fingers, vec![4]);

        s.dragging.style = DragStyle::Off;
        let c = EngineConfig::compile(&s, &DeviceInfo::mock());
        assert_eq!(c.swipe_fingers, vec![3, 4], "no drag, so three is free");
    }
}
