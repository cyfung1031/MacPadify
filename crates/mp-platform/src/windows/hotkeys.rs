//! Global pause hotkey: `RegisterHotKey` on the tray's window (WM_HOTKEY → TrayCommand::TogglePaused).

use mp_config::KeyChord;

use crate::{Hotkeys, Result};

pub struct WindowsHotkeys;

impl Default for WindowsHotkeys {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsHotkeys {
    pub fn new() -> Self {
        WindowsHotkeys
    }
}

impl Hotkeys for WindowsHotkeys {
    fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> Result<()> {
        let _ = chord;
        todo!("[P4] UnregisterHotKey + RegisterHotKey(MOD_* from chord)")
    }
}
