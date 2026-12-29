//! `GetAsyncKeyState` snapshots: was a key pressed while a drag's release delay runs?
//!
//! No keyboard hook and no keyboard Raw Input: those would show MacPadify every keystroke, and a
//! hook also delays each one. This looks only during the release delay (at most
//! `dragging.release_delay_ms`), keeps one bit per key, and never logs which key it was.

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

use crate::KeyWatch;

/// Virtual keys that do not count as typing: mouse buttons (0x01–0x06 except Ctrl+Break), and
/// the keys used to pick a drop target while an item is held: Tab, Shift, Alt, Escape, Windows.
/// 0xFF is not a key.
fn ignored(vk: usize) -> bool {
    matches!(
        vk,
        0x00..=0x02 | 0x04..=0x06 | 0x09 | 0x10 | 0x12 | 0x1B | 0x5B | 0x5C | 0xA0 | 0xA1 | 0xA4 | 0xA5 | 0xFF
    )
}

/// Reads the keyboard only between [`KeyWatch::start`] and the end of the release delay.
pub struct WindowsKeyWatch {
    down: [bool; 256],
}

impl Default for WindowsKeyWatch {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsKeyWatch {
    /// A watch with no snapshot yet.
    pub fn new() -> Self {
        WindowsKeyWatch { down: [false; 256] }
    }

    /// Updates the snapshot; true when a key is down that was up before.
    fn scan(&mut self) -> bool {
        let mut pressed = false;
        for (vk, was) in self.down.iter_mut().enumerate() {
            if ignored(vk) {
                continue;
            }
            // SAFETY: plain call. The high bit is "down now"; the low bit is unreliable, unused.
            let now = unsafe { GetAsyncKeyState(vk as i32) } < 0;
            pressed |= now && !*was;
            *was = now;
        }
        pressed
    }
}

impl KeyWatch for WindowsKeyWatch {
    fn start(&mut self) {
        self.scan();
    }

    fn pressed(&mut self) -> bool {
        self.scan()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_letters_and_delete_count_but_target_picking_keys_do_not() {
        for vk in [0x11, 0xA2, 0xA3, 0x43, 0x2E, 0x08, 0x0D] {
            assert!(!ignored(vk), "{vk:#x}");
        }
        for vk in [0x01, 0x02, 0x09, 0x10, 0x12, 0x1B, 0x5B, 0xA4] {
            assert!(ignored(vk), "{vk:#x}");
        }
    }
}
