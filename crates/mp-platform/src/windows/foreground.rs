//! `GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
//! → `QueryFullProcessImageNameW`; cache per HWND for 250 ms.

use crate::ForegroundApp;

/// Looks up the process that owns the foreground window, for per-app rules.
pub struct WindowsForeground {
    cache: Option<(isize, String)>,
}

impl Default for WindowsForeground {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsForeground {
    /// Creates the lookup with an empty cache.
    pub fn new() -> Self {
        WindowsForeground { cache: None }
    }
}

impl ForegroundApp for WindowsForeground {
    /// \[P5\] Not implemented yet. Called for every mapped gesture event, so until it lands it
    /// reports "unknown app" (no app rule applies) instead of panicking.
    fn process_name(&mut self) -> Option<String> {
        let _ = &mut self.cache;
        None
    }
}
