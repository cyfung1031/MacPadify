//! `GetForegroundWindow` → `GetWindowThreadProcessId` → `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)`
//! → `QueryFullProcessImageNameW`. The caller (the engine thread) decides how often to look;
//! this caches the name per foreground window, so a repeat lookup for the same window makes one
//! system call.

use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use crate::ForegroundApp;

/// Looks up the process that owns the foreground window, for per-app rules.
pub struct WindowsForeground {
    /// The last foreground window (as an address, so the type stays `Send`) and its name.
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

/// The lower-case file name at the end of a full image path.
pub fn exe_name(path: &str) -> String {
    path.rsplit(['\\', '/'])
        .next()
        .unwrap_or(path)
        .to_lowercase()
}

/// The image path of the process that owns `hwnd`.
pub(super) fn process_path(hwnd: HWND) -> Option<String> {
    let mut pid = 0u32;
    // SAFETY: `pid` is a valid out pointer; a stale window yields 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return None;
    }
    // SAFETY: plain call; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` holds `len` UTF-16 units, and `len` receives the length written.
    let ok = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    };
    // SAFETY: the handle came from OpenProcess and is closed once.
    let _ = unsafe { CloseHandle(process) };
    ok.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

impl ForegroundApp for WindowsForeground {
    /// The foreground window's executable name, lower case (`"code.exe"`), or `None` when there
    /// is no foreground window or its process cannot be queried.
    fn process_name(&mut self) -> Option<String> {
        // SAFETY: plain call.
        let hwnd = unsafe { GetForegroundWindow() };
        if hwnd.is_invalid() {
            return None;
        }
        let key = hwnd.0 as isize;
        if let Some((cached, name)) = &self.cache {
            if *cached == key {
                return Some(name.clone());
            }
        }
        let name = exe_name(&process_path(hwnd)?);
        self.cache = Some((key, name.clone()));
        Some(name)
    }
}

/// `AllowSetForegroundWindow(ASFW_ANY)`. It fails harmlessly when this process may not set the
/// foreground itself; then Windows flashes the taskbar button instead.
pub fn allow_any() {
    // SAFETY: plain call with a constant.
    if let Err(e) = unsafe {
        windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            windows::Win32::UI::WindowsAndMessaging::ASFW_ANY,
        )
    } {
        log::debug!("AllowSetForegroundWindow: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_name_is_the_lower_case_file_name() {
        assert_eq!(exe_name("C:\\Program Files\\Code\\Code.EXE"), "code.exe");
        assert_eq!(exe_name("notepad.exe"), "notepad.exe");
    }
}
