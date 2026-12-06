//! Cross-thread messages inside the agent (ARCHITECTURE.md §5). Channels only, no shared locks.

use std::sync::Arc;

use crossbeam_channel::Sender;
use mp_config::Settings;
use mp_core::{DeviceInfo, Frame};
use mp_ipc::{AgentToUi, GestureLogEntry, UiToAgent};
use mp_platform::TrayCommand;

pub type ClientId = u64;

/// Everything the main thread reacts to.
pub enum AgentMsg {
    ClientConnected { client: ClientId, tx: Sender<AgentToUi> },
    ClientGone { client: ClientId },
    Ui { client: ClientId, msg: UiToAgent },
    Tray(TrayCommand),
    Devices(Vec<DeviceInfo>),
    Frame(Frame),
    Gesture(GestureLogEntry),
    EnginePanicked(String),
}

/// Main thread → engine thread.
pub enum EngineCtl {
    Settings(Arc<Settings>),
    Paused(bool),
    /// Lift everything and release held buttons (lock screen, sleep, resume).
    Reset,
    Sandbox { enabled: bool, perform_system_actions: bool },
    TeeFrames(bool),
    TeeGestures(bool),
    Shutdown,
}
