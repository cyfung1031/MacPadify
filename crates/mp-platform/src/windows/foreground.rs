//! `GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
//! → `QueryFullProcessImageNameW`; cache per HWND for 250 ms.

use crate::ForegroundApp;

pub struct WindowsForeground {
    cache: Option<(isize, String)>,
}

impl WindowsForeground {
    pub fn new() -> Self {
        WindowsForeground { cache: None }
    }
}

impl ForegroundApp for WindowsForeground {
    fn process_name(&mut self) -> Option<String> {
        let _ = &mut self.cache;
        todo!("[P5] foreground process name")
    }
}
