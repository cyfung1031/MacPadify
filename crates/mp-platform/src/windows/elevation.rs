//! `OpenProcessToken` + `GetTokenInformation(TokenElevation)`;
//! relaunch: `ShellExecuteExW(lpVerb = "runas")`, ERROR_CANCELLED ⇒ `Error::ElevationCancelled`.

use crate::{Elevation, Result};

/// Reports whether the agent or the foreground window runs elevated (UIPI limits).
pub struct WindowsElevation;

impl Elevation for WindowsElevation {
    fn is_elevated(&self) -> bool {
        todo!("[P4] token elevation query")
    }

    fn relaunch_elevated(&self, args: &[&str]) -> Result<()> {
        let _ = args;
        todo!("[P4] ShellExecuteExW runas of current exe")
    }
}
