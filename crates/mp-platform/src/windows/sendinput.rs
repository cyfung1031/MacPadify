//! [`RawEvent`]s → `SendInput`. WINDOWS_INTEGRATION.md §2. Background: references/windows-input-injection.md.
//! What to send, and the held buttons and keys, are decided by the portable `crate::inject`.
//! - Button: `GetSystemMetrics(SM_SWAPBUTTON)` maps Primary/Secondary to physical L/R.
//! - Move: MOUSEEVENTF_MOVE relative (VERIFY vs absolute, see doc).
//! - Wheel: MOUSEEVENTF_WHEEL / MOUSEEVENTF_HWHEEL, hi-res deltas.
//! - Keys: INPUT_KEYBOARD with the scan code from `MapVirtualKeyW`; KEYEVENTF_EXTENDEDKEY for
//!   arrows, Win, Insert/Delete/Home/End/PgUp/PgDn and the other extended keys.
//! - Launch: `ShellExecuteW("open")`, after the input queued before it has been sent.
//! - Every INPUT carries `dwExtraInfo = hid_usages::MACPADIFY_SIGNATURE`.
//! - One `SendInput` call per command batch (atomic with respect to other input). The INPUT
//!   buffer is reused, so a batch does not allocate.

use mp_core::{DesktopSwipe, KeyStroke};
use windows::core::{w, HSTRING};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYBD_EVENT_FLAGS, KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_HWHEEL,
    MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MIDDLEDOWN, MOUSEEVENTF_MIDDLEUP,
    MOUSEEVENTF_MOVE, MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_WHEEL,
    MOUSEEVENTF_XDOWN, MOUSEEVENTF_XUP, MOUSEINPUT, MOUSE_EVENT_FLAGS, VIRTUAL_KEY,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, SM_SWAPBUTTON, SW_SHOWNORMAL, XBUTTON1, XBUTTON2,
};

use super::elevation::command_line;
use super::hid_usages::MACPADIFY_SIGNATURE;
use crate::inject::{HeldButtons, Injector, Physical, RawEvent, RawInject, ALL_PHYSICAL};
use crate::{Error, OutputSink, Result};

/// `dwFlags` and `mouseData` for pressing or releasing `b`.
fn button_flags(b: Physical, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
    match (b, down) {
        (Physical::Left, true) => (MOUSEEVENTF_LEFTDOWN, 0),
        (Physical::Left, false) => (MOUSEEVENTF_LEFTUP, 0),
        (Physical::Right, true) => (MOUSEEVENTF_RIGHTDOWN, 0),
        (Physical::Right, false) => (MOUSEEVENTF_RIGHTUP, 0),
        (Physical::Middle, true) => (MOUSEEVENTF_MIDDLEDOWN, 0),
        (Physical::Middle, false) => (MOUSEEVENTF_MIDDLEUP, 0),
        (Physical::X1, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON1)),
        (Physical::X1, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON1)),
        (Physical::X2, true) => (MOUSEEVENTF_XDOWN, u32::from(XBUTTON2)),
        (Physical::X2, false) => (MOUSEEVENTF_XUP, u32::from(XBUTTON2)),
    }
}

/// Buttons MacPadify holds down, readable from a panic hook.
static HELD: HeldButtons = HeldButtons::new();

fn mouse_input(flags: MOUSE_EVENT_FLAGS, dx: i32, dy: i32, data: u32) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: data,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MACPADIFY_SIGNATURE,
            },
        },
    }
}

/// Keys whose scan code needs the E0 prefix (`KEYEVENTF_EXTENDEDKEY`).
pub fn is_extended(vk: u16) -> bool {
    matches!(
        vk,
        0x21..=0x28 // PgUp, PgDn, End, Home, Left, Up, Right, Down
            | 0x2C..=0x2E // PrintScreen, Insert, Delete
            | 0x5B..=0x5D // LWin, RWin, Apps
            | 0x6F // Numpad divide
            | 0x90 // NumLock
            | 0xA3 // RControl
            | 0xA5 // RMenu (AltGr)
            | 0xA6..=0xB7 // browser, volume, media and launch keys
    )
}

fn key_input(stroke: KeyStroke) -> INPUT {
    let vk = stroke.vk.0;
    // SAFETY: plain call; an unmapped key yields 0, and then the virtual key alone is sent.
    let scan = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC) } as u16;
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if is_extended(vk) {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if !stroke.down {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MACPADIFY_SIGNATURE,
            },
        },
    }
}

/// The user's "switch primary and secondary buttons" setting.
fn buttons_swapped() -> bool {
    // SAFETY: plain call.
    unsafe { GetSystemMetrics(SM_SWAPBUTTON) != 0 }
}

/// Sends `inputs` in one call. Windows inserts all or none; fewer than asked means another
/// thread blocked input or UIPI refused it (an elevated window is in front).
fn send_inputs(inputs: &[INPUT]) -> Result<()> {
    if inputs.is_empty() {
        return Ok(());
    }
    // SAFETY: a slice of initialized INPUTs and their exact size.
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        Err(Error::Os {
            api: "SendInput",
            detail: format!(
                "{sent} of {} events inserted: {}",
                inputs.len(),
                windows::core::Error::from_thread()
            ),
        })
    }
}

fn input_for(event: RawEvent) -> INPUT {
    match event {
        RawEvent::Button(b, down) => {
            let (flags, data) = button_flags(b, down);
            mouse_input(flags, 0, 0, data)
        }
        RawEvent::Move(dx, dy) => mouse_input(MOUSEEVENTF_MOVE, dx, dy, 0),
        // mouseData is a DWORD holding a signed delta.
        RawEvent::Wheel(delta) => mouse_input(MOUSEEVENTF_WHEEL, 0, 0, delta as u32),
        RawEvent::HWheel(delta) => mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, delta as u32),
        RawEvent::Key(stroke) => key_input(stroke),
    }
}

/// Sends a mouse event that moves nothing: Windows lets the process that sent the last input bring a
/// window to the front.
pub(super) fn nudge() {
    if let Err(e) = send_inputs(&[mouse_input(MOUSEEVENTF_MOVE, 0, 0, 0)]) {
        log::info!("{e}");
    }
}

/// Presses the shortcut of `action`.
pub(super) fn shortcut(action: mp_config::SystemAction) -> Result<()> {
    let chord = action.chord().unwrap_or_default();
    let strokes = mp_config::chord::parse_chord(chord).unwrap_or_default();
    let inputs: Vec<INPUT> = strokes.into_iter().map(key_input).collect();
    send_inputs(&inputs)
}

/// See `crate::emergency_release`.
pub fn emergency_release() {
    HELD.emergency_release(|events| {
        // A fixed array: no allocation in a panic hook.
        let mut inputs = [mouse_input(MOUSE_EVENT_FLAGS(0), 0, 0, 0); ALL_PHYSICAL.len()];
        for (slot, event) in inputs.iter_mut().zip(events) {
            *slot = input_for(*event);
        }
        send_inputs(&inputs[..events.len().min(ALL_PHYSICAL.len())])
    });
}

/// `SendInput`, with a reused INPUT buffer.
struct SendInputRaw(Vec<INPUT>);

impl Drop for SendInputRaw {
    fn drop(&mut self) {
        super::desktop_swipe::finish();
    }
}

impl RawInject for SendInputRaw {
    fn inject(&mut self, events: &[RawEvent]) -> Result<()> {
        self.0.clear();
        self.0.extend(events.iter().copied().map(input_for));
        send_inputs(&self.0)
    }

    fn buttons_swapped(&self) -> bool {
        buttons_swapped()
    }

    fn launch(&mut self, path: &str, args: &[String]) -> Result<()> {
        launch(path, args)
    }

    fn look_up(&mut self) -> Result<()> {
        super::lookup::look_up()
    }

    fn app_windows(&mut self) -> Result<()> {
        super::app_windows::toggle()
    }

    fn desktop_swipe(&mut self, step: DesktopSwipe) -> Result<()> {
        super::desktop_swipe::step(step)
    }

    fn close_task_view(&mut self) -> Result<()> {
        super::app_windows::close_task_view()
    }
}

/// The output sink that injects keyboard and mouse events with `SendInput`.
pub fn sink() -> impl OutputSink {
    Injector::new(SendInputRaw(Vec::with_capacity(32)), &HELD)
}

/// Starts `path` with `args` through the shell, so documents, URLs and `ms-settings:` links
/// work as well as programs.
pub(super) fn launch(path: &str, args: &[String]) -> Result<()> {
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let file = HSTRING::from(path);
    let params = HSTRING::from(command_line(&args));
    // SAFETY: no owner window, and every string is an owned local that outlives the call.
    let code = unsafe { ShellExecuteW(None, w!("open"), &file, &params, None, SW_SHOWNORMAL) };
    // Values above 32 mean success (documented ShellExecute convention).
    if code.0 as isize > 32 {
        Ok(())
    } else {
        Err(Error::Os {
            api: "ShellExecuteW",
            detail: format!("{path}: error {}", code.0 as isize),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_button_has_distinct_down_and_up_flags() {
        for b in ALL_PHYSICAL {
            assert_ne!(button_flags(b, true), button_flags(b, false));
        }
        assert_eq!(button_flags(Physical::X1, true).1, u32::from(XBUTTON1));
        assert_eq!(button_flags(Physical::X2, false).1, u32::from(XBUTTON2));
    }

    #[test]
    fn navigation_and_windows_keys_are_extended_and_letters_are_not() {
        for vk in [0x25, 0x26, 0x27, 0x28, 0x5B, 0x2E, 0x24] {
            assert!(is_extended(vk), "{vk:#x}");
        }
        for vk in [0x41, 0x11, 0x10, 0x12, 0x1B, 0x09] {
            assert!(!is_extended(vk), "{vk:#x}");
        }
    }

    #[test]
    fn every_injected_event_carries_the_signature() {
        let m = mouse_input(MOUSEEVENTF_MOVE, 1, 2, 0);
        let k = key_input(KeyStroke {
            vk: mp_core::VirtualKey(0x41),
            down: false,
        });
        // SAFETY: reading the union member each constructor wrote.
        unsafe {
            assert_eq!(m.Anonymous.mi.dwExtraInfo, MACPADIFY_SIGNATURE);
            assert_eq!(k.Anonymous.ki.dwExtraInfo, MACPADIFY_SIGNATURE);
            assert!(k.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP));
        }
    }

    #[test]
    fn wheel_deltas_keep_their_sign() {
        let i = input_for(RawEvent::Wheel(-120));
        // SAFETY: reading the union member `mouse_input` wrote.
        unsafe { assert_eq!(i.Anonymous.mi.mouseData as i32, -120) };
    }
}
