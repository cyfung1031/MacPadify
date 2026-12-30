//! Cross-thread messages inside the agent (ARCHITECTURE.md §5). Channels only, no shared locks.

use std::sync::Arc;
use std::time::Instant;

use crossbeam_channel::{Receiver, Sender};
use mp_config::Settings;
use mp_core::{DeviceInfo, Frame};
use mp_ipc::{AgentToUi, GestureLogEntry, UiToAgent};
use mp_platform::{InputEvent, TrayCommand};

use crate::handover::Fallback;
use crate::ipc_server::Closer;

pub type ClientId = u64;

/// Everything the main thread reacts to.
// `Frame` is sent per frame from the engine thread; boxing it would heap-allocate there (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
pub enum AgentMsg {
    ClientConnected {
        client: ClientId,
        tx: Sender<AgentToUi>,
        /// Cuts the connection when the client has to be evicted.
        closer: Closer,
    },
    ClientGone {
        client: ClientId,
    },
    Ui {
        client: ClientId,
        msg: UiToAgent,
    },
    Tray(TrayCommand),
    /// The touchpads connected now. Several changes may arrive as one, so what happened to a
    /// recording in between is told by the recording itself (`Recorder::is_lost`).
    Devices(Vec<DeviceInfo>),
    /// Whether a possible touchpad is connected but cannot be read (it is retried).
    DeviceUnavailable(bool),
    /// The input source ended by itself: no touchpad is heard until it is started again.
    InputStopped,
    Frame(Frame),
    Gesture(GestureLogEntry),
    EnginePanicked(String),
    /// The helper that changes the administrator mode ended, with this exit code. `switch` is the
    /// `App::admin_switch_until` it was started for.
    HelperEnded {
        switch: Instant,
        code: u32,
    },
}

/// What the engine thread does with touchpad input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunMode {
    /// Nothing: Windows has all its gestures.
    Off,
    /// Paused by the user. Windows' settings stay as they are, so MacPadify goes on with what
    /// Windows leaves to it: pointer, scrolling, pinch zoom and the secondary click
    /// (`EngineConfig::basics`).
    Basics,
    /// Everything.
    Full,
}

/// Main thread → engine thread.
pub enum EngineCtl {
    /// What to go by, and what to do besides.
    Settings(Arc<Settings>, Fallback),
    Run(RunMode),
    /// Read touchpad input from here from now on: the source was started again.
    Input(Receiver<InputEvent>),
    /// Lift everything and release held buttons (lock screen, sleep, resume).
    Reset,
    Sandbox {
        enabled: bool,
        perform_system_actions: bool,
    },
    TeeFrames(bool),
    TeeGestures(bool),
    /// Start (`Some`) or stop (`None`) handing raw reports to a recording.
    Record(Option<crate::recorder::RecordTap>),
    Shutdown,
}
