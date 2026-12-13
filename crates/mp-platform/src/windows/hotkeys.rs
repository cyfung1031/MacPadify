//! Global pause hotkey: `RegisterHotKey` on the tray's window (WM_HOTKEY → TrayCommand::TogglePaused).
//!
//! `RegisterHotKey` only accepts a window owned by the calling thread, so the registration is
//! done on the tray thread: `set_pause_hotkey` stores the wanted chord and asks the tray window
//! to apply it (`SendMessageW(WM_APP_HOTKEY)`, synchronous so the result comes back). Before
//! the tray window exists the chord is only stored; the tray applies it when it starts.

use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::Mutex;

use mp_config::KeyChord;
use mp_core::KeyStroke;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_APP};

use crate::{Error, Hotkeys, Result};

/// Message the tray window handles by (re)registering the wanted pause hotkey; returns 0 or a Win32
/// error code.
pub const WM_APP_HOTKEY: u32 = WM_APP + 2;
/// `RegisterHotKey` id of the pause hotkey on the tray window.
pub const PAUSE_HOTKEY_ID: i32 = 1;

/// The wanted pause hotkey (modifiers, virtual key), applied by the tray thread.
static PAUSE_HOTKEY: Mutex<Option<(u32, u32)>> = Mutex::new(None);
/// The tray window, once it exists (0 before).
pub(crate) static TRAY_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// `RegisterHotKey` modifiers and key for a chord's key strokes: the keys pressed, of which
/// all but one must be modifiers. `None` for a chord without exactly one other key.
pub fn hotkey_for(strokes: &[KeyStroke]) -> Option<(u32, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut key = None;
    for s in strokes.iter().filter(|s| s.down) {
        match s.vk.0 {
            0x10 | 0xA0 | 0xA1 => mods |= MOD_SHIFT,
            0x11 | 0xA2 | 0xA3 => mods |= MOD_CONTROL,
            0x12 | 0xA4 | 0xA5 => mods |= MOD_ALT,
            0x5B | 0x5C => mods |= MOD_WIN,
            vk if key.is_none() => key = Some(u32::from(vk)),
            _ => return None,
        }
    }
    key.map(|k| (mods.0, k))
}

/// Applies the wanted hotkey to the tray window `hwnd`; on the tray thread only. Returns 0 or
/// the Win32 error code (`ERROR_HOTKEY_ALREADY_REGISTERED` when another program has it).
pub(crate) fn apply(hwnd: HWND) -> u32 {
    let want = *PAUSE_HOTKEY.lock().unwrap_or_else(|p| p.into_inner());
    // SAFETY: our own window, on its thread; unregistering a missing hotkey fails harmlessly.
    let _ = unsafe { UnregisterHotKey(Some(hwnd), PAUSE_HOTKEY_ID) };
    let Some((mods, vk)) = want else {
        return 0;
    };
    // SAFETY: our own window, on its thread.
    match unsafe { RegisterHotKey(Some(hwnd), PAUSE_HOTKEY_ID, HOT_KEY_MODIFIERS(mods), vk) } {
        Ok(()) => 0,
        Err(e) => (e.code().0 as u32) & 0xFFFF,
    }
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
            Some(c) => {
                let strokes = c.parse().map_err(|e| Error::Os {
                    api: "RegisterHotKey",
                    detail: format!("{}: {e}", c.0),
                })?;
                Some(hotkey_for(&strokes).ok_or(Error::Os {
                    api: "RegisterHotKey",
                    detail: format!("{}: a hotkey needs exactly one non-modifier key", c.0),
                })?)
            }
        };
        *PAUSE_HOTKEY.lock().unwrap_or_else(|p| p.into_inner()) = want;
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
            1409 => Err(Error::Os {
                api: "RegisterHotKey",
                detail: "another program already uses this hotkey".into(),
            }),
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
    use mp_core::VirtualKey;

    fn chord(vks: &[u16]) -> Vec<KeyStroke> {
        let mut s: Vec<KeyStroke> = vks
            .iter()
            .map(|&v| KeyStroke {
                vk: VirtualKey(v),
                down: true,
            })
            .collect();
        s.extend(vks.iter().rev().map(|&v| KeyStroke {
            vk: VirtualKey(v),
            down: false,
        }));
        s
    }

    #[test]
    fn modifiers_and_one_key_make_a_hotkey() {
        let (mods, vk) = hotkey_for(&chord(&[0x11, 0x12, 0x50])).unwrap(); // Ctrl+Alt+P
        assert_eq!(mods, (MOD_CONTROL | MOD_ALT | MOD_NOREPEAT).0);
        assert_eq!(vk, 0x50);
        let (mods, _) = hotkey_for(&chord(&[0x5B, 0xA1, 0x70])).unwrap(); // Win+RShift+F1
        assert_eq!(mods, (MOD_WIN | MOD_SHIFT | MOD_NOREPEAT).0);
    }

    #[test]
    fn chords_without_exactly_one_key_are_refused() {
        assert_eq!(hotkey_for(&chord(&[0x11, 0x12])), None);
        assert_eq!(hotkey_for(&chord(&[0x41, 0x42])), None);
    }
}
