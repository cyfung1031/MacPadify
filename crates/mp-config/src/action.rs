//! What a discrete gesture does. docs/SETTINGS_SPEC.md §6.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
/// What a binding does.
pub enum Action {
    #[default]
    /// Nothing.
    None,
    /// A named system action, sent as its Windows shortcut.
    System {
        /// Which action.
        name: SystemAction,
    },
    /// A mouse click.
    Mouse {
        /// Which button.
        button: MouseButton,
        /// Single or double click.
        kind: MouseClickKind,
    },
    /// A key chord.
    Keys {
        /// The chord, for example `"Ctrl+Shift+Esc"`.
        chord: KeyChord,
    },
    /// Start a program.
    Launch {
        /// Executable path.
        path: String,
        #[serde(default)]
        /// Command-line arguments.
        args: Vec<String>,
    },
}

impl Action {
    /// `Action::System` for `name`.
    pub const fn system(name: SystemAction) -> Self {
        Action::System { name }
    }
}

/// Predefined actions. `SystemAction::chord` gives the Windows shortcut for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    /// Task View (Win+Tab).
    TaskView,
    /// Show the desktop (Win+D).
    ShowDesktop,
    /// Open Start (Win).
    StartMenu,
    /// Open the notification centre (Win+N).
    NotificationCenter,
    /// Open quick settings (Win+A).
    QuickSettings,
    /// Next virtual desktop (Ctrl+Win+Right).
    NextDesktop,
    /// Previous virtual desktop (Ctrl+Win+Left).
    PrevDesktop,
    /// Browser back.
    BrowserBack,
    /// Browser forward.
    BrowserForward,
    /// Zoom in (Ctrl+Plus).
    ZoomIn,
    /// Zoom out (Ctrl+Minus).
    ZoomOut,
    /// Reset zoom (Ctrl+0).
    ZoomReset,
    /// Sticky app switcher (Ctrl+Alt+Tab).
    AppSwitcher,
    /// Search (Win+S).
    Search,
    /// Snap the window left (Win+Left).
    SnapLeft,
    /// Snap the window right (Win+Right).
    SnapRight,
    /// Maximize the window (Win+Up).
    Maximize,
    /// Minimize or restore down (Win+Down).
    Minimize,
    /// Close the window (Alt+F4).
    CloseWindow,
    /// Copy (Ctrl+C).
    Copy,
    /// Paste (Ctrl+V).
    Paste,
    /// Undo (Ctrl+Z).
    Undo,
    /// Look up the word under the pointer. No Windows equivalent yet, so it sends nothing.
    LookUp,
    /// Media play or pause.
    MediaPlayPause,
    /// Next track.
    MediaNext,
    /// Previous track.
    MediaPrev,
    /// Volume up.
    VolumeUp,
    /// Volume down.
    VolumeDown,
    /// Mute or unmute.
    Mute,
    /// The app's windows. Windows has no per-app overview, so this opens Task View.
    ShowAppWindows,
    /// Magnifier on (Win+Plus).
    MagnifierToggle,
}

impl SystemAction {
    /// Every system action, in the order the UI lists them.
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
/// A mouse button as settings name it. Left and right are logical: swapped buttons are
/// resolved when the click is sent.
pub enum MouseButton {
    /// The primary button.
    Left,
    /// The secondary button.
    Right,
    /// The middle button.
    Middle,
    /// The first extra button (Back).
    X1,
    /// The second extra button (Forward).
    X2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Single or double click.
pub enum MouseClickKind {
    /// One click.
    Click,
    /// Two clicks in quick succession.
    DoubleClick,
}

/// Human-readable chord such as `"Ctrl+Win+Left"`. Parsed into virtual keys by
/// [`crate::chord::parse_chord`]; stored as text so settings stay editable by hand.
/// `validate::normalize` resets a chord that does not parse.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct KeyChord(pub String);

impl KeyChord {
    /// A chord from its text, unchecked (`validate::normalize` checks it).
    pub fn new(s: &str) -> Self {
        KeyChord(s.to_string())
    }

    /// The key strokes this chord sends ([`crate::chord::parse_chord`]).
    pub fn parse(&self) -> Result<Vec<mp_core::KeyStroke>, crate::chord::ChordError> {
        crate::chord::parse_chord(&self.0)
    }
}
