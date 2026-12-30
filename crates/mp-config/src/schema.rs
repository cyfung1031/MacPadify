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
/// Every user setting (docs/SETTINGS_SPEC.md). Saved as `settings.toml`.
pub struct Settings {
    /// Schema version this build writes ([`CURRENT_VERSION`]).
    pub version: u32,
    /// General behaviour (§1).
    pub general: General,
    /// Point & Click (§2).
    pub point_click: PointClick,
    /// Scroll & Zoom (§3).
    pub scroll_zoom: ScrollZoom,
    /// More Gestures (§4).
    pub gestures: Gestures,
    /// Dragging (§5).
    pub dragging: Dragging,
    /// Gesture → action bindings (§6).
    pub bindings: Bindings,
    /// Per-device overrides, by device key (§7).
    pub devices: BTreeMap<DeviceKey, DeviceOverrides>,
    /// Per-app rules; the first match wins (§7).
    pub app_rules: Vec<AppRule>,
    /// Fine tuning (§8).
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

impl Settings {
    /// The settings MacPadify goes by: these, with every group of features that is off reduced to
    /// nothing. What acts on settings goes by this; the file and the window keep the user's choices
    /// for when the group is on again (SETTINGS_SPEC.md §1.1). Idempotent.
    pub fn in_effect(&self) -> Settings {
        let mut s = self.clone();
        if !s.point_click.enabled {
            let p = &mut s.point_click;
            p.pointer_engine = Engine::Windows;
            p.look_up = LookUp::Off;
            p.secondary_click = SecondaryClick::Off;
            // Windows clicks at the first of two taps then, so each smart zoom would open a menu.
            s.scroll_zoom.smart_zoom = false;
        }
        if !s.scroll_zoom.enabled {
            let z = &mut s.scroll_zoom;
            z.scroll_engine = Engine::Windows;
            z.pinch_engine = Engine::Windows;
            z.zoom_in_out = false;
            z.smart_zoom = false;
            z.rotate = false;
        }
        if !s.gestures.enabled {
            s.gestures = Gestures {
                enabled: false,
                swipe_between_pages: PageSwipe::Off,
                swipe_between_desktops: FingerChoice::Off,
                notification_center: false,
                mission_control: FingerChoice::Off,
                app_expose: FingerChoice::Off,
                launchpad: false,
                show_desktop: false,
            };
            let b = &mut s.bindings;
            for action in [
                &mut b.tap_three,
                &mut b.tap_four,
                &mut b.click_three,
                &mut b.swipe_up_three,
                &mut b.swipe_down_three,
                &mut b.swipe_left_three,
                &mut b.swipe_right_three,
                &mut b.swipe_up_four,
                &mut b.swipe_down_four,
                &mut b.swipe_left_four,
                &mut b.swipe_right_four,
            ] {
                *action = Action::None;
            }
            for rule in &mut s.app_rules {
                rule.bindings.retain(|key, _| !is_more_gesture(key));
            }
        }
        if !s.dragging.enabled {
            s.dragging.style = DragStyle::Off;
        }
        s
    }

    /// Whether some group of features is left to Windows.
    pub fn leaves_features_to_windows(&self) -> bool {
        !(self.point_click.enabled
            && self.scroll_zoom.enabled
            && self.gestures.enabled
            && self.dragging.enabled)
    }
}

/// A ready-made choice of groups (SETTINGS_SPEC.md §1.2). Not stored: the switches of the groups are
/// the setting, and a preset is a name for how they stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    /// The three-finger drag and nothing else.
    DragOnly,
    /// Everything but More Gestures.
    Essentials,
    /// Everything.
    Full,
}

impl Preset {
    const ALL: [Preset; 3] = [Preset::DragOnly, Preset::Essentials, Preset::Full];

    /// Sets the switches of the groups. The user's choices in them stay, except a dragging style
    /// that would make the name of the preset untrue.
    pub fn apply(self, s: &mut Settings) {
        s.point_click.enabled = self != Preset::DragOnly;
        s.scroll_zoom.enabled = self != Preset::DragOnly;
        s.gestures.enabled = self == Preset::Full;
        s.dragging.enabled = true;
        if self == Preset::DragOnly || s.dragging.style == DragStyle::Off {
            s.dragging.style = DragStyle::ThreeFinger;
        }
    }

    /// The answer to the first start: `apply`, and the feel of pointer and scrolling. Pinch zoom stays
    /// Windows', which is the smoother one. With the drag alone the feel waits for its groups.
    pub fn choose(self, mac_feel: bool, s: &mut Settings) {
        self.apply(s);
        let engine = if mac_feel {
            Engine::Macpadify
        } else {
            Engine::Windows
        };
        s.point_click.pointer_engine = engine;
        s.scroll_zoom.scroll_engine = engine;
    }

    /// The preset that `s` stands at. `None`: the user made a choice of their own.
    pub fn of(s: &Settings) -> Option<Preset> {
        Preset::ALL.into_iter().find(|preset| {
            let mut applied = s.clone();
            preset.apply(&mut applied);
            applied == *s
        })
    }
}

/// Whether the binding `key` belongs to More Gestures. The others belong to the group that has the
/// option for their gesture: Look up to Point & Click, smart zoom and rotate to Scroll & Zoom.
pub fn is_more_gesture(key: &str) -> bool {
    !matches!(key, "look_up" | "smart_zoom" | "rotate_cw" | "rotate_ccw")
}

// ───────────────────────────── §1 general ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// General behaviour (SETTINGS_SPEC.md §1).
pub struct General {
    /// Master switch. Off leaves the engine idle and restores Windows' settings.
    pub enabled: bool,
    /// Start MacPadify at sign-in.
    pub launch_at_login: bool,
    /// Use an elevated scheduled task so gestures also work in elevated apps.
    pub work_with_admin_apps: bool,
    /// Show the notification-area icon. When hidden, starting the exe again opens settings.
    pub show_tray_icon: bool,
    /// `"system"` or a BCP-47 tag.
    pub language: String,
    /// Let MacPadify switch off Windows gestures that conflict with its own.
    pub manage_windows_gestures: bool,
    /// Put back the original Windows gesture settings on quit or disable.
    pub restore_windows_gestures_on_exit: bool,
    /// `None` is written to disk as `"none"` (TOML has no null, so an absent key would revert
    /// to the default); see [`crate::disk`]. In JSON (IPC) it is `null`.
    pub pause_hotkey: Option<KeyChord>,
    /// Log file verbosity.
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
/// Log verbosity.
pub enum LogLevel {
    /// No logging.
    Off,
    /// Errors only.
    Error,
    /// Errors and warnings.
    Warn,
    #[default]
    /// Normal operation (default).
    Info,
    /// Diagnostics.
    Debug,
    /// Everything, including per-frame detail (compiled out of release builds).
    Trace,
}

// ───────────────────────────── §2 point & click ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Point & Click (SETTINGS_SPEC.md §2).
pub struct PointClick {
    /// This group of features is MacPadify's. Off: Windows does it, with the user's own settings
    /// ([`Settings::in_effect`]).
    pub enabled: bool,
    /// 0.0‥1.0
    pub tracking_speed: f32,
    /// Who moves the pointer: Windows, or MacPadify's macOS-like curve.
    pub pointer_engine: Engine,
    /// 0.0‥1.0, only used when `pointer_engine = macpadify`.
    pub acceleration: f32,
    /// Click pressure, on pads that report force.
    pub click_pressure: ClickPressure,
    /// Force click and haptic feedback, on pads that have them.
    pub force_click_haptics: bool,
    /// 0.0‥1.0
    pub haptic_intensity: f32,
    /// How Look up is triggered.
    pub look_up: LookUp,
    /// How a secondary (right) click is made.
    pub secondary_click: SecondaryClick,
    /// Tap to click.
    pub tap_to_click: bool,
    /// Ignore the touchpad while a mouse is connected.
    pub ignore_when_mouse_present: bool,
}

impl Default for PointClick {
    fn default() -> Self {
        PointClick {
            enabled: true,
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
    /// Windows' own precision touchpad handling.
    Windows,
    /// MacPadify's engine.
    Macpadify,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Click pressure needed on force-sensing pads.
pub enum ClickPressure {
    /// A light press clicks.
    Light,
    #[default]
    /// The default pressure.
    Medium,
    /// A firm press is needed.
    Firm,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// How Look up is triggered.
pub enum LookUp {
    /// Not at all.
    Off,
    #[default]
    /// Three-finger tap (default).
    ThreeFingerTap,
    /// Force click, on pads that report pressure.
    ForceClick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// How a secondary click is made.
pub enum SecondaryClick {
    /// Not at all.
    Off,
    #[default]
    /// Two-finger click or tap (default; Windows handles it).
    TwoFinger,
    /// Click the bottom-right corner (Windows handles it).
    BottomRight,
    /// Click the bottom-left corner (MacPadify handles it).
    BottomLeft,
}

// ───────────────────────────── §3 scroll & zoom ─────────────────────────────

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Scroll & Zoom (SETTINGS_SPEC.md §3).
pub struct ScrollZoom {
    /// This group of features is MacPadify's. Off: Windows does it, with the user's own settings
    /// ([`Settings::in_effect`]).
    pub enabled: bool,
    /// Content follows the fingers (macOS natural scrolling).
    pub natural_scrolling: bool,
    /// Who scrolls: Windows, or MacPadify's pan with macOS inertia.
    pub scroll_engine: Engine,
    /// 0.0‥1.0, macpadify engine only.
    pub scroll_speed: f32,
    /// Scroll inertia after the fingers lift (MacPadify scroll engine only).
    pub momentum: Momentum,
    /// Pinch to zoom.
    pub zoom_in_out: bool,
    /// Who zooms: Windows, or MacPadify in steps of the wheel with Ctrl.
    pub pinch_engine: Engine,
    /// Smart zoom: double-tap with two fingers.
    pub smart_zoom: bool,
    /// Rotate with two fingers.
    pub rotate: bool,
}

impl Default for ScrollZoom {
    fn default() -> Self {
        ScrollZoom {
            enabled: true,
            natural_scrolling: true,
            scroll_engine: Engine::Windows,
            scroll_speed: 0.5,
            momentum: Momentum::Natural,
            zoom_in_out: true,
            pinch_engine: Engine::Windows,
            smart_zoom: true,
            rotate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// How long scrolling coasts after the fingers lift.
pub enum Momentum {
    /// No inertia.
    Off,
    /// A short coast.
    Short,
    #[default]
    /// macOS-like (default).
    Natural,
    /// A long coast.
    Long,
}

// ───────────────────────────── §4 more gestures ─────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Which finger count a swipe gesture uses.
pub enum FingerChoice {
    /// The gesture is off.
    Off,
    /// Three fingers (forced to four while three-finger drag is on).
    Three,
    /// Four fingers.
    Four,
}

impl FingerChoice {
    /// The finger count, or `None` when off.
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
/// How to swipe between pages (browser back and forward).
pub enum PageSwipe {
    /// Off.
    Off,
    /// Two-finger horizontal scroll (default).
    TwoFingerScroll,
    /// Three-finger swipe.
    Three,
    /// Two-finger scroll or three-finger swipe.
    TwoOrThree,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// More Gestures (SETTINGS_SPEC.md §4).
pub struct Gestures {
    /// This group of features is MacPadify's. Off: Windows does it, with the user's own settings
    /// ([`Settings::in_effect`]).
    pub enabled: bool,
    /// Swipe between pages.
    pub swipe_between_pages: PageSwipe,
    /// Swipe between desktops (macOS: full-screen apps).
    pub swipe_between_desktops: FingerChoice,
    /// Two-finger swipe in from the right edge opens the notification centre.
    pub notification_center: bool,
    /// Swipe up for Task View (macOS: Mission Control).
    pub mission_control: FingerChoice,
    /// Swipe down for the app's windows (macOS: App Exposé).
    pub app_expose: FingerChoice,
    /// Pinch the thumb and three fingers for Start (macOS: Launchpad).
    pub launchpad: bool,
    /// Spread the thumb and three fingers to show the desktop.
    pub show_desktop: bool,
}

impl Default for Gestures {
    /// Four-finger defaults because three-finger drag is on by default (SETTINGS_SPEC.md §4 ¹).
    fn default() -> Self {
        Gestures {
            enabled: true,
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
/// How dragging works (macOS: Dragging style).
pub enum DragStyle {
    /// No drag gesture.
    Off,
    #[default]
    /// Three-finger drag (default).
    ThreeFinger,
    /// Double-tap and drag, without drag lock.
    DoubleTap,
    /// Double-tap and drag, with drag lock.
    DoubleTapLock,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Dragging (SETTINGS_SPEC.md §5).
pub struct Dragging {
    /// This group of features is MacPadify's. Off: Windows does it, with the user's own settings
    /// ([`Settings::in_effect`]).
    pub enabled: bool,
    /// Dragging style.
    pub style: DragStyle,
    /// Logical button. On disk it is written `"primary" | "secondary" | "middle"` (`primary`
    /// respects swapped buttons; see [`crate::disk`]); in JSON (IPC) it keeps the
    /// [`MouseButton`] spelling. Only Left, Right and Middle are valid: `normalize` maps others
    /// to Left.
    pub button: MouseButton,
    /// How long the button stays down after the fingers lift, so they can be re-placed. 0 drops
    /// at once.
    pub release_delay_ms: u32,
    /// Drag motion gain, 0‥1.
    pub cursor_speed: f32,
    /// Drag acceleration, 0‥1 (0 is linear).
    pub cursor_acceleration: f32,
    /// Finger travel before the drag button goes down, mm.
    pub start_distance_mm: f32,
    /// Keep dragging when one of the three fingers lifts.
    pub continue_with_two_fingers: bool,
    /// Keep the button held while at least one finger stays down: it holds the item while the
    /// others reposition, or finishes the drag alone. With the Windows pointer engine, Windows moves the pointer for that finger.
    pub continue_with_one_finger: bool,
    /// Three-finger motion moves the pointer without pressing a button.
    pub move_cursor_only: bool,
    /// 0 = off.
    pub max_jump_mm: f32,
    /// Frames averaged to smooth drag motion (1 = none).
    pub smoothing_frames: u8,
}

impl Default for Dragging {
    fn default() -> Self {
        Dragging {
            enabled: true,
            style: DragStyle::ThreeFinger,
            button: MouseButton::Left,
            release_delay_ms: 500,
            cursor_speed: 0.5,
            cursor_acceleration: 0.5,
            start_distance_mm: 2.0,
            continue_with_two_fingers: true,
            continue_with_one_finger: true,
            move_cursor_only: false,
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
    /// Look up.
    pub look_up: Action,
    /// Smart zoom (two-finger double tap).
    pub smart_zoom: Action,
    /// Rotate clockwise.
    pub rotate_cw: Action,
    /// Rotate counter-clockwise.
    pub rotate_ccw: Action,
    /// Swipe to the previous page.
    pub swipe_pages_left: Action,
    /// Swipe to the next page.
    pub swipe_pages_right: Action,
    /// Swipe to the desktop on the left.
    pub desktops_left: Action,
    /// Swipe to the desktop on the right.
    pub desktops_right: Action,
    /// Two-finger swipe in from the right edge.
    pub notification_center: Action,
    /// Swipe up (Task View).
    pub mission_control: Action,
    /// Swipe down (app windows).
    pub app_expose: Action,
    /// Thumb and three fingers pinch.
    pub launchpad: Action,
    /// Thumb and three fingers spread.
    pub show_desktop: Action,
    /// Three-finger tap, when Look up does not use it.
    pub tap_three: Action,
    /// Four-finger tap.
    pub tap_four: Action,
    /// Physical click with three fingers (middle click by default).
    pub click_three: Action,
    /// Three-finger swipe up, when no named gesture uses it.
    pub swipe_up_three: Action,
    /// Three-finger swipe down, when no named gesture uses it.
    pub swipe_down_three: Action,
    /// Three-finger swipe left, when no named gesture uses it.
    pub swipe_left_three: Action,
    /// Three-finger swipe right, when no named gesture uses it.
    pub swipe_right_three: Action,
    /// Four-finger swipe up, when no named gesture uses it.
    pub swipe_up_four: Action,
    /// Four-finger swipe down, when no named gesture uses it.
    pub swipe_down_four: Action,
    /// Four-finger swipe left, when no named gesture uses it.
    pub swipe_left_four: Action,
    /// Four-finger swipe right, when no named gesture uses it.
    pub swipe_right_four: Action,
}

impl Default for Bindings {
    fn default() -> Self {
        use SystemAction as S;
        Bindings {
            look_up: Action::system(S::LookUp),
            smart_zoom: Action::system(S::SmartZoom),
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
/// Settings for one touchpad (SETTINGS_SPEC.md §7).
pub struct DeviceOverrides {
    /// User label shown instead of the device name.
    pub name: Option<String>,
    /// Gestures from this touchpad are processed.
    pub enabled: bool,
    /// Overrides `point_click.tracking_speed` for this touchpad.
    pub tracking_speed: Option<f32>,
    /// Overrides `dragging.cursor_speed` for this touchpad.
    pub dragging_cursor_speed: Option<f32>,
    /// Overrides `dragging.cursor_acceleration` for this touchpad.
    pub dragging_cursor_acceleration: Option<f32>,
    /// The three-finger drag runs on this touchpad (when `dragging.style` is `three_finger`).
    /// Off: three fingers on this touchpad swipe instead, like with the drag style `off`.
    pub three_finger_drag: bool,
}

impl Default for DeviceOverrides {
    fn default() -> Self {
        DeviceOverrides {
            name: None,
            enabled: true,
            tracking_speed: None,
            dragging_cursor_speed: None,
            dragging_cursor_acceleration: None,
            three_finger_drag: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
/// Overrides for one app (SETTINGS_SPEC.md §7).
pub struct AppRule {
    /// Executable file name, case-insensitive, e.g. `"photoshop.exe"`.
    pub process: String,
    /// Every gesture does nothing in this app. A drag in progress still releases its button.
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
/// How aggressively palms are ignored.
pub enum PalmRejection {
    /// Every contact counts.
    Off,
    #[default]
    /// Ignore contacts the pad marks as palms, or that are oversized (default).
    Normal,
    /// Normal, plus rejection near the edges while typing (planned; today the same as normal).
    Strict,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
/// Fine tuning (SETTINGS_SPEC.md §8). Every value is clamped to its range on load and edit.
pub struct Advanced {
    /// Longest contact that is still a tap, ms (50‥500).
    pub tap_max_duration_ms: u32,
    /// Most a finger may move during a tap, mm (0.2‥5).
    pub tap_max_travel_mm: f32,
    /// Window for the second tap of a double tap, ms (100‥800).
    pub double_tap_window_ms: u32,
    /// Quarantine before a newly placed finger affects motion, ms (20‥200).
    pub finger_settle_ms: u32,
    /// Travel that triggers a swipe, mm (3‥50).
    pub swipe_min_distance_mm: f32,
    /// How much the main axis must dominate for a swipe to have a direction (1‥5).
    pub swipe_direction_ratio: f32,
    /// Width of the right-edge band for the notification-centre swipe, mm (1‥20).
    pub edge_zone_mm: f32,
    /// Relative scale change that commits a pinch (0.02‥1).
    pub pinch_min_scale: f32,
    /// Angle that commits a rotate, degrees (5‥90).
    pub rotate_min_deg: f32,
    /// Palm rejection.
    pub palm_rejection: PalmRejection,
    /// Bottom band where the lowest contact may be a thumb, mm (0‥40).
    pub thumb_zone_mm: f32,
    /// After a discrete gesture, how long swipes of the same finger count are ignored, ms (0‥2000).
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

    #[test]
    fn a_preset_is_recognized_until_a_group_is_switched() {
        for preset in Preset::ALL {
            // From every choice of groups and every dragging style.
            for bits in 0..16 {
                for style in [
                    DragStyle::Off,
                    DragStyle::ThreeFinger,
                    DragStyle::DoubleTap,
                    DragStyle::DoubleTapLock,
                ] {
                    let mut s = Settings::default();
                    s.point_click.enabled = bits & 1 != 0;
                    s.scroll_zoom.enabled = bits & 2 != 0;
                    s.gestures.enabled = bits & 4 != 0;
                    s.dragging.enabled = bits & 8 != 0;
                    s.dragging.style = style;
                    s.scroll_zoom.rotate = false;
                    preset.apply(&mut s);
                    assert_eq!(Preset::of(&s), Some(preset));
                    assert!(!s.scroll_zoom.rotate, "choices in a group stay");
                    assert_ne!(s.dragging.style, DragStyle::Off);
                    if preset == Preset::DragOnly {
                        assert_eq!(s.dragging.style, DragStyle::ThreeFinger);
                    }
                }
            }
        }
        let mut s = Settings::default();
        assert_eq!(Preset::of(&s), Some(Preset::Full));
        s.scroll_zoom.enabled = false;
        assert_eq!(Preset::of(&s), None);
        Preset::DragOnly.apply(&mut s);
        s.dragging.style = DragStyle::DoubleTap;
        assert_eq!(Preset::of(&s), None, "not a three-finger drag");
    }
}
