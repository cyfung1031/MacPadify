//! Clamping + conflict resolution. docs/SETTINGS_SPEC.md §8 (ranges) and §9 (conflicts).
//! Run after every load and every edit; the UI renders the returned warnings under the rows.
//!
//! Policy: values that parse are clamped, never rejected. Out-of-range numbers go to the nearest
//! bound; NaN and infinities go to the default; a valid enum value the field does not allow (a
//! drag button of `x1`) is mapped to an allowed one. Text that cannot mean anything is reset to
//! the default and logged, not reported to the UI, because the UI has no row to show it under.
//!
//! Structural problems are not this module's: a value of the wrong type or an enum spelling no
//! version ever wrote fails parsing, and the store treats the whole file as corrupt (backed up,
//! defaults used). See `store`.

use serde::{Deserialize, Serialize};

use crate::action::{Action, KeyChord};
use crate::chord::ChordError;
use crate::schema::*;
use crate::system_plan::{engine_takes_pinch, ENGINE_PINCH_READY};

/// Lower bound of `advanced.finger_settle_ms` (quarantine before a new finger affects motion).
/// Below about two report intervals (~10 ms each, references/windows-precision-touchpad.md §5,
/// VERIFY on hardware) a finger would count as settled on its first or second report, which is
/// what the quarantine exists to prevent. The setting is not the assembler's lift silence: that is
/// the fixed `mp_core::LIFT_SILENCE` (review HARD-02).
pub const FINGER_SETTLE_MIN_MS: u32 = 20;

/// Upper bound of `advanced.finger_settle_ms`. Past about 200 ms a new finger is ignored long
/// enough that the gesture it joins feels unresponsive.
pub const FINGER_SETTLE_MAX_MS: u32 = 200;

// Compile-time guard: the range must be non-empty.
const _: () = assert!(
    FINGER_SETTLE_MIN_MS <= FINGER_SETTLE_MAX_MS,
    "finger_settle_ms lower bound must not exceed the upper bound"
);

/// A user-visible note: a forced change, or an advisory about a state that holds. `key` is the
/// TOML path of the row the UI shows the note under.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Warning {
    /// TOML path of the row the note belongs to, for example `dragging.style`.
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

/// Clamp every numeric field into range, normalize text fields, and resolve cross-field
/// conflicts in place, returning the notes to show. Idempotent: a second call changes nothing and
/// reports no forced change again. Notes about a kept state repeat on every call while the state
/// holds: a shadowed binding (rule 2b) and the pinch advisory (rule 4).
pub fn normalize(s: &mut Settings) -> Vec<Warning> {
    normalize_with(s, ENGINE_PINCH_READY)
}

/// [`normalize`] with the engine's pinch readiness passed in, so both states can be tested.
fn normalize_with(s: &mut Settings, pinch_ready: bool) -> Vec<Warning> {
    let mut w = Vec::new();
    // The version describes the schema this build writes, not the data it was given: `version`
    // arrives from IPC JSON and must not survive a save.
    s.version = CURRENT_VERSION;
    clamp_ranges(s);
    if normalize_text(s) {
        w.push(Warning::new("general.pause_hotkey", "warn-hotkey-invalid"));
    }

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
    // Runs after rule 1, so a three-finger-drag conflict is reported as rule 1's warning.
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

    // Rule 2b: a binding that a gesture setting claims first is kept, but it can never run, so
    // it is reported under its row. Reported rather than cleared: the user's choice survives a
    // later change to the gesture setting.
    for key in shadowed_bindings(s) {
        w.push(Warning::new(key, "warn-binding-shadowed"));
    }

    // Rule 4 is an advisory, not a change: while the engine takes pinch, Windows pinch zoom is
    // off (`system_plan`), so say why the zoom row still reads On.
    if engine_takes_pinch(s, pinch_ready) {
        w.push(Warning::new(
            "scroll_zoom.zoom_in_out",
            "warn-zoom-macpadify-pinch",
        ));
    }

    // Rule 5 is runtime (hook install failure) and reported by the agent, not here.
    w
}

/// Rows of the swipe bindings that a gesture setting claims before them. The mapper
/// (`mp_actions::mapper::binding_key`) tries, for a swipe, desktops, then three-finger pages
/// (horizontal only), then Mission Control (up) and App Exposé (down), and only then the
/// per-direction binding. Returns the rows the user set (`none` shadows nothing visible) whose
/// finger count and direction a setting claims. Keep in step with `binding_key`.
fn shadowed_bindings(s: &Settings) -> Vec<&'static str> {
    let g = &s.gestures;
    let b = &s.bindings;
    let pages_claim_three = matches!(
        g.swipe_between_pages,
        PageSwipe::Three | PageSwipe::TwoOrThree
    );
    let desktops = g.swipe_between_desktops.fingers();
    let mission = g.mission_control.fingers();
    let app_expose = g.app_expose.fingers();
    let horizontal_three = desktops == Some(3) || pages_claim_three;
    let rows = [
        (
            horizontal_three,
            "bindings.swipe_left_three",
            &b.swipe_left_three,
        ),
        (
            horizontal_three,
            "bindings.swipe_right_three",
            &b.swipe_right_three,
        ),
        (
            mission == Some(3),
            "bindings.swipe_up_three",
            &b.swipe_up_three,
        ),
        (
            app_expose == Some(3),
            "bindings.swipe_down_three",
            &b.swipe_down_three,
        ),
        (
            desktops == Some(4),
            "bindings.swipe_left_four",
            &b.swipe_left_four,
        ),
        (
            desktops == Some(4),
            "bindings.swipe_right_four",
            &b.swipe_right_four,
        ),
        (
            mission == Some(4),
            "bindings.swipe_up_four",
            &b.swipe_up_four,
        ),
        (
            app_expose == Some(4),
            "bindings.swipe_down_four",
            &b.swipe_down_four,
        ),
    ];
    rows.into_iter()
        .filter(|(claimed, _, action)| *claimed && **action != Action::None)
        .map(|(_, key, _)| key)
        .collect()
}

/// Numeric bounds. `unit` fields are 0‥1; `range` fields clamp to `[lo, hi]`.
/// NaN and infinities become the field's default, or "unset" for optional overrides.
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
    fn optional_unit(v: &mut Option<f32>) {
        *v = match *v {
            Some(x) if x.is_finite() => Some(x.clamp(0.0, 1.0)),
            _ => None,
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
    // Only Left, Right and Middle are representable in settings.toml (SETTINGS_SPEC §5).
    if !matches!(
        d.button,
        crate::action::MouseButton::Left
            | crate::action::MouseButton::Right
            | crate::action::MouseButton::Middle
    ) {
        d.button = crate::action::MouseButton::Left;
    }

    // A device override that is NaN means "no override": the global value applies.
    for dev in s.devices.values_mut() {
        optional_unit(&mut dev.tracking_speed);
        optional_unit(&mut dev.dragging_cursor_speed);
        optional_unit(&mut dev.dragging_cursor_acceleration);
    }

    // Fine tuning (§8). The ranges are the implementation's safety bounds; the spec lists the
    // defaults and units only.
    let a = &mut s.advanced;
    a.tap_max_duration_ms = a.tap_max_duration_ms.clamp(50, 500);
    range(&mut a.tap_max_travel_mm, 0.2, 5.0, 1.5);
    a.double_tap_window_ms = a.double_tap_window_ms.clamp(100, 800);
    a.finger_settle_ms = a
        .finger_settle_ms
        .clamp(FINGER_SETTLE_MIN_MS, FINGER_SETTLE_MAX_MS);
    range(&mut a.swipe_min_distance_mm, 3.0, 50.0, 12.0);
    range(&mut a.swipe_direction_ratio, 1.0, 5.0, 1.6);
    range(&mut a.edge_zone_mm, 1.0, 20.0, 6.0);
    range(&mut a.pinch_min_scale, 0.02, 1.0, 0.12);
    range(&mut a.rotate_min_deg, 5.0, 90.0, 20.0);
    range(&mut a.thumb_zone_mm, 0.0, 40.0, 15.0);
    a.gesture_cooldown_ms = a.gesture_cooldown_ms.min(2000);
}

/// The chord error of a key-chord action that does not parse.
fn bad_chord(action: &Action) -> Option<ChordError> {
    match action {
        Action::Keys { chord } => chord.parse().err(),
        _ => None,
    }
}

/// Every global binding with its key, in [`BINDING_KEYS`] order.
fn bindings_mut(b: &mut Bindings) -> [(&'static str, &mut Action); 24] {
    [
        ("look_up", &mut b.look_up),
        ("smart_zoom", &mut b.smart_zoom),
        ("rotate_cw", &mut b.rotate_cw),
        ("rotate_ccw", &mut b.rotate_ccw),
        ("swipe_pages_left", &mut b.swipe_pages_left),
        ("swipe_pages_right", &mut b.swipe_pages_right),
        ("desktops_left", &mut b.desktops_left),
        ("desktops_right", &mut b.desktops_right),
        ("notification_center", &mut b.notification_center),
        ("mission_control", &mut b.mission_control),
        ("app_expose", &mut b.app_expose),
        ("launchpad", &mut b.launchpad),
        ("show_desktop", &mut b.show_desktop),
        ("tap_three", &mut b.tap_three),
        ("tap_four", &mut b.tap_four),
        ("click_three", &mut b.click_three),
        ("swipe_up_three", &mut b.swipe_up_three),
        ("swipe_down_three", &mut b.swipe_down_three),
        ("swipe_left_three", &mut b.swipe_left_three),
        ("swipe_right_three", &mut b.swipe_right_three),
        ("swipe_up_four", &mut b.swipe_up_four),
        ("swipe_down_four", &mut b.swipe_down_four),
        ("swipe_left_four", &mut b.swipe_left_four),
        ("swipe_right_four", &mut b.swipe_right_four),
    ]
}

/// Text fields: language, the pause hotkey, key-chord bindings, and per-app rules. Problems are
/// logged and reset. Returns whether the pause hotkey was reset because it cannot be one.
fn normalize_text(s: &mut Settings) -> bool {
    let mut hotkey_reset = false;
    let g = &mut s.general;
    g.language = normalize_language(&g.language);
    if let Some(chord) = g.pause_hotkey.take() {
        let text = chord.0.trim();
        if !text.is_empty() && !text.eq_ignore_ascii_case("none") {
            let chord = KeyChord(text.to_owned());
            match chord.parse_hotkey() {
                Ok(_) => g.pause_hotkey = Some(chord),
                Err(e) => {
                    log::warn!("settings: pause hotkey {text:?} reset: {e}");
                    hotkey_reset = true;
                }
            }
        }
    }

    // A key-chord binding that does not parse would never send anything (review F5). The
    // global one goes back to its default; an app rule's override is dropped, so the global
    // binding applies.
    let mut defaults = Bindings::default();
    for ((key, action), (_, default)) in bindings_mut(&mut s.bindings)
        .into_iter()
        .zip(bindings_mut(&mut defaults))
    {
        if let Some(e) = bad_chord(action) {
            log::warn!("settings: bindings.{key} reset to its default: {e}");
            *action = default.clone();
        }
    }

    s.app_rules.retain_mut(|rule| {
        rule.process = rule.process.trim().to_owned();
        if rule.process.is_empty() {
            log::warn!("settings: dropping an app rule with no process name");
            return false;
        }
        rule.bindings.retain(|key, action| {
            let known = BINDING_KEYS.contains(&key.as_str());
            if !known {
                log::warn!(
                    "settings: dropping unknown binding key {key:?} in app rule {:?}",
                    rule.process
                );
                return false;
            }
            if let Some(e) = bad_chord(action) {
                log::warn!(
                    "settings: dropping binding {key:?} in app rule {:?}: {e}",
                    rule.process
                );
                return false;
            }
            true
        });
        true
    });
    hotkey_reset
}

/// `"system"`, or a basic BCP-47 tag such as `en-US`, `zh-Hant-TW` or `ja`. Anything else
/// resets to `"system"`.
fn normalize_language(raw: &str) -> String {
    let t = raw.trim();
    if t.eq_ignore_ascii_case("system") {
        return "system".into();
    }
    if is_language_tag(t) {
        return t.to_owned();
    }
    log::warn!(
        "settings: general.language {raw:?} is not \"system\" or a language tag; using \"system\""
    );
    "system".into()
}

/// Basic BCP-47 shape: a 2–3 letter language, then 1–8 character alphanumeric subtags.
/// Not a full RFC 5646 parser; the UI only offers the supported tags.
fn is_language_tag(t: &str) -> bool {
    if t.len() > 35 {
        return false;
    }
    let mut parts = t.split('-');
    let primary_ok = parts
        .next()
        .is_some_and(|p| (2..=3).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphabetic()));
    primary_ok
        && parts.all(|p| (1..=8).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::action::{Action, KeyChord, MouseButton, SystemAction};

    fn warns(s: &mut Settings) -> Vec<(String, String)> {
        normalize(s)
            .into_iter()
            .map(|w| (w.key, w.message_id))
            .collect()
    }

    fn warns_with(s: &mut Settings, pinch_ready: bool) -> Vec<(String, String)> {
        normalize_with(s, pinch_ready)
            .into_iter()
            .map(|w| (w.key, w.message_id))
            .collect()
    }

    // ───────────── defaults and idempotence ─────────────

    #[test]
    fn defaults_are_already_normal() {
        let mut s = Settings::default();
        let before = s.clone();
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s, before);
    }

    #[test]
    fn second_pass_changes_nothing_and_repeats_only_advisories() {
        // Forced changes are reported by the first pass only. The pinch advisory describes a
        // state, so the second pass reports it again while that state holds.
        let mut s = Settings::default();
        s.point_click.tracking_speed = 9.0;
        s.dragging.style = DragStyle::ThreeFinger;
        s.gestures.mission_control = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        s.general.language = "  ".into();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        let first = normalize_with(&mut s, true);
        assert!(first.contains(&Warning::new(
            "scroll_zoom.zoom_in_out",
            "warn-zoom-macpadify-pinch"
        )));
        assert!(
            first.len() > 1,
            "the first pass must report the forced changes"
        );
        let once = s.clone();
        assert_eq!(
            normalize_with(&mut s, true),
            vec![Warning::new(
                "scroll_zoom.zoom_in_out",
                "warn-zoom-macpadify-pinch"
            )],
            "second pass: only the advisory"
        );
        assert_eq!(s, once);
    }

    #[test]
    fn normalize_stamps_the_current_version() {
        for in_memory in [0, 2, 7] {
            let mut s = Settings {
                version: in_memory,
                ..Settings::default()
            };
            normalize(&mut s);
            assert_eq!(s.version, CURRENT_VERSION, "in-memory version {in_memory}");
        }
    }

    #[test]
    fn default_bindings_use_only_known_keys() {
        // Every default binding key must be one that BINDING_KEYS names.
        let table = toml::Table::try_from(Bindings::default()).unwrap();
        for key in table.keys() {
            assert!(
                BINDING_KEYS.contains(&key.as_str()),
                "{key} missing from BINDING_KEYS"
            );
        }
    }

    #[test]
    fn binding_keys_match_the_bindings_struct() {
        let table = toml::Table::try_from(Bindings::default()).unwrap();
        let mut from_struct: Vec<&str> = table.keys().map(String::as_str).collect();
        from_struct.sort_unstable();
        let mut listed = BINDING_KEYS.to_vec();
        listed.sort_unstable();
        assert_eq!(listed, from_struct);
    }

    // ───────────── rule 1: three-finger drag ─────────────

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
    fn three_finger_drag_moves_every_three_finger_choice_and_reports_each() {
        let mut s = Settings::default();
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.mission_control = FingerChoice::Three;
        s.gestures.app_expose = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        let w = warns(&mut s);
        assert_eq!(s.gestures.swipe_between_desktops, FingerChoice::Four);
        assert_eq!(s.gestures.mission_control, FingerChoice::Four);
        assert_eq!(s.gestures.app_expose, FingerChoice::Four);
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
        assert_eq!(
            w,
            vec![
                (
                    "gestures.swipe_between_desktops".into(),
                    "warn-moved-to-four-fingers-drag".into()
                ),
                (
                    "gestures.mission_control".into(),
                    "warn-moved-to-four-fingers-drag".into()
                ),
                (
                    "gestures.app_expose".into(),
                    "warn-moved-to-four-fingers-drag".into()
                ),
                (
                    "gestures.swipe_between_pages".into(),
                    "warn-pages-two-fingers-drag".into()
                ),
            ]
        );
    }

    #[test]
    fn three_finger_drag_leaves_four_finger_and_off_choices_alone() {
        let mut s = Settings::default();
        s.gestures.mission_control = FingerChoice::Off;
        s.gestures.app_expose = FingerChoice::Four;
        s.gestures.swipe_between_desktops = FingerChoice::Four;
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s.gestures.mission_control, FingerChoice::Off);
    }

    #[test]
    fn three_finger_drag_keeps_two_finger_and_off_page_swipes() {
        for pages in [PageSwipe::Off, PageSwipe::TwoFingerScroll] {
            let mut s = Settings::default();
            s.gestures.swipe_between_pages = pages;
            assert!(normalize(&mut s).is_empty());
            assert_eq!(s.gestures.swipe_between_pages, pages);
        }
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
    fn double_tap_drag_styles_do_not_claim_three_fingers() {
        for style in [DragStyle::DoubleTap, DragStyle::DoubleTapLock] {
            let mut s = Settings::default();
            s.dragging.style = style;
            s.gestures.mission_control = FingerChoice::Three;
            s.gestures.swipe_between_pages = PageSwipe::Three;
            assert!(normalize(&mut s).is_empty(), "{style:?}");
            assert_eq!(s.gestures.mission_control, FingerChoice::Three);
            assert_eq!(s.gestures.swipe_between_pages, PageSwipe::Three);
        }
    }

    // ───────────── rule 2: one horizontal three-finger gesture ─────────────

    #[test]
    fn desktops_win_over_pages_when_drag_is_off() {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        assert_eq!(
            warns(&mut s),
            vec![(
                "gestures.swipe_between_pages".into(),
                "warn-pages-conflict-desktops".into()
            )]
        );
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
        assert_eq!(s.gestures.swipe_between_desktops, FingerChoice::Three);
    }

    #[test]
    fn two_or_three_pages_also_yield_to_three_finger_desktops() {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::TwoOrThree;
        normalize(&mut s);
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
    }

    #[test]
    fn pages_keep_three_fingers_when_desktops_use_four() {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.swipe_between_desktops = FingerChoice::Four;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::Three);
    }

    #[test]
    fn drag_rule_takes_precedence_so_only_its_warning_is_shown() {
        // Drag on turns desktops into four and pages into two-finger. Rule 2 then has nothing
        // left to do, so the user sees exactly one warning per changed row.
        let mut s = Settings::default();
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::Three;
        let w = warns(&mut s);
        assert!(
            w.iter().all(|(_, id)| id != "warn-pages-conflict-desktops"),
            "{w:?}"
        );
        assert!(
            w.iter().any(|(_, id)| id == "warn-pages-two-fingers-drag"),
            "{w:?}"
        );
        assert_eq!(s.gestures.swipe_between_pages, PageSwipe::TwoFingerScroll);
    }

    // ───────────── advisory: the engine takes pinch ─────────────

    fn pinch_advisory() -> (String, String) {
        (
            "scroll_zoom.zoom_in_out".into(),
            "warn-zoom-macpadify-pinch".into(),
        )
    }

    #[test]
    fn pinch_advisory_only_while_the_engine_takes_pinch() {
        // Advisory, not a forced change: reported on every pass while it holds, and only when
        // Windows pinch zoom is off because of the engine (zoom wanted, MacPadify scroll engine,
        // master switch on, engine can pinch).
        let cases = [
            (
                "macpadify, zoom on, ready",
                Engine::Macpadify,
                true,
                true,
                true,
                true,
            ),
            (
                "macpadify, zoom on, not ready",
                Engine::Macpadify,
                true,
                true,
                false,
                false,
            ),
            (
                "macpadify, zoom off, ready",
                Engine::Macpadify,
                false,
                true,
                true,
                false,
            ),
            (
                "windows engine, zoom on, ready",
                Engine::Windows,
                true,
                true,
                true,
                false,
            ),
            (
                "macpadify, master switch off, ready",
                Engine::Macpadify,
                true,
                false,
                true,
                false,
            ),
        ];
        for (case, engine, zoom, enabled, ready, want) in cases {
            let mut s = Settings::default();
            s.scroll_zoom.scroll_engine = engine;
            s.scroll_zoom.zoom_in_out = zoom;
            s.general.enabled = enabled;
            assert_eq!(
                warns_with(&mut s, ready).contains(&pinch_advisory()),
                want,
                "{case}"
            );
            assert_eq!(
                warns_with(&mut s, ready).contains(&pinch_advisory()),
                want,
                "{case}, second pass"
            );
        }
    }

    /// Shipped state: the engine cannot pinch yet, so the advisory stays silent. This fails once
    /// `ENGINE_PINCH_READY` is flipped, which is intended: the ROADMAP P5 exit step re-checks it.
    #[test]
    fn shipped_build_stays_silent_about_pinch() {
        let mut s = Settings::default();
        s.scroll_zoom.scroll_engine = Engine::Macpadify;
        assert!(!warns(&mut s).contains(&pinch_advisory()));
    }

    // ───────────── ranges: clamping ─────────────

    #[test]
    fn out_of_range_values_are_clamped() {
        let mut s = Settings::default();
        s.point_click.tracking_speed = 7.0;
        s.dragging.start_distance_mm = f32::NAN;
        normalize(&mut s);
        assert_eq!(s.point_click.tracking_speed, 1.0);
        assert_eq!(s.dragging.start_distance_mm, 2.0);
    }

    #[test]
    fn unit_fields_clamp_at_both_ends_and_default_on_nan_or_infinity() {
        type Field = fn(&mut Settings) -> &mut f32;
        let cases: [(&str, Field); 6] = [
            ("tracking_speed", |s| &mut s.point_click.tracking_speed),
            ("acceleration", |s| &mut s.point_click.acceleration),
            ("haptic_intensity", |s| &mut s.point_click.haptic_intensity),
            ("scroll_speed", |s| &mut s.scroll_zoom.scroll_speed),
            ("cursor_speed", |s| &mut s.dragging.cursor_speed),
            ("cursor_acceleration", |s| {
                &mut s.dragging.cursor_acceleration
            }),
        ];
        for (name, field) in cases {
            for (input, want) in [
                (-3.0, 0.0),
                (0.0, 0.0),
                (1.0, 1.0),
                (1.5, 1.0),
                (f32::NAN, 0.5),
                (f32::INFINITY, 0.5),
                (f32::NEG_INFINITY, 0.5),
            ] {
                let mut s = Settings::default();
                *field(&mut s) = input;
                normalize(&mut s);
                assert_eq!(*field(&mut s), want, "{name} from {input}");
            }
        }
    }

    #[test]
    fn release_delay_clamps_to_two_seconds_and_keeps_zero() {
        let mut s = Settings::default();
        s.dragging.release_delay_ms = 2001;
        normalize(&mut s);
        assert_eq!(s.dragging.release_delay_ms, 2000);
        s.dragging.release_delay_ms = 0;
        normalize(&mut s);
        assert_eq!(s.dragging.release_delay_ms, 0, "0 means drop immediately");
        s.dragging.release_delay_ms = u32::MAX;
        normalize(&mut s);
        assert_eq!(s.dragging.release_delay_ms, 2000);
    }

    #[test]
    fn start_distance_bounds_are_inclusive() {
        for (input, want) in [
            (0.1, 0.5),
            (0.5, 0.5),
            (10.0, 10.0),
            (10.5, 10.0),
            (f32::NAN, 2.0),
        ] {
            let mut s = Settings::default();
            s.dragging.start_distance_mm = input;
            normalize(&mut s);
            assert_eq!(s.dragging.start_distance_mm, want, "from {input}");
        }
    }

    #[test]
    fn max_jump_zero_is_off_and_bounded_above_by_thirty() {
        for (input, want) in [
            (-1.0, 0.0),
            (0.0, 0.0),
            (30.0, 30.0),
            (31.0, 30.0),
            (f32::NAN, 0.0),
        ] {
            let mut s = Settings::default();
            s.dragging.max_jump_mm = input;
            normalize(&mut s);
            assert_eq!(s.dragging.max_jump_mm, want, "from {input}");
        }
    }

    #[test]
    fn smoothing_frames_bounded_one_to_ten() {
        for (input, want) in [(0u8, 1u8), (1, 1), (10, 10), (11, 10), (255, 10)] {
            let mut s = Settings::default();
            s.dragging.smoothing_frames = input;
            normalize(&mut s);
            assert_eq!(s.dragging.smoothing_frames, want, "from {input}");
        }
    }

    #[test]
    fn device_overrides_clamp_and_nan_means_inherit() {
        let mut s = Settings::default();
        let key = mp_core::DeviceKey::new(1, 2, "a");
        s.devices.insert(
            key.clone(),
            DeviceOverrides {
                name: None,
                enabled: true,
                tracking_speed: Some(f32::NAN),
                dragging_cursor_speed: Some(3.0),
                dragging_cursor_acceleration: Some(-1.0),
                three_finger_drag: true,
            },
        );
        normalize(&mut s);
        let dev = &s.devices[&key];
        assert_eq!(dev.tracking_speed, None, "NaN is no override");
        assert_eq!(dev.dragging_cursor_speed, Some(1.0));
        assert_eq!(dev.dragging_cursor_acceleration, Some(0.0));
    }

    #[test]
    fn device_overrides_within_range_are_untouched() {
        let mut s = Settings::default();
        let key = mp_core::DeviceKey::new(1, 2, "a");
        s.devices.insert(
            key.clone(),
            DeviceOverrides {
                name: Some("x".into()),
                enabled: false,
                tracking_speed: Some(0.25),
                dragging_cursor_speed: None,
                dragging_cursor_acceleration: Some(0.5),
                three_finger_drag: false,
            },
        );
        let before = s.clone();
        assert!(normalize(&mut s).is_empty());
        assert_eq!(s, before);
    }

    #[test]
    fn advanced_fine_tuning_clamps_to_its_bounds() {
        let mut s = Settings::default();
        let a = &mut s.advanced;
        a.tap_max_duration_ms = 10;
        a.tap_max_travel_mm = 9.0;
        a.double_tap_window_ms = 2000;
        a.finger_settle_ms = 999;
        a.swipe_min_distance_mm = 0.0;
        a.swipe_direction_ratio = 0.5;
        a.edge_zone_mm = f32::NAN;
        a.pinch_min_scale = 0.0;
        a.rotate_min_deg = 200.0;
        a.thumb_zone_mm = -4.0;
        a.gesture_cooldown_ms = u32::MAX;
        normalize(&mut s);
        let a = &s.advanced;
        assert_eq!(a.tap_max_duration_ms, 50);
        assert_eq!(a.tap_max_travel_mm, 5.0);
        assert_eq!(a.double_tap_window_ms, 800);
        assert_eq!(a.finger_settle_ms, 200);
        assert_eq!(a.swipe_min_distance_mm, 3.0);
        assert_eq!(a.swipe_direction_ratio, 1.0);
        assert_eq!(a.edge_zone_mm, 6.0);
        assert_eq!(a.pinch_min_scale, 0.02);
        assert_eq!(a.rotate_min_deg, 90.0);
        assert_eq!(a.thumb_zone_mm, 0.0);
        assert_eq!(a.gesture_cooldown_ms, 2000);
    }

    #[test]
    fn finger_settle_is_clamped_to_its_range_at_both_boundaries() {
        // (raw, expected): below the minimum, at it, at the maximum, above it, and u32::MAX.
        let cases = [
            (0, 20),
            (19, 20),
            (20, 20),
            (200, 200),
            (201, 200),
            (u32::MAX, 200),
        ];
        for (raw, want) in cases {
            let mut s = Settings::default();
            s.advanced.finger_settle_ms = raw;
            normalize(&mut s);
            assert_eq!(s.advanced.finger_settle_ms, want, "raw {raw}");
        }
        let mut s = Settings::default();
        s.advanced.finger_settle_ms = 120;
        normalize(&mut s);
        assert_eq!(
            s.advanced.finger_settle_ms, 120,
            "values inside the bound are kept"
        );
    }

    #[test]
    fn advanced_defaults_are_inside_their_bounds() {
        let mut s = Settings::default();
        assert!(normalize(&mut s).is_empty());
        let a = &s.advanced;
        assert_eq!(a.tap_max_duration_ms, 180);
        assert_eq!(a.double_tap_window_ms, 300);
        assert_eq!(a.gesture_cooldown_ms, 350);
    }

    // ───────────── button, hotkey, language, app rules ─────────────

    #[test]
    fn drag_button_outside_the_spec_maps_to_primary() {
        for b in [MouseButton::X1, MouseButton::X2] {
            let mut s = Settings::default();
            s.dragging.button = b;
            normalize(&mut s);
            assert_eq!(s.dragging.button, MouseButton::Left, "{b:?}");
        }
        for b in [MouseButton::Right, MouseButton::Middle] {
            let mut s = Settings::default();
            s.dragging.button = b;
            normalize(&mut s);
            assert_eq!(s.dragging.button, b);
        }
    }

    /// MP-23: chords that parse but cannot be a hotkey are refused with a note on their row.
    #[test]
    fn a_pause_hotkey_needs_exactly_one_ordinary_key() {
        for bad in ["Ctrl+Alt", "Win", "A+B", "Ctrl+A+B"] {
            let mut s = Settings::default();
            s.general.pause_hotkey = Some(KeyChord::new(bad));
            assert_eq!(
                warns(&mut s),
                vec![(
                    "general.pause_hotkey".to_string(),
                    "warn-hotkey-invalid".to_string()
                )],
                "{bad}"
            );
            assert_eq!(s.general.pause_hotkey, None, "{bad}");
        }
        for good in ["F9", "Ctrl+Alt+P", "Win+Shift+F1"] {
            let mut s = Settings::default();
            s.general.pause_hotkey = Some(KeyChord::new(good));
            assert!(warns(&mut s).is_empty(), "{good}");
        }
    }

    #[test]
    fn pause_hotkey_that_does_not_parse_is_reset() {
        let mut s = Settings::default();
        s.general.pause_hotkey = Some(KeyChord::new("Ctrl+Hyper+P"));
        let w = normalize(&mut s);
        assert_eq!(s.general.pause_hotkey, None);
        assert_eq!(w[0].message_id, "warn-hotkey-invalid", "shown on its row");
        s.general.pause_hotkey = Some(KeyChord::new("Ctrl+"));
        normalize(&mut s);
        assert_eq!(s.general.pause_hotkey, None);
    }

    #[test]
    fn key_binding_that_does_not_parse_goes_back_to_its_default() {
        let mut s = Settings::default();
        s.bindings.tap_three = Action::Keys {
            chord: KeyChord::new("Ctrl+Nope"),
        };
        s.bindings.tap_four = Action::Keys {
            chord: KeyChord::new("Ctrl+Shift+T"),
        };
        normalize(&mut s);
        assert_eq!(s.bindings.tap_three, Bindings::default().tap_three);
        assert_eq!(
            s.bindings.tap_four,
            Action::Keys {
                chord: KeyChord::new("Ctrl+Shift+T")
            },
            "a chord that parses is kept"
        );
    }

    #[test]
    fn app_rule_key_binding_that_does_not_parse_is_dropped() {
        let mut s = Settings::default();
        let mut rule = AppRule {
            process: "code.exe".into(),
            ..Default::default()
        };
        rule.bindings.insert(
            "tap_three".into(),
            Action::Keys {
                chord: KeyChord::new("Ctrl++"),
            },
        );
        rule.bindings.insert(
            "tap_four".into(),
            Action::Keys {
                chord: KeyChord::new("Ctrl+Plus"),
            },
        );
        s.app_rules.push(rule);
        normalize(&mut s);
        let kept: Vec<&String> = s.app_rules[0].bindings.keys().collect();
        assert_eq!(kept, vec!["tap_four"]);
    }

    #[test]
    fn bindings_mut_lists_every_binding_key_in_order() {
        let mut b = Bindings::default();
        let keys: Vec<&str> = bindings_mut(&mut b).iter().map(|(k, _)| *k).collect();
        assert_eq!(keys, BINDING_KEYS);
    }

    #[test]
    fn blank_pause_hotkey_becomes_none_and_padding_is_trimmed() {
        let mut s = Settings::default();
        s.general.pause_hotkey = Some(KeyChord::new("   "));
        normalize(&mut s);
        assert_eq!(s.general.pause_hotkey, None);

        s.general.pause_hotkey = Some(KeyChord::new("  Ctrl+Alt+P "));
        normalize(&mut s);
        assert_eq!(s.general.pause_hotkey, Some(KeyChord::new("Ctrl+Alt+P")));

        s.general.pause_hotkey = Some(KeyChord::new("None"));
        normalize(&mut s);
        assert_eq!(s.general.pause_hotkey, None);
    }

    #[test]
    fn language_accepts_system_and_basic_tags() {
        for (input, want) in [
            ("system", "system"),
            ("System", "system"),
            (" system ", "system"),
            ("en-US", "en-US"),
            ("fr-FR", "fr-FR"),
            ("ja", "ja"),
            ("zh-Hant-TW", "zh-Hant-TW"),
            ("  de-DE  ", "de-DE"),
        ] {
            assert_eq!(normalize_language(input), want, "{input:?}");
        }
    }

    #[test]
    fn language_rejects_malformed_tags_and_resets_to_system() {
        for input in [
            "",
            "e",
            "english",
            "en_US",
            "en--US",
            "-en",
            "en-",
            "en-US-",
            "1a",
            "en-abcdefghi",
            "x".repeat(40).as_str(),
        ] {
            assert_eq!(normalize_language(input), "system", "{input:?}");
        }
    }

    #[test]
    fn language_tag_shape_matches_bcp47_basics() {
        assert!(is_language_tag("sr-Latn-RS"));
        assert!(is_language_tag("en-419"));
        assert!(
            !is_language_tag("en-US-abcdefghi"),
            "subtags are at most 8 characters"
        );
    }

    #[test]
    fn app_rules_drop_blank_processes_and_unknown_binding_keys() {
        let mut s = Settings::default();
        let mut keep = AppRule {
            process: "  photoshop.exe ".into(),
            disable_all: true,
            ..AppRule::default()
        };
        keep.bindings.insert("look_up".into(), Action::None);
        keep.bindings.insert("made_up_gesture".into(), Action::None);
        s.app_rules = vec![
            AppRule {
                process: "   ".into(),
                ..AppRule::default()
            },
            keep,
        ];
        normalize(&mut s);
        assert_eq!(s.app_rules.len(), 1);
        assert_eq!(s.app_rules[0].process, "photoshop.exe");
        assert!(s.app_rules[0].disable_all);
        assert_eq!(
            s.app_rules[0].bindings.keys().collect::<Vec<_>>(),
            vec!["look_up"]
        );
    }

    #[test]
    fn app_rule_overrides_may_disable_a_binding_with_none() {
        let mut s = Settings::default();
        let mut rule = AppRule {
            process: "x.exe".into(),
            ..AppRule::default()
        };
        rule.bindings.insert("launchpad".into(), Action::None);
        s.app_rules.push(rule.clone());
        normalize(&mut s);
        assert_eq!(s.app_rules, vec![rule]);
    }

    #[test]
    fn app_rule_with_a_system_override_survives() {
        let mut s = Settings::default();
        let mut rule = AppRule {
            process: "x.exe".into(),
            ..AppRule::default()
        };
        rule.bindings.insert(
            "show_desktop".into(),
            Action::system(SystemAction::TaskView),
        );
        s.app_rules.push(rule.clone());
        normalize(&mut s);
        assert_eq!(s.app_rules, vec![rule]);
    }

    // ───────────── rule 2b: bindings that a gesture setting shadows ─────────────

    /// A gesture setting change, applied to a test's settings.
    type Claim = fn(&mut Settings);

    /// Defaults with three-finger drag off and no swipe setting claiming anything, so each test
    /// sets only the claim it means (the defaults claim four fingers for three of them).
    fn unclaimed() -> Settings {
        let mut s = Settings::default();
        s.dragging.style = DragStyle::Off;
        s.gestures.swipe_between_desktops = FingerChoice::Off;
        s.gestures.mission_control = FingerChoice::Off;
        s.gestures.app_expose = FingerChoice::Off;
        s
    }

    fn binding_mut<'a>(b: &'a mut Bindings, key: &str) -> &'a mut Action {
        match key {
            "swipe_left_three" => &mut b.swipe_left_three,
            "swipe_right_three" => &mut b.swipe_right_three,
            "swipe_up_three" => &mut b.swipe_up_three,
            "swipe_down_three" => &mut b.swipe_down_three,
            "swipe_left_four" => &mut b.swipe_left_four,
            "swipe_right_four" => &mut b.swipe_right_four,
            "swipe_up_four" => &mut b.swipe_up_four,
            "swipe_down_four" => &mut b.swipe_down_four,
            other => panic!("not a swipe binding: {other}"),
        }
    }

    fn user_action() -> Action {
        Action::system(SystemAction::ShowDesktop)
    }

    #[test]
    fn every_clash_pair_warns_on_the_shadowed_binding_and_keeps_it() {
        // (claiming setting, shadowed binding). Each pair is a three- or four-finger swipe that a
        // gesture setting claims first in `mp_actions::mapper::binding_key`.
        let clashes: Vec<(Claim, &str)> = vec![
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Three,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Three,
                "swipe_right_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::Three,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::Three,
                "swipe_right_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::TwoOrThree,
                "swipe_right_three",
            ),
            (
                |s| s.gestures.mission_control = FingerChoice::Three,
                "swipe_up_three",
            ),
            (
                |s| s.gestures.app_expose = FingerChoice::Three,
                "swipe_down_three",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Four,
                "swipe_left_four",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Four,
                "swipe_right_four",
            ),
            (
                |s| s.gestures.mission_control = FingerChoice::Four,
                "swipe_up_four",
            ),
            (
                |s| s.gestures.app_expose = FingerChoice::Four,
                "swipe_down_four",
            ),
        ];
        for (claim, key) in clashes {
            let mut s = unclaimed();
            claim(&mut s);
            *binding_mut(&mut s.bindings, key) = user_action();
            let w = warns(&mut s);
            assert_eq!(
                w,
                vec![(format!("bindings.{key}"), "warn-binding-shadowed".into())],
                "{key}"
            );
            assert_eq!(
                *binding_mut(&mut s.bindings, key),
                user_action(),
                "{key} kept"
            );
        }
    }

    #[test]
    fn non_clashing_settings_and_unset_bindings_do_not_warn() {
        // Same finger count and direction only: a vertical claim never shadows a horizontal
        // binding and the reverse, a claim on the other finger count shadows nothing, and an
        // unset binding (`none`) has nothing to hide.
        let claims: Vec<(Claim, &str)> = vec![
            (
                |s| s.gestures.mission_control = FingerChoice::Three,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.mission_control = FingerChoice::Three,
                "swipe_down_three",
            ),
            (
                |s| s.gestures.app_expose = FingerChoice::Four,
                "swipe_up_four",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Three,
                "swipe_up_three",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Four,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::TwoFingerScroll,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::TwoOrThree,
                "swipe_up_three",
            ),
            (
                |s| s.gestures.swipe_between_pages = PageSwipe::Three,
                "swipe_left_four",
            ),
            (
                |s| s.gestures.swipe_between_desktops = FingerChoice::Off,
                "swipe_left_three",
            ),
            (
                |s| s.gestures.mission_control = FingerChoice::Four,
                "swipe_up_three",
            ),
        ];
        for (claim, key) in claims {
            let mut s = unclaimed();
            claim(&mut s);
            *binding_mut(&mut s.bindings, key) = user_action();
            assert!(warns(&mut s).is_empty(), "{key}");
        }
        // The claimed rows themselves, with every swipe binding unset, are silent too.
        let mut s = unclaimed();
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.mission_control = FingerChoice::Four;
        s.gestures.app_expose = FingerChoice::Three;
        assert!(warns(&mut s).is_empty());
    }

    #[test]
    fn three_finger_drag_turns_a_three_finger_claim_into_a_four_finger_one() {
        // Rule 1 moves Mission Control to four fingers, so the four-finger binding is the one hidden.
        let mut s = Settings::default();
        s.gestures.mission_control = FingerChoice::Three;
        s.bindings.swipe_up_four = user_action();
        s.bindings.swipe_up_three = user_action();
        let w = warns(&mut s);
        assert_eq!(
            w,
            vec![
                (
                    "gestures.mission_control".into(),
                    "warn-moved-to-four-fingers-drag".into()
                ),
                (
                    "bindings.swipe_up_four".into(),
                    "warn-binding-shadowed".into()
                ),
            ]
        );
    }

    #[test]
    fn a_rule_2_fallback_and_a_shadowed_three_finger_row_are_both_reported() {
        // Desktops win the horizontal three-finger clash (rule 2), which also hides the row.
        let mut s = unclaimed();
        s.gestures.swipe_between_desktops = FingerChoice::Three;
        s.gestures.swipe_between_pages = PageSwipe::TwoOrThree;
        s.bindings.swipe_left_three = user_action();
        let w = warns(&mut s);
        assert_eq!(
            w,
            vec![
                (
                    "gestures.swipe_between_pages".into(),
                    "warn-pages-conflict-desktops".into()
                ),
                (
                    "bindings.swipe_left_three".into(),
                    "warn-binding-shadowed".into()
                ),
            ]
        );
    }
}
