//! Messages between the settings window (client) and the agent (server); both are `macpadify.exe`.
//! ARCHITECTURE.md §2, UI_DESIGN.md §7. Bump `PROTOCOL_VERSION` on any breaking change.

use mp_config::{Settings, Warning};
use mp_core::{DeviceInfo, Frame};
use serde::{Deserialize, Serialize};

pub const PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToAgent {
    Hello {
        protocol: u32,
    },
    /// Replace settings. Agent validates, persists, applies, replies `SettingsApplied`.
    SetSettings {
        settings: Box<Settings>,
    },
    /// Live contacts for the visualizer (UI_DESIGN.md §4 `TouchpadLive`).
    SubscribeFrames {
        enabled: bool,
    },
    /// Recognized gestures + resulting actions for the gesture log.
    SubscribeGestures {
        enabled: bool,
    },
    /// Try-it sandbox: system-level actions are logged, not executed.
    SetSandbox {
        enabled: bool,
        perform_system_actions: bool,
    },
    SetPaused {
        paused: bool,
    },
    /// One UAC prompt; agent relaunches through the elevated task (WINDOWS_INTEGRATION.md §6).
    SetWorkWithAdminApps {
        enabled: bool,
    },
    /// Record raw reports to a `.mprec` file until stopped; agent replies with the path.
    Record {
        enabled: bool,
        note: String,
    },
    OpenLogsFolder,
    /// Sent by a second `macpadify.exe` launch: focus the open settings window or start one.
    OpenSettings,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// `Frame` is streamed per frame to the settings preview; boxing it would heap-allocate on that path (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
pub enum AgentToUi {
    /// Reply to `Hello`; full state snapshot.
    Welcome {
        protocol: u32,
        state: Box<AgentState>,
    },
    /// Settings after validation + the warnings to render under rows.
    SettingsApplied {
        settings: Box<Settings>,
        warnings: Vec<Warning>,
    },
    Status {
        status: AgentStatus,
    },
    Devices {
        devices: Vec<DeviceInfo>,
    },
    Frame {
        frame: Frame,
    },
    Gesture {
        entry: GestureLogEntry,
    },
    RecordingSaved {
        path: String,
    },
    Error {
        message_id: String,
        detail: String,
    },
    /// Bring the window to the front (another launch asked for settings).
    Activate,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    pub settings: Settings,
    pub warnings: Vec<Warning>,
    pub devices: Vec<DeviceInfo>,
    pub status: AgentStatus,
    /// Capabilities read from `SystemTouchpad` (drives `CAP` rows).
    pub capabilities: Capabilities,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentStatus {
    pub paused: bool,
    pub touchpad_present: bool,
    pub elevated: bool,
    /// Suppressor hook installed (needed by macpadify pointer/scroll engines).
    pub hook_active: bool,
    pub version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Capabilities {
    pub haptics: bool,
    pub click_force: bool,
    /// SPI_SETTOUCHPADPARAMETERS available (else registry-only, may need sign-out).
    pub live_system_settings: bool,
}

/// One row in the gesture log. Text is pre-rendered by the agent from the mapper result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureLogEntry {
    pub t_ms: u64,
    /// e.g. `"Swipe 4 ↑ (Discrete)"`.
    pub gesture: String,
    /// Binding key, e.g. `"mission_control"`.
    pub binding: Option<String>,
    /// e.g. `"Task View (Win+Tab)"`.
    pub action: Option<String>,
    pub skipped_in_sandbox: bool,
}
