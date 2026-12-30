//! What the output thread executes. Produced by `mp-actions`, consumed by
//! `mp_platform::OutputSink`. Lives in mp-core so the platform layer needs no config types.

use arrayvec::ArrayVec;
use serde::{Deserialize, Serialize};

/// Logical mouse button (primary = left unless the OS swaps buttons; the sink resolves that).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Button {
    /// The primary button: left, unless the user swapped buttons.
    Primary,
    /// The secondary button: right, unless swapped.
    Secondary,
    /// The middle button.
    Middle,
    /// The first extra button (usually Back).
    X1,
    /// The second extra button (usually Forward).
    X2,
}

/// Windows virtual-key code (VK_*). Portable as a plain number; only the Windows sink
/// interprets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct VirtualKey(pub u16);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// One key press or release.
pub struct KeyStroke {
    /// The key.
    pub vk: VirtualKey,
    /// `true` presses it, `false` releases it.
    pub down: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// One action for the output thread to perform.
pub enum OutputCommand {
    /// Press or release a mouse button.
    Button {
        /// The logical button.
        button: Button,
        /// `true` presses it, `false` releases it.
        down: bool,
    },
    /// Relative pointer motion in physical pixels (sub-pixel already accumulated).
    Move {
        /// Horizontal pixels, +x to the right.
        dx: i32,
        /// Vertical pixels, +y down.
        dy: i32,
    },
    /// Wheel deltas in 1/120 notch units (hi-res allowed). +vertical = scroll up, +horizontal = right.
    Wheel {
        /// Vertical wheel delta, positive scrolls up.
        vertical: i32,
        /// Horizontal wheel delta, positive scrolls right.
        horizontal: i32,
    },
    /// Zoom by this many 1/120 notches of the wheel with Ctrl held. +delta zooms in.
    Zoom {
        /// Wheel delta, positive zooms in.
        delta: i32,
    },
    /// Open the definition of the word under the pointer.
    LookUp,
    /// Show the windows of the app in front, to pick one.
    AppWindows,
    /// The next or previous desktop, following the fingers.
    DesktopSwipe(DesktopSwipe),
    /// Close Task View, if it is open: the fingers that opened it went back.
    CloseTaskView,
    /// Key sequence sent atomically in one `SendInput` call.
    Keys(Vec<KeyStroke>),
    /// Start a program.
    Launch(Box<LaunchCommand>),
    /// Release every button/modifier the sink currently holds (stuck-button guard).
    ReleaseAll,
}

/// One step of a swipe to another desktop. The desktops move with the fingers, and nothing is
/// decided before the end.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum DesktopSwipe {
    /// The fingers have gone `mm` and are swiping.
    Begin {
        /// To the next desktop; `false`: to the previous one.
        next: bool,
        /// How far they are, mm.
        mm: f32,
        /// Where Windows cannot follow the fingers, the desktop changes at this distance, mm.
        commit_mm: f32,
    },
    /// The fingers are `mm` from where they started, less when they go back.
    Move {
        /// How far they are, mm.
        mm: f32,
    },
    /// The fingers lifted.
    End {
        /// Go to the other desktop; `false`: stay.
        commit: bool,
    },
}

/// The program an [`OutputCommand::Launch`] starts. Boxed there: it is rare, and every slot of the
/// output queue is as large as the largest command.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LaunchCommand {
    /// Executable path.
    pub path: String,
    /// Command-line arguments.
    pub args: Vec<String>,
}

/// Most commands one engine event can map to. The worst case is a drag Begin that switches
/// buttons: the motion tail (at most `mp_actions::transfer::MAX_TAIL_CHUNKS` = 6 Moves, so a long
/// smoothing tail is split instead of clamped), the old button up and the new one down: 8. A
/// double click needs 4. `mp-actions` checks the bound at compile time.
pub const MAX_COMMANDS_PER_EVENT: usize = 8;

/// The commands for one engine event, held inline so the per-frame path never allocates.
/// Sent as one unit to the output thread.
pub type CommandBatch = ArrayVec<OutputCommand, MAX_COMMANDS_PER_EVENT>;

// A batch is moved for every report and stored for every slot of the output queue.
const _: () = assert!(std::mem::size_of::<OutputCommand>() <= 24);
