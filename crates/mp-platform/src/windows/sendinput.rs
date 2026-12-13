//! `OutputCommand` → `SendInput`. WINDOWS_INTEGRATION.md §2. Background: references/windows-input-injection.md.
//! - Button: `GetSystemMetrics(SM_SWAPBUTTON)` maps Primary/Secondary to physical L/R.
//! - Move: MOUSEEVENTF_MOVE relative (VERIFY vs absolute, see doc).
//! - Wheel: MOUSEEVENTF_WHEEL / MOUSEEVENTF_HWHEEL, hi-res deltas.
//! - Keys: INPUT_KEYBOARD; KEYEVENTF_EXTENDEDKEY for arrows, Win, Insert/Delete/Home/End/PgUp/PgDn.
//! - Launch: `ShellExecuteW("open")`.
//! - Every INPUT carries `dwExtraInfo = hid_usages::MACPADIFY_SIGNATURE`.
//! - One `SendInput` call per command batch (atomic with respect to other input).
//! - `HELD` mirrors `held` as a bitmask so `emergency_release` works from a panic hook.

use std::sync::atomic::{AtomicU8, Ordering};

use mp_core::{Button, OutputCommand};

use crate::{OutputSink, Result};

/// Bit per `Button` currently pressed by MacPadify. Written by the output thread only.
static HELD: AtomicU8 = AtomicU8::new(0);

/// See `crate::emergency_release`.
pub fn emergency_release() {
    let held = HELD.swap(0, Ordering::SeqCst);
    let _ = held;
    todo!("[P2] one SendInput with an up event per set bit")
}

/// Output sink that injects keyboard and mouse events with `SendInput`.
pub struct SendInputSink {
    /// Buttons we pressed and have not released (for `release_all`).
    held: Vec<Button>,
}

impl Default for SendInputSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SendInputSink {
    /// Creates the sink.
    pub fn new() -> Self {
        SendInputSink { held: Vec::new() }
    }
}

impl OutputSink for SendInputSink {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()> {
        let _ = (cmds, &mut self.held);
        todo!("[P2] SendInputSink::send")
    }

    fn release_all(&mut self) -> Result<()> {
        todo!("[P2] SendInputSink::release_all — button-up for every entry in `held`")
    }
}
