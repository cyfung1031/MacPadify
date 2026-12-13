//! `GetCursorPos` → `MonitorFromPoint(MONITOR_DEFAULTTONEAREST)` → `GetDpiForMonitor(MDT_EFFECTIVE_DPI)`.

use crate::Displays;

/// Windows display enumeration, used to place the on-screen overlays.
pub struct WindowsDisplays;

impl Displays for WindowsDisplays {
    /// \[P2\] Not implemented yet. Called for every mapped gesture event, so until it lands it
    /// reports an unknown DPI (0.0): the transfer curves then assume 96 DPI.
    fn dpi_at_cursor(&self) -> f32 {
        0.0
    }
}
