//! Settings schema. Every field ↔ one row in docs/SETTINGS_SPEC.md (same names, same defaults).
//! `#[serde(default)]` everywhere: a partial or older file always loads.

use std::collections::BTreeMap;

use mp_core::DeviceKey;
use serde::{Deserialize, Serialize};

use crate::action::{Action, KeyChord, MouseButton, MouseClickKind, SystemAction};

/// Schema version written to `settings.toml`. Bump it together with a `migrate::STEPS` entry.
pub const CURRENT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub version: u32,
    pub general: General,
    pub point_click: PointClick,
    pub scroll_zoom: ScrollZoom,
    pub gestures: Gestures,
    pub dragging: Dragging,
    pub bindings: Bindings,
    pub devices: BTreeMap<DeviceKey, DeviceOverrides>,
    pub app_rules: Vec<AppRule>,
    pub advanced: Advanced,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            version: CURRENT_VERSION,
            general: General::default(),
            point_click: PointClick::default(),
            scroll_zoom: ScrollZoom::default(),
            gestures: Gestures::default(),
            dragging: Dragging::default(),
            bindings: Bindings::default(),
            devices: BTreeMap::new(),
            app_rules: Vec::new(),
            advanced: Advanced::default(),
        }
    }
}

// ───────────────────────────── §1 general ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub enabled: bool,
    pub launch_at_login: bool,
    pub work_with_admin_apps: bool,
    pub show_tray_icon: bool,
    /// `"system"` or a BCP-47 tag.
    pub language: String,
    pub manage_windows_gestures: bool,
    pub restore_windows_gestures_on_exit: bool,
    /// `None` is written to disk as `"none"` (TOML has no null, so an absent key would revert
    /// to the default); see [`crate::disk`]. In JSON (IPC) it is `null`.
    pub pause_hotkey: Option<KeyChord>,
    pub log_level: LogLevel,
}

impl Default for General {
    fn default() -> Self {
        General {
            enabled: true,
            launch_at_login: true,
            work_with_admin_apps: false,
            show_tray_icon: true,
            language: "system".into(),
            manage_windows_gestures: true,
            restore_windows_gestures_on_exit: true,
            pause_hotkey: Some(KeyChord::new("Ctrl+Alt+Shift+T")),
            log_level: LogLevel::Info,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogLevel {
    Off,
    Error,
    Warn,
    #[default]
    Info,
    Debug,
    Trace,
}

// ───────────────────────────── §2 point & click ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PointClick {
    /// 0.0‥1.0
    pub tracking_speed: f32,
    pub pointer_engine: Engine,
    /// 0.0‥1.0, only used when `pointer_engine = macpadify`.
    pub acceleration: f32,
    pub click_pressure: ClickPressure,
    pub force_click_haptics: bool,
    /// 0.0‥1.0
    pub haptic_intensity: f32,
    pub look_up: LookUp,
    pub secondary_click: SecondaryClick,
    pub tap_to_click: bool,
    pub ignore_when_mouse_present: bool,
}

impl Default for PointClick {
    fn default() -> Self {
        PointClick {
            tracking_speed: 0.5,
            pointer_engine: Engine::Windows,
            acceleration: 0.5,
            click_pressure: ClickPressure::Medium,
            force_click_haptics: true,
            haptic_intensity: 0.5,
            look_up: LookUp::ThreeFingerTap,
            secondary_click: SecondaryClick::TwoFinger,
            tap_to_click: true,
            ignore_when_mouse_present: false,
        }
    }
}

/// Who implements a continuous behaviour: Windows' PTP stack or MacPadify's engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Engine {
    #[default]
    Windows,
    Macpadify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClickPressure {
    Light,
    #[default]
    Medium,
    Firm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LookUp {
    Off,
    #[default]
    ThreeFingerTap,
    ForceClick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SecondaryClick {
    Off,
    #[default]
    TwoFinger,
    BottomRight,
    BottomLeft,
}

// ───────────────────────────── §3 scroll & zoom ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ScrollZoom {
    pub natural_scrolling: bool,
    pub scroll_engine: Engine,
    /// 0.0‥1.0, macpadify engine only.
    pub scroll_speed: f32,
    pub momentum: Momentum,
    pub zoom_in_out: bool,
    pub smart_zoom: bool,
    pub rotate: bool,
}

impl Default for ScrollZoom {
    fn default() -> Self {
        ScrollZoom {
            natural_scrolling: true,
            scroll_engine: Engine::Windows,
            scroll_speed: 0.5,
            momentum: Momentum::Natural,
            zoom_in_out: true,
            smart_zoom: true,
            rotate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Momentum {
    Off,
    Short,
    #[default]
    Natural,
    Long,
}

// ───────────────────────────── §4 more gestures ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FingerChoice {
    Off,
    Three,
    Four,
}

impl FingerChoice {
    pub fn fingers(self) -> Option<u8> {
        match self {
            FingerChoice::Off => None,
            FingerChoice::Three => Some(3),
            FingerChoice::Four => Some(4),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageSwipe {
    Off,
    TwoFingerScroll,
    Three,
    TwoOrThree,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Gestures {
    pub swipe_between_pages: PageSwipe,
    pub swipe_between_desktops: FingerChoice,
    pub notification_center: bool,
    pub mission_control: FingerChoice,
    pub app_expose: FingerChoice,
    pub launchpad: bool,
    pub show_desktop: bool,
}

impl Default for Gestures {
    /// Four-finger defaults because three-finger drag is on by default (SETTINGS_SPEC.md §4 ¹).
    fn default() -> Self {
        Gestures {
            swipe_between_pages: PageSwipe::TwoFingerScroll,
            swipe_between_desktops: FingerChoice::Four,
            notification_center: true,
            mission_control: FingerChoice::Four,
            app_expose: FingerChoice::Four,
            launchpad: true,
            show_desktop: true,
        }
    }
}

// ───────────────────────────── §5 dragging ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DragStyle {
    Off,
    #[default]
    ThreeFinger,
    DoubleTap,
    DoubleTapLock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Dragging {
    pub style: DragStyle,
    /// Logical button. On disk it is written `"primary" | "secondary" | "middle"` (`primary`
    /// respects swapped buttons; see [`crate::disk`]); in JSON (IPC) it keeps the
    /// [`MouseButton`] spelling. Only Left, Right and Middle are valid: `normalize` maps others
    /// to Left.
    pub button: MouseButton,
    pub release_delay_ms: u32,
    pub cursor_speed: f32,
    pub cursor_acceleration: f32,
    pub start_distance_mm: f32,
    pub continue_with_two_fingers: bool,
    /// 0 = off.
    pub max_jump_mm: f32,
    pub smoothing_frames: u8,
}

impl Default for Dragging {
    fn default() -> Self {
        Dragging {
            style: DragStyle::ThreeFinger,
            button: MouseButton::Left,
            release_delay_ms: 500,
            cursor_speed: 0.5,
            cursor_acceleration: 0.5,
            start_distance_mm: 2.0,
            continue_with_two_fingers: true,
            max_jump_mm: 0.0,
            smoothing_frames: 1,
        }
    }
}

// ───────────────────────────── §6 bindings ─────────────────────────────

/// One `Action` per discrete gesture id. Field names are the gesture ids used by
/// `mp-engine::GestureId::binding_key()`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Bindings {
    pub look_up: Action,
    pub smart_zoom: Action,
    pub rotate_cw: Action,
    pub rotate_ccw: Action,
    pub swipe_pages_left: Action,
    pub swipe_pages_right: Action,
    pub desktops_left: Action,
    pub desktops_right: Action,
    pub notification_center: Action,
    pub mission_control: Action,
    pub app_expose: Action,
    pub launchpad: Action,
    pub show_desktop: Action,
    pub tap_three: Action,
    pub tap_four: Action,
    pub click_three: Action,
    pub swipe_up_three: Action,
    pub swipe_down_three: Action,
    pub swipe_left_three: Action,
    pub swipe_right_three: Action,
    pub swipe_up_four: Action,
    pub swipe_down_four: Action,
    pub swipe_left_four: Action,
    pub swipe_right_four: Action,
}

impl Default for Bindings {
    fn default() -> Self {
        use SystemAction as S;
        Bindings {
            look_up: Action::system(S::LookUp),
            smart_zoom: Action::system(S::ZoomReset),
            rotate_cw: Action::None,
            rotate_ccw: Action::None,
            // Two-finger swipe right = go back (content follows fingers, macOS semantics).
            swipe_pages_left: Action::system(S::BrowserForward),
            swipe_pages_right: Action::system(S::BrowserBack),
            desktops_left: Action::system(S::NextDesktop),
            desktops_right: Action::system(S::PrevDesktop),
            notification_center: Action::system(S::NotificationCenter),
            mission_control: Action::system(S::TaskView),
            app_expose: Action::system(S::ShowAppWindows),
            launchpad: Action::system(S::StartMenu),
            show_desktop: Action::system(S::ShowDesktop),
            tap_three: Action::None,
            tap_four: Action::None,
            click_three: Action::Mouse {
                button: MouseButton::Middle,
                kind: MouseClickKind::Click,
            },
            swipe_up_three: Action::None,
            swipe_down_three: Action::None,
            swipe_left_three: Action::None,
            swipe_right_three: Action::None,
            swipe_up_four: Action::None,
            swipe_down_four: Action::None,
            swipe_left_four: Action::None,
            swipe_right_four: Action::None,
        }
    }
}

/// Field names of [`Bindings`], which are the keys of `app_rules[].bindings`. Keep in sync with
/// the struct; `validate::tests::binding_keys_match_the_bindings_struct` checks it.
pub const BINDING_KEYS: &[&str] = &[
    "look_up",
    "smart_zoom",
    "rotate_cw",
    "rotate_ccw",
    "swipe_pages_left",
    "swipe_pages_right",
    "desktops_left",
    "desktops_right",
    "notification_center",
    "mission_control",
    "app_expose",
    "launchpad",
    "show_desktop",
    "tap_three",
    "tap_four",
    "click_three",
    "swipe_up_three",
    "swipe_down_three",
    "swipe_left_three",
    "swipe_right_three",
    "swipe_up_four",
    "swipe_down_four",
    "swipe_left_four",
    "swipe_right_four",
];

// ───────────────────────────── §7 devices & apps ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceOverrides {
    pub name: Option<String>,
    pub enabled: bool,
    pub tracking_speed: Option<f32>,
    pub dragging_cursor_speed: Option<f32>,
}

impl Default for DeviceOverrides {
    fn default() -> Self {
        DeviceOverrides {
            name: None,
            enabled: true,
            tracking_speed: None,
            dragging_cursor_speed: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct AppRule {
    /// Executable file name, case-insensitive, e.g. `"photoshop.exe"`.
    pub process: String,
    pub disable_all: bool,
    /// Binding key (field name of `Bindings`) → override.
    pub bindings: BTreeMap<String, Action>,
}

/// The app rule that governs `process`, or `None` when global bindings apply. First match wins
/// and names compare ASCII case-insensitively. The action mapper and the system plan both use
/// this, so they agree on which rule an app gets.
pub fn matching_rule<'a>(rules: &'a [AppRule], process: &str) -> Option<&'a AppRule> {
    rules
        .iter()
        .find(|r| r.process.eq_ignore_ascii_case(process))
}

/// The rules some process can actually match: a rule preceded by an earlier rule for the same
/// process (ASCII case-insensitive, as in [`matching_rule`]) never matches, so it is skipped.
pub fn reachable_app_rules(rules: &[AppRule]) -> impl Iterator<Item = &AppRule> {
    rules.iter().enumerate().filter_map(move |(i, rule)| {
        let shadowed = rules[..i]
            .iter()
            .any(|earlier| earlier.process.eq_ignore_ascii_case(&rule.process));
        (!shadowed).then_some(rule)
    })
}

// ───────────────────────────── §8 advanced ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PalmRejection {
    Off,
    #[default]
    Normal,
    Strict,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Advanced {
    pub tap_max_duration_ms: u32,
    pub tap_max_travel_mm: f32,
    pub double_tap_window_ms: u32,
    pub finger_settle_ms: u32,
    pub swipe_min_distance_mm: f32,
    pub swipe_direction_ratio: f32,
    pub edge_zone_mm: f32,
    pub pinch_min_scale: f32,
    pub rotate_min_deg: f32,
    pub palm_rejection: PalmRejection,
    pub thumb_zone_mm: f32,
    pub gesture_cooldown_ms: u32,
}

impl Default for Advanced {
    fn default() -> Self {
        Advanced {
            tap_max_duration_ms: 180,
            tap_max_travel_mm: 1.5,
            double_tap_window_ms: 300,
            finger_settle_ms: 40,
            swipe_min_distance_mm: 12.0,
            swipe_direction_ratio: 1.6,
            edge_zone_mm: 6.0,
            pinch_min_scale: 0.12,
            rotate_min_deg: 20.0,
            palm_rejection: PalmRejection::Normal,
            thumb_zone_mm: 15.0,
            gesture_cooldown_ms: 350,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(process: &str, disable_all: bool) -> AppRule {
        AppRule {
            process: process.into(),
            disable_all,
            ..AppRule::default()
        }
    }

    /// A rule is reachable exactly when `matching_rule` returns it for its own name. The list
    /// has duplicate and mixed-case names, so a lookup that picks the last match, ignores case,
    /// or a reachability filter that disagrees with the lookup all fail here.
    #[test]
    fn reachable_rules_are_exactly_the_ones_matching_rule_returns() {
        let rules = vec![
            rule("a.exe", true),
            rule("A.EXE", false),
            rule("b.exe", false),
            rule("B.exe", true),
            rule("a.exe", false),
            rule("c.exe", false),
        ];
        let reachable: Vec<&AppRule> = reachable_app_rules(&rules).collect();
        assert_eq!(
            reachable.len(),
            3,
            "a.exe, b.exe and c.exe are each reached once"
        );
        for rule in &rules {
            let hit = matching_rule(&rules, &rule.process)
                .expect("every rule's own name matches some rule");
            let is_reachable = reachable.iter().any(|r| std::ptr::eq(*r, rule));
            assert_eq!(
                std::ptr::eq(hit, rule),
                is_reachable,
                "{:?} (disable_all = {})",
                rule.process,
                rule.disable_all
            );
        }
    }
}
