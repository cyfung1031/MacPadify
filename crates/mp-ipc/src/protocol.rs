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
//!
//! Edit replies: each `SetSettings` may carry a `seq`. The agent broadcasts its `SettingsApplied`
//! to every client with `reply_to` set to that `seq`, so a client can tell which edit a reply
//! answers. Both fields are optional, so a peer that sends or echoes neither still interoperates.

use mp_config::{Settings, Warning};
use mp_core::{DeviceId, DeviceInfo, Frame};
use serde::{Deserialize, Serialize};

/// Protocol version spoken by this build. Exact match is required; there is no range negotiation.
pub const PROTOCOL_VERSION: u32 = 2;

/// `message_id` of the `AgentToUi::Error` the agent sends a settings window it drops because it
/// did not answer `Activate` in time. The window exits on it (UI_DESIGN.md §7 "Frozen window").
pub const ERR_SETTINGS_UNRESPONSIVE: &str = "err-settings-unresponsive";

/// Requests from the settings UI to the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum UiToAgent {
    /// First message on every connection; carries the UI's [`PROTOCOL_VERSION`].
    Hello {
        /// The UI's protocol version.
        protocol: u32,
        /// `true` from the settings window, `false` from a one-shot launcher (`Quit` on
        /// take-over). The agent shows one settings window at a time and refuses a second one
        /// (UI_DESIGN.md §7). Required: a `Hello` without it does not decode, so a peer that
        /// forgets the flag is refused rather than taken for a launcher.
        window: bool,
    },
    /// The settings window's answer to `AgentToUi::Activate`, sent after it has shown itself.
    Activated {
        /// The `token` of the `Activate` this answers.
        token: u64,
    },
    /// Replace settings. Agent validates, persists, applies, replies `SettingsApplied`.
    SetSettings {
        /// The complete new settings, not a patch.
        settings: Box<Settings>,
        /// Correlation id chosen by the sender. The agent copies it into `reply_to` of the
        /// `SettingsApplied` it broadcasts, so each window can tell its own replies from others'.
        /// Omitted by peers that predate it; those edits are answered without `reply_to`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seq: Option<u64>,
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
    /// Settings the agent could not read are held back (`AgentStatus::settings_held`): read the
    /// file again.
    RetrySettings,
    /// The same situation: start over with default settings. The old file is kept as a backup.
    ResetSettings,
    /// The answer to [`AgentStatus::setup_pending`]. Ignored when nothing is asked.
    ChooseSetup {
        /// What MacPadify is to do from now on.
        preset: mp_config::Preset,
        /// Whether pointer and scrolling feel as on a Mac rather than as Windows has them.
        #[serde(default)]
        mac_feel: bool,
    },
    /// One UAC prompt; agent relaunches through the elevated task (WINDOWS_INTEGRATION.md §6).
    /// This is the only way to change `general.work_with_admin_apps`: the agent ignores the value
    /// in `SetSettings`, because the change is only true once the new agent runs.
    SetWorkWithAdminApps {
        /// `true` to enable the elevated logon task, `false` to remove it.
        enabled: bool,
    },
    /// The user approved the change shown in [`AgentStatus::startup_conflict`]: that change of that
    /// entry, and nothing else.
    ClaimAutostart {
        /// [`StartupConflict::id`] of what the user saw. The agent ignores an id that is not the
        /// current one.
        #[serde(default)]
        id: u64,
    },
    /// Record raw reports to a `.mprec` file until stopped; agent replies with the path.
    Record {
        /// `true` to start recording, `false` to stop and save.
        enabled: bool,
        /// Free-text note stored with the recording. Empty when not set.
        note: String,
        /// The touchpad to record. `None` (a peer that predates this field) records the first.
        /// An agent without [`Capabilities::record_device`] ignores it and records the first.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device: Option<DeviceId>,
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
    /// Settings after validation + the warnings to render under rows. The agent broadcasts this to
    /// every client, so a client may receive replies to edits it did not send.
    SettingsApplied {
        /// The settings as validated and persisted, which may differ from what the UI sent.
        settings: Box<Settings>,
        /// Forced changes and conflicts to show under the affected rows.
        warnings: Vec<Warning>,
        /// The `seq` of the `SetSettings` this reply answers. `None` when that edit sent no `seq`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to: Option<u64>,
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
    /// What the touchpads support changed: one with haptic feedback was plugged in or out.
    Capabilities {
        /// The new capabilities.
        capabilities: Capabilities,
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
        /// Reports in the file. `None`: the agent predates the count, which says nothing about
        /// the file.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reports: Option<u64>,
        /// Reports lost because the disk was too slow. `None` as for `reports`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dropped: Option<u64>,
        /// The touchpad was disconnected during the recording. Only certain when `reports` is set.
        #[serde(default)]
        disconnected: bool,
    },
    /// A request failed or the agent refused it.
    Error {
        /// Fluent message id for the UI (text in `crates/mp-settings/src/vm.rs`), e.g.
        /// `"err-protocol-mismatch"`.
        message_id: String,
        /// Technical detail for logs and diagnostics. Not shown to users verbatim.
        detail: String,
    },
    /// Bring the window to the front (another launch asked for settings). The window answers
    /// with `UiToAgent::Activated` carrying the same `token`, from its UI thread, once it has
    /// shown itself. The agent drops a window that does not answer in time.
    Activate {
        /// Correlation id for this request; the agent ignores answers with any other value.
        token: u64,
    },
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
    /// A recording (`Record`) is in progress.
    #[serde(default)]
    pub recording: bool,
    /// Name of the touchpad being recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recording_device: Option<String>,
    /// A possible touchpad is connected but cannot be read yet.
    #[serde(default)]
    pub touchpad_unavailable: bool,
    /// The settings file exists but could not be used, so the settings are stand-in defaults:
    /// gestures are off and nothing in Windows is changed until `RetrySettings` works or the user
    /// chooses `ResetSettings`. Edits are refused meanwhile.
    #[serde(default)]
    pub settings_held: bool,
    /// The user has not chosen yet what MacPadify should do (first start): gestures are off, nothing
    /// in Windows is changed and edits are refused until `ChooseSetup`.
    #[serde(default)]
    pub setup_pending: bool,
    /// An entry at sign-in that has MacPadify's name but is not known to be this installation's. It
    /// is left alone until the user sends `ClaimAutostart`. When there are two, the second one
    /// follows after the first is resolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub startup_conflict: Option<StartupConflict>,
}

/// An entry at sign-in that is in the way, and what MacPadify would do with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartupConflict {
    /// Names this entry, as it was read, together with `action`. Starts at 1.
    pub id: u64,
    /// The place of the entry and its command, for the user.
    pub entry: String,
    /// What approval means. `None`: another Windows user's entry, which cannot be approved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<StartupAction>,
}

/// What MacPadify does with a foreign entry once the user approves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartupAction {
    /// MacPadify's own entry takes its place.
    Replace,
    /// It is removed.
    Remove,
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
    /// The agent records the touchpad named in `Record::device`. Missing from an older agent,
    /// which always records the first one.
    #[serde(default)]
    pub record_device: bool,
}

/// One row in the gesture log. The window says it in its own language.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GestureLogEntry {
    /// When the gesture was recognized, in milliseconds on the agent's clock.
    pub t_ms: u64,
    /// What was recognized, e.g. `"swipe:4:up"` or `"drag:begin"` (`mp-agent` `gesture_id`).
    pub gesture: String,
    /// Binding key, e.g. `"mission_control"`. `None` when no binding matched.
    pub binding: Option<String>,
    /// The action it runs. `None` when no action resulted.
    pub action: Option<mp_config::Action>,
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

    /// Protocol 2 added `Hello.window` and the edit reply correlation. A protocol 1 peer has
    /// neither, so it must get the "restart to finish updating" refusal rather than a session.
    #[test]
    fn a_protocol_1_peer_is_refused() {
        assert!(check_protocol(1).is_err());
    }

    #[test]
    fn hello_handshake_over_framing_accepts_match_and_rejects_mismatch() {
        use crate::framing::{read_message, write_message};

        let mut wire = Vec::new();
        write_message(
            &mut wire,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION,
                window: true,
            },
        )
        .unwrap();
        write_message(
            &mut wire,
            &UiToAgent::Hello {
                protocol: PROTOCOL_VERSION + 1,
                window: false,
            },
        )
        .unwrap();
        let mut r = wire.as_slice();

        let UiToAgent::Hello { protocol, .. } = read_message(&mut r).unwrap().unwrap() else {
            panic!("expected Hello");
        };
        assert_eq!(check_protocol(protocol), Ok(()));

        let UiToAgent::Hello { protocol, .. } = read_message(&mut r).unwrap().unwrap() else {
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
    fn set_settings_seq_round_trips() {
        let msg = UiToAgent::SetSettings {
            settings: Box::default(),
            seq: Some(u64::MAX - 1),
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"seq\":18446744073709551614"), "{json}");
        let back: UiToAgent = serde_json::from_str(&json).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn set_settings_without_seq_is_sent_in_the_v1_shape_and_decodes_as_none() {
        let msg = UiToAgent::SetSettings {
            settings: Box::default(),
            seq: None,
        };
        let v = serde_json::to_value(&msg).unwrap();
        assert!(
            v.get("seq").is_none(),
            "an older agent must see the message it already knows: {v}"
        );
        // A message from an older UI, which has no `seq`, still decodes, as `None`.
        let back: UiToAgent = serde_json::from_value(v).unwrap();
        assert_eq!(back, msg);
    }

    #[test]
    fn settings_applied_reply_to_round_trips_and_is_optional() {
        let reply = AgentToUi::SettingsApplied {
            settings: Box::default(),
            warnings: Vec::new(),
            reply_to: Some(7),
        };
        let json = serde_json::to_string(&reply).unwrap();
        let back: AgentToUi = serde_json::from_str(&json).unwrap();
        assert_eq!(back, reply);

        // A reply from an agent that does not echo `seq` has no `reply_to` field at all.
        let mut v = serde_json::to_value(&reply).unwrap();
        assert_eq!(
            v["reply_to"],
            serde_json::json!(7),
            "the key is written when set"
        );
        v.as_object_mut().unwrap().remove("reply_to");
        let old: AgentToUi = serde_json::from_value(v).unwrap();
        assert_eq!(
            old,
            AgentToUi::SettingsApplied {
                settings: Box::default(),
                warnings: Vec::new(),
                reply_to: None,
            }
        );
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
