//! Tray icon: hidden window + `Shell_NotifyIconW(NIM_ADD)`, context menu via `TrackPopupMenu`
//! (Open Settings / Pause / Quit), left-click = OpenSettings, re-add on `RegisterWindowMessageW("TaskbarCreated")`.
//! The same window reports session and power changes as `TrayCommand`s:
//! `WTSRegisterSessionNotification` → `WM_WTSSESSION_CHANGE` (lock/unlock),
//! `WM_POWERBROADCAST` (PBT_APMSUSPEND / PBT_APMRESUMEAUTOMATIC), and
//! `WM_QUERYENDSESSION` → TRUE, `WM_ENDSESSION` → send `EndSession`, then block (≤ 5 s) until
//! `Tray::show(false)` is called — the agent's shutdown does that last, after restoring
//! Windows settings — so nothing is cut off when the session ends.

use crossbeam_channel::Sender;

use crate::{Result, Tray, TrayCommand};

/// Notification-area (tray) icon and its menu.
pub struct NotifyIconTray {
    commands: Sender<TrayCommand>,
}

impl NotifyIconTray {
    /// Creates the tray icon; menu choices are sent on `commands`.
    pub fn new(commands: Sender<TrayCommand>) -> Result<Self> {
        Ok(NotifyIconTray { commands })
    }
}

impl Tray for NotifyIconTray {
    fn show(&mut self, visible: bool) -> Result<()> {
        let _ = (visible, &self.commands);
        todo!("[P2] Shell_NotifyIconW add/delete")
    }

    fn set_paused(&mut self, paused: bool) -> Result<()> {
        let _ = paused;
        todo!("[P2] swap icon + menu check state")
    }

    fn set_tooltip(&mut self, text: &str) -> Result<()> {
        let _ = text;
        todo!("[P2] NIM_MODIFY szTip")
    }
}
