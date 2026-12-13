//! `GetCursorPos` → `MonitorFromPoint(MONITOR_DEFAULTTONEAREST)` → `GetDpiForMonitor(MDT_EFFECTIVE_DPI)`.

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::Displays;

/// Monitor DPI under the cursor, for DPI-aware pointer motion.
pub struct WindowsDisplays;

impl Displays for WindowsDisplays {
    /// The effective DPI of the monitor under the cursor, or 0.0 (unknown: the transfer curves
    /// then assume 96 DPI) when it cannot be read, for example on the secure desktop.
    fn dpi_at_cursor(&self) -> f32 {
        let mut pt = POINT::default();
        // SAFETY: `pt` is a valid out pointer for the duration of the call.
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return 0.0;
        }
        // SAFETY: plain call; NEAREST always returns a monitor.
        let monitor = unsafe { MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST) };
        let (mut x, mut y) = (0u32, 0u32);
        // SAFETY: `x` and `y` are valid out pointers for the duration of the call.
        match unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y) } {
            Ok(()) => x as f32,
            Err(_) => 0.0,
        }
    }
}
