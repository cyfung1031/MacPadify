//! Launch at login. WINDOWS_INTEGRATION.md §6.
//! User: HKCU\Software\Microsoft\Windows\CurrentVersion\Run "MacPadify".
//! Elevated: Task Scheduler (`ITaskService`) task `\MacPadify\Logon`, RunLevel Highest,
//! LogonTrigger, InteractiveToken, no execution limit, run on battery
//! (port of reference StartupManager.EnableElevatedStartup).

use crate::{Autostart, AutostartMode, Result};

pub struct WindowsAutostart;

impl Default for WindowsAutostart {
    fn default() -> Self {
        Self::new()
    }
}

impl WindowsAutostart {
    pub fn new() -> Self {
        WindowsAutostart
    }
}

impl Autostart for WindowsAutostart {
    fn mode(&self) -> Result<AutostartMode> {
        todo!("[P4] task exists ⇒ Elevated, Run value ⇒ User, else Off")
    }

    fn set_mode(&mut self, mode: AutostartMode) -> Result<()> {
        let _ = mode;
        todo!("[P4] remove the other mechanism, install the requested one (Elevated requires elevation)")
    }
}
