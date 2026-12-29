//! Global pause hotkey: `RegisterHotKey` on the tray's window (WM_HOTKEY → TrayCommand::TogglePaused).
//!
//! `RegisterHotKey` only accepts a window owned by the calling thread, so the registration is
//! done on the tray thread: `set_pause_hotkey` stores the wanted chord and asks the tray window
//! to apply it (`SendMessageW(WM_APP_HOTKEY)`, synchronous so the result comes back). Before
//! the tray window exists the chord is only stored; the tray applies it when it starts.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use mp_config::chord::Hotkey;
use mp_config::KeyChord;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_NOREPEAT,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_APP};

use crate::hotkey_slot::{HotkeyApi, HotkeySlot};
use crate::{Error, Hotkeys, Result};

pub use crate::hotkey_slot::PAUSE_HOTKEY_IDS;

/// Message the tray window handles by registering the wanted pause hotkey; returns 0 or a Win32
/// error code.
pub const WM_APP_HOTKEY: u32 = WM_APP + 2;
/// `ERROR_HOTKEY_ALREADY_REGISTERED`.
const ALREADY_REGISTERED: u32 = 1409;

/// The wanted and the registered pause hotkey. The tray thread registers.
struct State {
    want: Option<Hotkey>,
    slot: HotkeySlot,
}
static STATE: Mutex<State> = Mutex::new(State {
    want: None,
    slot: HotkeySlot::new(),
});
/// The tray window, once it exists (0 before).
pub(crate) static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);

struct Api(HWND);

impl HotkeyApi for Api {
    fn register(&mut self, id: i32, key: Hotkey) -> std::result::Result<(), u32> {
        // `Hotkey::modifiers` uses the MOD_* values.
        let mods = HOT_KEY_MODIFIERS(key.modifiers) | MOD_NOREPEAT;
        // SAFETY: our own window, on its thread.
        unsafe { RegisterHotKey(Some(self.0), id, mods, key.key) }
            .map_err(|e| (e.code().0 as u32) & 0xFFFF)
    }

    fn unregister(&mut self, id: i32) {
        // SAFETY: as above; unregistering a missing hotkey fails harmlessly.
        let _ = unsafe { UnregisterHotKey(Some(self.0), id) };
    }
}

/// Applies the wanted hotkey to the tray window `hwnd`; on the tray thread only. Returns 0 or
/// the Win32 error code. On an error the previous hotkey stays registered.
pub(crate) fn apply(hwnd: HWND) -> u32 {
    let mut state = STATE.lock().unwrap_or_else(|p| p.into_inner());
    let want = state.want;
    state.slot.set(&mut Api(hwnd), want).err().unwrap_or(0)
}

/// The tray window is gone, and its hotkeys with it.
pub(crate) fn window_destroyed() {
    TRAY_WINDOW.store(0, Ordering::SeqCst);
    STATE.lock().unwrap_or_else(|p| p.into_inner()).slot = HotkeySlot::new();
}

/// Global hotkeys registered with `RegisterHotKey` (for example the pause chord).
pub struct WindowsHotkeys;

impl Default for WindowsHotkeys {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsHotkeys {
    /// Creates the hotkey registry with nothing registered.
    pub fn new() -> Self {
        WindowsHotkeys
    }
}

impl Hotkeys for WindowsHotkeys {
    fn set_pause_hotkey(&mut self, chord: Option<&KeyChord>) -> Result<()> {
        let want = match chord {
            None => None,
            Some(c) => Some(c.parse_hotkey().map_err(|e| Error::Os {
                api: "RegisterHotKey",
                detail: format!("{}: {e}", c.0),
            })?),
        };
        STATE.lock().unwrap_or_else(|p| p.into_inner()).want = want;
        let hwnd = TRAY_WINDOW.load(Ordering::SeqCst);
        if hwnd == 0 {
            return Ok(());
        }
        // SAFETY: a window of this process; SendMessageW waits for the tray thread's answer.
        let code = unsafe {
            SendMessageW(
                HWND(hwnd as *mut std::ffi::c_void),
                WM_APP_HOTKEY,
                Some(WPARAM(0)),
                Some(LPARAM(0)),
            )
        };
        match code.0 as u32 {
            0 => Ok(()),
            ALREADY_REGISTERED => Err(Error::HotkeyTaken),
            other => Err(Error::Os {
                api: "RegisterHotKey",
                detail: format!("error {other}"),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::KeyboardAndMouse::{MOD_ALT, MOD_CONTROL, MOD_SHIFT, MOD_WIN};

    #[test]
    fn hotkey_modifiers_use_the_windows_values() {
        for (text, mods) in [
            ("Ctrl+Alt+P", MOD_CONTROL | MOD_ALT),
            ("Win+Shift+F1", MOD_WIN | MOD_SHIFT),
        ] {
            let key = KeyChord::new(text).parse_hotkey().unwrap();
            assert_eq!(HOT_KEY_MODIFIERS(key.modifiers), mods, "{text}");
        }
        assert!(KeyChord::new("Ctrl+Alt").parse_hotkey().is_err());
    }
}
