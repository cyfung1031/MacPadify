//! `GetCursorPos` → `MonitorFromPoint(MONITOR_DEFAULTTONEAREST)` → `GetDpiForMonitor(MDT_EFFECTIVE_DPI)`.

use crate::Displays;

pub struct WindowsDisplays;

impl Displays for WindowsDisplays {
    fn dpi_at_cursor(&self) -> f32 {
        todo!("[P2] per-monitor DPI under cursor")
    }
}
