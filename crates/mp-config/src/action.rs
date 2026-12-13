//! What a discrete gesture does. docs/SETTINGS_SPEC.md §6.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Action {
    #[default]
    None,
    System {
        name: SystemAction,
    },
    Mouse {
        button: MouseButton,
        kind: MouseClickKind,
    },
    Keys {
        chord: KeyChord,
    },
    Launch {
        path: String,
        #[serde(default)]
        args: Vec<String>,
    },
}

impl Action {
    pub const fn system(name: SystemAction) -> Self {
        Action::System { name }
    }
}

/// Predefined actions. `SystemAction::chord` gives the Windows shortcut for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    TaskView,
    ShowDesktop,
    StartMenu,
    NotificationCenter,
    QuickSettings,
    NextDesktop,
    PrevDesktop,
    BrowserBack,
    BrowserForward,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    AppSwitcher,
    Search,
    SnapLeft,
    SnapRight,
    Maximize,
    Minimize,
    CloseWindow,
    Copy,
    Paste,
    Undo,
    LookUp,
    MediaPlayPause,
    MediaNext,
    MediaPrev,
    VolumeUp,
    VolumeDown,
    Mute,
    ShowAppWindows,
    MagnifierToggle,
}

impl SystemAction {
    pub const ALL: &'static [SystemAction] = &[
        Self::TaskView,
        Self::ShowDesktop,
        Self::StartMenu,
        Self::NotificationCenter,
        Self::QuickSettings,
        Self::NextDesktop,
        Self::PrevDesktop,
        Self::BrowserBack,
        Self::BrowserForward,
        Self::ZoomIn,
        Self::ZoomOut,
        Self::ZoomReset,
        Self::AppSwitcher,
        Self::Search,
        Self::SnapLeft,
        Self::SnapRight,
        Self::Maximize,
        Self::Minimize,
        Self::CloseWindow,
        Self::Copy,
        Self::Paste,
        Self::Undo,
        Self::LookUp,
        Self::MediaPlayPause,
        Self::MediaNext,
        Self::MediaPrev,
        Self::VolumeUp,
        Self::VolumeDown,
        Self::Mute,
        Self::ShowAppWindows,
        Self::MagnifierToggle,
    ];

    /// The Windows shortcut implementing this action, or `None` when Windows has no
    /// equivalent yet (ROADMAP.md "Open questions"). Shown in the UI as "Task View (Win+Tab)".
    pub fn chord(self) -> Option<&'static str> {
        use SystemAction::*;
        Some(match self {
            TaskView => "Win+Tab",
            ShowDesktop => "Win+D",
            StartMenu => "Win",
            NotificationCenter => "Win+N",
            QuickSettings => "Win+A",
            NextDesktop => "Ctrl+Win+Right",
            PrevDesktop => "Ctrl+Win+Left",
            BrowserBack => "BrowserBack",
            BrowserForward => "BrowserForward",
            ZoomIn => "Ctrl+Plus",
            ZoomOut => "Ctrl+Minus",
            ZoomReset => "Ctrl+0",
            AppSwitcher => "Ctrl+Alt+Tab",
            Search => "Win+S",
            SnapLeft => "Win+Left",
            SnapRight => "Win+Right",
            Maximize => "Win+Up",
            Minimize => "Win+Down",
            CloseWindow => "Alt+F4",
            Copy => "Ctrl+C",
            Paste => "Ctrl+V",
            Undo => "Ctrl+Z",
            MediaPlayPause => "MediaPlayPause",
            MediaNext => "MediaNext",
            MediaPrev => "MediaPrev",
            VolumeUp => "VolumeUp",
            VolumeDown => "VolumeDown",
            Mute => "VolumeMute",
            // Windows has no per-app window overview; Task View is the closest.
            ShowAppWindows => "Win+Tab",
            MagnifierToggle => "Win+Plus",
            LookUp => return None,
        })
    }

    /// Actions that change focus/desktop. The Try-it sandbox only logs these (UI_DESIGN.md §5).
    pub fn is_system_level(self) -> bool {
        matches!(
            self,
            Self::TaskView
                | Self::ShowDesktop
                | Self::StartMenu
                | Self::NotificationCenter
                | Self::QuickSettings
                | Self::NextDesktop
                | Self::PrevDesktop
                | Self::AppSwitcher
                | Self::Search
                | Self::ShowAppWindows
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseButton {
    Left,
    Right,
    Middle,
    X1,
    X2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MouseClickKind {
    Click,
    DoubleClick,
}

/// Human-readable chord such as `"Ctrl+Win+Left"`. Parsed into virtual keys by
/// [`crate::chord::parse_chord`]; stored as text so settings stay editable by hand.
/// `validate::normalize` resets a chord that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeyChord(pub String);

impl KeyChord {
    pub fn new(s: &str) -> Self {
        KeyChord(s.to_string())
    }

    /// The key strokes this chord sends ([`crate::chord::parse_chord`]).
    pub fn parse(&self) -> Result<Vec<mp_core::KeyStroke>, crate::chord::ChordError> {
        crate::chord::parse_chord(&self.0)
    }
}
