//! `OutputCommand` → `SendInput`. WINDOWS_INTEGRATION.md §2. Background: references/windows-input-injection.md.
//! - Button: `GetSystemMetrics(SM_SWAPBUTTON)` maps Primary/Secondary to physical L/R.
//!   The physical button is chosen at the press and reused for its release, so swapping the
//!   buttons in Windows during a drag never releases the other button.
//! - Move: MOUSEEVENTF_MOVE relative (VERIFY vs absolute, see doc).
//! - Wheel: MOUSEEVENTF_WHEEL / MOUSEEVENTF_HWHEEL, hi-res deltas.
//! - Keys: INPUT_KEYBOARD with the scan code from `MapVirtualKeyW`; KEYEVENTF_EXTENDEDKEY for
//!   arrows, Win, Insert/Delete/Home/End/PgUp/PgDn and the other extended keys.
//! - Launch: `ShellExecuteW("open")`, after the input queued before it has been sent.
//! - Every INPUT carries `dwExtraInfo = hid_usages::MACPADIFY_SIGNATURE`.
//! - One `SendInput` call per command batch (atomic with respect to other input), split only
//!   around a `Launch`. The INPUT buffer is reused, so a batch does not allocate.
//! - `HELD` mirrors the held physical buttons as a bitmask so `emergency_release` works from a
//!   panic hook, without locks or allocation.
//! - Never a stuck button or key: a press counts as held as soon as it is queued (releasing a
//!   button that is not down is harmless), but a release counts only once `SendInput` has
//!   inserted it. A release that failed (UIPI while an elevated window is in front, or input
//!   blocked) stays held and is sent again at the start of the next batch, and `release_all` /
//!   `emergency_release` still cover it.

use std::sync::atomic::{AtomicU8, Ordering};

use mp_core::{Button, KeyStroke, OutputCommand};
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
use crate::{Error, OutputSink, Result};

/// A physical mouse button, as `SendInput` names them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Physical {
    /// Left button.
    Left,
    /// Right button.
    Right,
    /// Middle button.
    Middle,
    /// First extra button.
    X1,
    /// Second extra button.
    X2,
}

const ALL_PHYSICAL: [Physical; 5] = [
    Physical::Left,
    Physical::Right,
    Physical::Middle,
    Physical::X1,
    Physical::X2,
];

impl Physical {
    /// The physical button for a logical one; `swapped` is the user's "switch primary and
    /// secondary buttons" setting.
    pub fn from_logical(button: Button, swapped: bool) -> Physical {
        match (button, swapped) {
            (Button::Primary, false) | (Button::Secondary, true) => Physical::Left,
            (Button::Secondary, false) | (Button::Primary, true) => Physical::Right,
            (Button::Middle, _) => Physical::Middle,
            (Button::X1, _) => Physical::X1,
            (Button::X2, _) => Physical::X2,
        }
    }

    fn bit(self) -> u8 {
        1 << self as u8
    }

    /// `dwFlags` and `mouseData` for pressing or releasing this button.
    fn flags(self, down: bool) -> (MOUSE_EVENT_FLAGS, u32) {
        match (self, down) {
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
}

/// Physical buttons MacPadify holds down, one bit per [`Physical`]. Written by the output
/// thread; read and cleared by `emergency_release` from any thread.
static HELD: AtomicU8 = AtomicU8::new(0);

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

/// See `crate::emergency_release`.
pub fn emergency_release() {
    let held = HELD.swap(0, Ordering::SeqCst);
    if held == 0 {
        return;
    }
    // A fixed array: no allocation in a panic hook.
    let mut inputs = [mouse_input(MOUSE_EVENT_FLAGS(0), 0, 0, 0); 5];
    let mut n = 0;
    for b in ALL_PHYSICAL {
        if held & b.bit() != 0 {
            let (flags, data) = b.flags(false);
            inputs[n] = mouse_input(flags, 0, 0, data);
            n += 1;
        }
    }
    let _ = send_inputs(&inputs[..n]);
}

/// Output sink that injects keyboard and mouse events with `SendInput`.
pub struct SendInputSink {
    /// Reused INPUT buffer.
    buf: Vec<INPUT>,
    /// Keys pressed by a `Keys` command and not yet released (normally empty between batches).
    held_keys: Vec<u16>,
    /// Button releases in `buf`, applied to `HELD` once the batch is inserted.
    batch_up: u8,
    /// Key releases in `buf`, removed from `held_keys` once the batch is inserted.
    batch_key_up: Vec<u16>,
    /// Button releases that failed to send: sent again before the next batch.
    retry_up: u8,
    /// Key releases that failed to send: sent again before the next batch.
    retry_key_up: Vec<u16>,
    /// The physical button each logical button was pressed as, indexed by [`logical_index`].
    /// A release uses it, so a drag lets go of the button it pressed even when the user swaps
    /// the primary and secondary buttons in the middle of it.
    pressed_as: [Option<Physical>; 5],
}

/// Index of a logical button in `SendInputSink::pressed_as`.
fn logical_index(button: Button) -> usize {
    match button {
        Button::Primary => 0,
        Button::Secondary => 1,
        Button::Middle => 2,
        Button::X1 => 3,
        Button::X2 => 4,
    }
}

impl Default for SendInputSink {
    fn default() -> Self {
        Self::new()
    }
}

impl SendInputSink {
    /// Creates the sink.
    pub fn new() -> Self {
        SendInputSink {
            buf: Vec::with_capacity(32),
            held_keys: Vec::new(),
            batch_up: 0,
            batch_key_up: Vec::new(),
            retry_up: 0,
            retry_key_up: Vec::new(),
            pressed_as: [None; 5],
        }
    }

    /// Queues the INPUTs for one command. `Launch` and `ReleaseAll` are handled by the caller.
    fn queue(&mut self, cmd: &OutputCommand, swapped: &mut Option<bool>) {
        match cmd {
            OutputCommand::Button { button, down } => {
                let slot = logical_index(*button);
                let b = match (*down, self.pressed_as[slot]) {
                    // Released as the physical button it was pressed as.
                    (false, Some(b)) => b,
                    _ => {
                        let swap = *swapped.get_or_insert_with(buttons_swapped);
                        Physical::from_logical(*button, swap)
                    }
                };
                self.pressed_as[slot] = down.then_some(b);
                self.queue_button(b, *down);
            }
            OutputCommand::Move { dx, dy } => {
                if *dx != 0 || *dy != 0 {
                    self.buf.push(mouse_input(MOUSEEVENTF_MOVE, *dx, *dy, 0));
                }
            }
            OutputCommand::Wheel {
                vertical,
                horizontal,
            } => {
                // mouseData is a DWORD holding a signed delta.
                if *vertical != 0 {
                    self.buf
                        .push(mouse_input(MOUSEEVENTF_WHEEL, 0, 0, *vertical as u32));
                }
                if *horizontal != 0 {
                    self.buf
                        .push(mouse_input(MOUSEEVENTF_HWHEEL, 0, 0, *horizontal as u32));
                }
            }
            OutputCommand::Keys(strokes) => {
                for s in strokes {
                    self.queue_key(s.vk.0, s.down);
                }
            }
            OutputCommand::Launch { .. } | OutputCommand::ReleaseAll => {}
        }
    }

    /// Queues a button event. A press counts as held at once; a release only once sent.
    fn queue_button(&mut self, b: Physical, down: bool) {
        let (flags, data) = b.flags(down);
        self.buf.push(mouse_input(flags, 0, 0, data));
        if down {
            HELD.fetch_or(b.bit(), Ordering::SeqCst);
            self.batch_up &= !b.bit();
        } else {
            self.batch_up |= b.bit();
        }
    }

    /// Queues a key event. A press counts as held at once; a release only once sent.
    fn queue_key(&mut self, vk: u16, down: bool) {
        self.buf.push(key_input(KeyStroke {
            vk: mp_core::VirtualKey(vk),
            down,
        }));
        if down {
            if !self.held_keys.contains(&vk) {
                self.held_keys.push(vk);
            }
            self.batch_key_up.retain(|k| *k != vk);
        } else if !self.batch_key_up.contains(&vk) {
            self.batch_key_up.push(vk);
        }
    }

    /// Queues a release of every held button, then every held key in reverse order of pressing
    /// (modifiers last). Anything still queued is dropped first: it is superseded.
    fn queue_release_all(&mut self) {
        self.buf.clear();
        self.pressed_as = [None; 5];
        self.batch_up = 0;
        self.batch_key_up.clear();
        self.retry_up = 0;
        self.retry_key_up.clear();
        let held = HELD.load(Ordering::SeqCst);
        for b in ALL_PHYSICAL {
            if held & b.bit() != 0 {
                self.queue_button(b, false);
            }
        }
        for vk in self.held_keys.clone().into_iter().rev() {
            self.queue_key(vk, false);
        }
    }

    /// Queues the releases that failed before, for buttons and keys still held.
    fn queue_retries(&mut self) {
        let buttons = self.retry_up & HELD.load(Ordering::SeqCst);
        self.retry_up = 0;
        for b in ALL_PHYSICAL {
            if buttons & b.bit() != 0 {
                self.queue_button(b, false);
            }
        }
        for vk in std::mem::take(&mut self.retry_key_up) {
            if self.held_keys.contains(&vk) {
                self.queue_key(vk, false);
            }
        }
    }

    fn flush(&mut self) -> Result<()> {
        self.flush_with(send_inputs)
    }

    /// Sends the queued INPUTs with `send`, then settles the held state: inserted releases are
    /// no longer held; failed ones stay held and are retried with the next batch.
    fn flush_with(&mut self, send: impl FnOnce(&[INPUT]) -> Result<()>) -> Result<()> {
        let result = send(&self.buf);
        self.buf.clear();
        let ups = std::mem::take(&mut self.batch_up);
        let key_ups = std::mem::take(&mut self.batch_key_up);
        if result.is_ok() {
            HELD.fetch_and(!ups, Ordering::SeqCst);
            self.held_keys.retain(|k| !key_ups.contains(k));
        } else {
            self.retry_up |= ups;
            for vk in key_ups {
                if !self.retry_key_up.contains(&vk) {
                    self.retry_key_up.push(vk);
                }
            }
        }
        result
    }
}

/// Starts `path` with `args` through the shell, so documents, URLs and `ms-settings:` links
/// work as well as programs.
fn launch(path: &str, args: &[String]) -> Result<()> {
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

impl OutputSink for SendInputSink {
    fn send(&mut self, cmds: &[OutputCommand]) -> Result<()> {
        let mut swapped = None;
        let mut first_error = None;
        self.queue_retries();
        for cmd in cmds {
            match cmd {
                OutputCommand::Launch { path, args } => {
                    if let Err(e) = self.flush().and_then(|()| launch(path, args)) {
                        first_error.get_or_insert(e);
                    }
                }
                OutputCommand::ReleaseAll => {
                    if let Err(e) = self.flush().and_then(|()| self.release_all()) {
                        first_error.get_or_insert(e);
                    }
                }
                other => self.queue(other, &mut swapped),
            }
        }
        if let Err(e) = self.flush() {
            first_error.get_or_insert(e);
        }
        first_error.map_or(Ok(()), Err)
    }

    fn release_all(&mut self) -> Result<()> {
        self.queue_release_all();
        self.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_buttons_follow_the_swap_setting() {
        assert_eq!(
            Physical::from_logical(Button::Primary, false),
            Physical::Left
        );
        assert_eq!(
            Physical::from_logical(Button::Primary, true),
            Physical::Right
        );
        assert_eq!(
            Physical::from_logical(Button::Secondary, true),
            Physical::Left
        );
        assert_eq!(
            Physical::from_logical(Button::Middle, true),
            Physical::Middle
        );
        assert_eq!(Physical::from_logical(Button::X2, false), Physical::X2);
    }

    #[test]
    fn each_button_has_distinct_down_and_up_flags() {
        for b in ALL_PHYSICAL {
            assert_ne!(b.flags(true), b.flags(false));
        }
        assert_eq!(Physical::X1.flags(true).1, u32::from(XBUTTON1));
        assert_eq!(Physical::X2.flags(false).1, u32::from(XBUTTON2));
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
    fn queued_commands_track_held_buttons_and_keys() {
        let mut sink = SendInputSink::new();
        let mut swapped = Some(false);
        sink.queue(
            &OutputCommand::Button {
                button: Button::Middle,
                down: true,
            },
            &mut swapped,
        );
        sink.queue(&OutputCommand::Move { dx: 0, dy: 0 }, &mut swapped);
        sink.queue(
            &OutputCommand::Wheel {
                vertical: -120,
                horizontal: 30,
            },
            &mut swapped,
        );
        sink.queue(
            &OutputCommand::Keys(vec![KeyStroke {
                vk: mp_core::VirtualKey(0x11),
                down: true,
            }]),
            &mut swapped,
        );
        // Button, two wheel events, one key; the zero move is dropped.
        assert_eq!(sink.buf.len(), 4);
        assert_ne!(HELD.load(Ordering::SeqCst) & Physical::Middle.bit(), 0);
        assert_eq!(sink.held_keys, vec![0x11]);
        // SAFETY: reading the union member `mouse_input` wrote.
        unsafe { assert_eq!(sink.buf[1].Anonymous.mi.mouseData as i32, -120) };
        sink.buf.clear();
        // Clean up without injecting anything into the CI desktop.
        HELD.store(0, Ordering::SeqCst);
        sink.held_keys.clear();
    }

    /// A press is released as the same physical button, whatever the swap setting says by then.
    #[test]
    fn a_release_uses_the_physical_button_of_its_press() {
        let mut sink = SendInputSink::new();
        let press = OutputCommand::Button {
            button: Button::X1,
            down: true,
        };
        let release = OutputCommand::Button {
            button: Button::X1,
            down: false,
        };
        sink.queue(&press, &mut Some(false));
        assert_eq!(
            sink.pressed_as[logical_index(Button::X1)],
            Some(Physical::X1)
        );
        // Primary pressed unswapped is Left; released after a swap it must still be Left.
        let primary_down = OutputCommand::Button {
            button: Button::Primary,
            down: true,
        };
        let primary_up = OutputCommand::Button {
            button: Button::Primary,
            down: false,
        };
        sink.queue(&primary_down, &mut Some(false));
        sink.buf.clear();
        sink.queue(&primary_up, &mut Some(true));
        // SAFETY: reading the union member `mouse_input` wrote.
        unsafe { assert_eq!(sink.buf[0].Anonymous.mi.dwFlags, MOUSEEVENTF_LEFTUP) };
        assert_eq!(sink.pressed_as[logical_index(Button::Primary)], None);
        sink.queue(&release, &mut Some(true));
        // Clean up without injecting anything into the CI desktop.
        sink.buf.clear();
        HELD.fetch_and(
            !(Physical::Left.bit() | Physical::X1.bit()),
            Ordering::SeqCst,
        );
    }

    fn fail(_: &[INPUT]) -> Result<()> {
        Err(Error::Os {
            api: "SendInput",
            detail: "test".into(),
        })
    }

    fn ok(_: &[INPUT]) -> Result<()> {
        Ok(())
    }

    /// The X2 bit and key 0x7B (F12) are used by this test only: `HELD` is process-wide.
    #[test]
    fn a_failed_release_stays_held_and_is_sent_again() {
        let x2 = Physical::X2.bit();
        let mut sink = SendInputSink::new();
        sink.queue_button(Physical::X2, true);
        sink.queue_key(0x7B, true);
        sink.flush_with(ok).unwrap();
        assert_ne!(HELD.load(Ordering::SeqCst) & x2, 0);

        // The release is refused: the button and key are still held, and marked for retry.
        sink.queue_button(Physical::X2, false);
        sink.queue_key(0x7B, false);
        assert!(sink.flush_with(fail).is_err());
        assert_ne!(
            HELD.load(Ordering::SeqCst) & x2,
            0,
            "a failed release keeps the button"
        );
        assert_eq!(sink.held_keys, vec![0x7B]);

        // The next batch starts with the releases again; once sent, nothing is held.
        sink.queue_retries();
        assert_eq!(sink.buf.len(), 2);
        sink.flush_with(ok).unwrap();
        assert_eq!(HELD.load(Ordering::SeqCst) & x2, 0);
        assert!(sink.held_keys.is_empty());
        sink.queue_retries();
        assert!(sink.buf.is_empty(), "nothing left to retry");
    }

    /// Release then press again in one batch: the button ends held even though the batch
    /// contained a release.
    #[test]
    fn a_press_after_a_release_in_one_batch_stays_held() {
        let mut sink = SendInputSink::new();
        sink.queue_key(0x7A, true);
        sink.flush_with(ok).unwrap();
        sink.queue_key(0x7A, false);
        sink.queue_key(0x7A, true);
        sink.flush_with(ok).unwrap();
        assert_eq!(sink.held_keys, vec![0x7A]);
        sink.queue_release_all();
        // SAFETY: reading the union member `key_input` wrote.
        unsafe { assert!(sink.buf[0].Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP)) };
        sink.flush_with(ok).unwrap();
        assert!(sink.held_keys.is_empty());
    }
}
