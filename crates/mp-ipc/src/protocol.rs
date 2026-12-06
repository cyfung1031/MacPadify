//! Messages between the settings window (client) and the agent (server); both are `macpadify.exe`.
//! ARCHITECTURE.md §2, UI_DESIGN.md §7. Bump `PROTOCOL_VERSION` on any breaking change.
//!
//! Handshake: the UI opens the connection with [`UiToAgent::Hello`]. The agent answers
//! [`AgentToUi::Welcome`] (full state) when the versions match, or [`AgentToUi::Error`] with
//! `message_id` `"err-protocol-mismatch"` when they differ. Use [`check_protocol`] to compare.
//!
//! Serialization: internally tagged JSON, `{"type": "<snake_case variant>", ...fields}`. Unknown
//! fields are ignored, so additive changes do not break older peers. An unknown `type` is a
//! decode error (see [`crate::FrameError`]).

use mp_config::{Settings, Warning};
use mp_core::{DeviceInfo, Frame};
use serde::{Deserialize, Serialize};

/// Protocol version spoken by this build. Exact match is required; there is no range negotiation.
pub const PROTOCOL_VERSION: u32 = 1;

/// Requests from the settings UI to the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToAgent {
    /// First message on every connection; carries the UI's [`PROTOCOL_VERSION`].
    Hello {
        /// The UI's protocol version.
        protocol: u32,
    },
    /// Replace settings. Agent validates, persists, applies, replies `SettingsApplied`.
    SetSettings {
        /// The complete new settings, not a patch.
        settings: Box<Settings>,
    },
    /// Live contacts for the visualizer (UI_DESIGN.md §4 `TouchpadLive`). Enables or disables
    /// `AgentToUi::Frame` messages on this connection.
    SubscribeFrames {
        /// `true` to start receiving frames, `false` to stop.
        enabled: bool,
    },
    /// Recognized gestures + resulting actions for the gesture log. Enables or disables
    /// `AgentToUi::Gesture` messages on this connection.
    SubscribeGestures {
        /// `true` to start receiving gesture entries, `false` to stop.
        enabled: bool,
    },
    /// Try-it sandbox: system-level actions are logged, not executed.
    SetSandbox {
        /// `true` to run the try-it sandbox; `false` for normal operation.
        enabled: bool,
        /// Inside the sandbox, `true` still executes system-level actions. `false` logs them only.
        perform_system_actions: bool,
    },
    /// Pause or resume gesture processing (input passes through unchanged while paused).
    SetPaused {
        /// `true` to pause, `false` to resume.
        paused: bool,
    },
    /// One UAC prompt; agent relaunches through the elevated task (WINDOWS_INTEGRATION.md §6).
    SetWorkWithAdminApps {
        /// `true` to enable the elevated logon task, `false` to remove it.
        enabled: bool,
    },
    /// Record raw reports to a `.mprec` file until stopped; agent replies with the path.
    Record {
        /// `true` to start recording, `false` to stop and save.
        enabled: bool,
        /// Free-text note stored with the recording. Empty when not set.
        note: String,
    },
    /// Open the agent's log folder in the file manager.
    OpenLogsFolder,
    /// Sent by a second `macpadify.exe` launch: focus the open settings window or start one.
    OpenSettings,
    /// Ask the agent to shut down. It restores Windows settings before exiting.
    Quit,
}

/// Messages from the agent to the settings UI.
///
/// Frame and gesture messages are only sent after the matching `UiToAgent::Subscribe*`. A client
/// that falls behind drops them; control messages are never dropped while the client is connected.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
// `Frame` is streamed per frame to the settings preview; boxing it would heap-allocate on that path (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
pub enum AgentToUi {
    /// Reply to `Hello` with a full state snapshot.
    Welcome {
        /// The agent's [`PROTOCOL_VERSION`].
        protocol: u32,
        /// Current settings, warnings, devices, status and capabilities.
        state: Box<AgentState>,
    },
    /// Settings after validation + the warnings to render under rows.
    SettingsApplied {
        /// The settings as validated and persisted, which may differ from what the UI sent.
        settings: Box<Settings>,
        /// Forced changes and conflicts to show under the affected rows.
        warnings: Vec<Warning>,
    },
    /// The agent's status changed.
    Status {
        /// The new status.
        status: AgentStatus,
    },
    /// The list of touchpad devices changed or was enumerated.
    Devices {
        /// All currently known devices.
        devices: Vec<DeviceInfo>,
    },
    /// Live contact frame. Only sent while `SubscribeFrames { enabled: true }` is active.
    Frame {
        /// The contacts at one instant.
        frame: Frame,
    },
    /// One gesture log row. Only sent while `SubscribeGestures { enabled: true }` is active.
    Gesture {
        /// The pre-rendered log row.
        entry: GestureLogEntry,
    },
    /// A recording stopped and was written to disk.
    RecordingSaved {
        /// Path of the `.mprec` file on the agent's machine.
        path: String,
    },
    /// A request failed or the agent refused it.
    Error {
        /// Fluent message id for the UI (`crates/mp-settings/i18n/*.ftl`), e.g.
        /// `"err-protocol-mismatch"`.
        message_id: String,
        /// Technical detail for logs and diagnostics. Not shown to users verbatim.
        detail: String,
    },
    /// Bring the window to the front (another launch asked for settings).
    Activate,
}

/// Full agent state, sent once in `AgentToUi::Welcome`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentState {
    /// The settings currently in effect.
    pub settings: Settings,
    /// Warnings for the current settings.
    pub warnings: Vec<Warning>,
    /// Touchpad devices known to the agent.
    pub devices: Vec<DeviceInfo>,
    /// The agent's current status.
    pub status: AgentStatus,
    /// Capabilities read from `SystemTouchpad` (drives `CAP` rows).
    pub capabilities: Capabilities,
}

/// Runtime status of the agent.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AgentStatus {
    /// Gesture processing is paused (`SetPaused`).
    pub paused: bool,
    /// A supported touchpad is connected.
    pub touchpad_present: bool,
    /// The agent runs elevated ("Work with administrator apps").
    pub elevated: bool,
    /// Suppressor hook installed (needed by macpadify pointer/scroll engines).
    pub hook_active: bool,
    /// Agent version string, e.g. `"0.1.0"`.
    pub version: String,
}

/// What the system touchpad interface supports on this machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Capabilities {
    /// Haptic feedback is available.
    pub haptics: bool,
    /// Click force (pressure) is available.
    pub click_force: bool,
    /// SPI_SETTOUCHPADPARAMETERS available (else registry-only, may need sign-out).
    pub live_system_settings: bool,
}

/// One row in the gesture log. Text is pre-rendered by the agent from the mapper result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureLogEntry {
    /// When the gesture was recognized, in milliseconds on the agent's clock.
    pub t_ms: u64,
    /// Human-readable gesture, e.g. `"Swipe 4 ↑ (Discrete)"`.
    pub gesture: String,
    /// Binding key, e.g. `"mission_control"`. `None` when no binding matched.
    pub binding: Option<String>,
    /// Human-readable action, e.g. `"Task View (Win+Tab)"`. `None` when no action resulted.
    pub action: Option<String>,
    /// The action was suppressed because the try-it sandbox is on.
    pub skipped_in_sandbox: bool,
}

/// The peer's protocol version differs from [`PROTOCOL_VERSION`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("protocol version mismatch: this build speaks {local}, peer speaks {peer}")]
pub struct ProtocolMismatch {
    /// This build's [`PROTOCOL_VERSION`].
    pub local: u32,
    /// The version the peer sent in `Hello` or `Welcome`.
    pub peer: u32,
}

/// Checks a peer's `Hello` or `Welcome` protocol number against [`PROTOCOL_VERSION`].
///
/// Returns `Ok(())` only on an exact match. On `Err` the connection should not continue, and the
/// agent should reply `AgentToUi::Error` with `"err-protocol-mismatch"`.
pub fn check_protocol(peer: u32) -> Result<(), ProtocolMismatch> {
    if peer == PROTOCOL_VERSION {
        Ok(())
    } else {
        Err(ProtocolMismatch {
            local: PROTOCOL_VERSION,
            peer,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn check_protocol_accepts_only_the_exact_version() {
        assert_eq!(check_protocol(PROTOCOL_VERSION), Ok(()));
        assert_eq!(
            check_protocol(PROTOCOL_VERSION + 1),
            Err(ProtocolMismatch {
                local: PROTOCOL_VERSION,
                peer: PROTOCOL_VERSION + 1
            })
        );
        assert!(check_protocol(PROTOCOL_VERSION.wrapping_sub(1)).is_err());
        assert!(check_protocol(u32::MAX).is_err());
    }

    #[test]
    fn hello_handshake_over_framing_accepts_match_and_rejects_mismatch() {
        use crate::framing::{read_message, write_message};

        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
            },
        )
        .unwrap();
        write_message(
            &mut wire,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION + 1,
            },
        )
        .unwrap();
        let mut r = wire.as_slice();

        let UiToAgent::Hello { protocol } = read_message(&mut r).unwrap().unwrap() else {
            panic!("expected Hello");
        };
        assert_eq!(check_protocol(protocol), Ok(()));

        let UiToAgent::Hello { protocol } = read_message(&mut r).unwrap().unwrap() else {
            panic!("expected Hello");
        };
        assert_eq!(
            check_protocol(protocol).unwrap_err().peer,
            PROTOCOL_VERSION + 1
        );
    }

    #[test]
    fn welcome_carries_the_agent_protocol_version() {
        use crate::framing::{read_message, write_message};

        let welcome = AgentToUi::Welcome {
            protocol: PROTOCOL_VERSION,
            state: Box::new(AgentState {
                settings: mp_config::Settings::default(),
                warnings: Vec::new(),
                devices: Vec::new(),
                status: AgentStatus::default(),
                capabilities: Capabilities::default(),
            }),
        };
        let mut wire = Vec::new();
        write_message(&mut wire, &welcome).unwrap();
        let got: AgentToUi = read_message(&mut wire.as_slice()).unwrap().unwrap();
        match got {
            AgentToUi::Welcome { protocol, .. } => assert_eq!(check_protocol(protocol), Ok(())),
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    #[test]
    fn protocol_mismatch_message_names_both_versions() {
        let msg = check_protocol(99).unwrap_err().to_string();
        assert!(
            msg.contains(&PROTOCOL_VERSION.to_string()) && msg.contains("99"),
            "{msg}"
        );
    }
}
