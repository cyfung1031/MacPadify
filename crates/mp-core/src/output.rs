//! What the output thread executes. Produced by `mp-actions`, consumed by
//! `mp_platform::OutputSink`. Lives in mp-core so the platform layer needs no config types.

use arrayvec::ArrayVec;
use serde::{Deserialize, Serialize};

/// Logical mouse button (primary = left unless the OS swaps buttons; the sink resolves that).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    Primary,
    Secondary,
    Middle,
    X1,
    X2,
}

/// Windows virtual-key code (VK_*). Portable as a plain number; only the Windows sink
/// interprets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VirtualKey(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStroke {
    pub vk: VirtualKey,
    pub down: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum OutputCommand {
    Button {
        button: Button,
        down: bool,
    },
    /// Relative pointer motion in physical pixels (sub-pixel already accumulated).
    Move {
        dx: i32,
        dy: i32,
    },
    /// Wheel deltas in 1/120 notch units (hi-res allowed). +vertical = scroll up, +horizontal = right.
    Wheel {
        vertical: i32,
        horizontal: i32,
    },
    /// Key sequence sent atomically in one `SendInput` call.
    Keys(Vec<KeyStroke>),
    Launch {
        path: String,
        args: Vec<String>,
    },
    /// Release every button/modifier the sink currently holds (stuck-button guard).
    ReleaseAll,
}

/// Most commands one engine event can map to. The worst cases are a drag Begin that switches
/// buttons (flush the motion tail, release the old button, press the new one: 3) and a double
/// click (two down/up pairs: 4).
pub const MAX_COMMANDS_PER_EVENT: usize = 4;

/// The commands for one engine event, held inline so the per-frame path never allocates.
/// Sent as one unit to the output thread.
pub type CommandBatch = ArrayVec<OutputCommand, MAX_COMMANDS_PER_EVENT>;
