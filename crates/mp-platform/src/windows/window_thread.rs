//! A hidden window on a thread of its own, for the Win32 services that need a message loop:
//! Raw Input, the tray, global hotkeys and the low-level mouse hook. `RegisterClassExW` +
//! `CreateWindowExW` (message-only, or a hidden top-level window for broadcasts),
//! `GetMessageW` / `DispatchMessageW`; dropping the [`WindowThread`] posts `WM_CLOSE` and joins.

use std::ffi::c_void;
use std::sync::mpsc;
use std::thread::JoinHandle;

use windows::core::{Error as WinError, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, PostMessageW, PostQuitMessage,
    RegisterClassExW, HWND_MESSAGE, MSG, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_DESTROY,
    WNDCLASSEXW, WNDPROC,
};

use super::token::os_error;
use crate::{Error, Result};

/// The window procedure for windows that only need to end their loop when destroyed.
///
/// # Safety
/// Called by Windows with a valid window handle.
pub unsafe extern "system" fn quit_on_destroy(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_DESTROY {
        // SAFETY: plain call from the window's own thread.
        unsafe { PostQuitMessage(0) };
        return LRESULT(0);
    }
    // SAFETY: forwards the message Windows gave us, unchanged.
    unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
}

/// Creates a window of class `class` (registered on first use) owned by the calling thread.
/// `message_only` windows receive posted messages only; the others are hidden top-level
/// windows, which also receive broadcasts (`TaskbarCreated`, power and session messages).
pub fn create_window(class: &str, wndproc: WNDPROC, message_only: bool) -> Result<HWND> {
    // SAFETY: the handle of this executable; needs no release.
    let instance: HINSTANCE = unsafe { GetModuleHandleW(PCWSTR::null()) }
        .map_err(|e| os_error("GetModuleHandleW", &e))?
        .into();
    let class = HSTRING::from(class);
    let wc = WNDCLASSEXW {
        cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: wndproc,
        hInstance: instance,
        lpszClassName: PCWSTR(class.as_ptr()),
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialized and its class-name string outlives the call. Windows
    // copies the class name; a class registered earlier in this process is reused.
    if unsafe { RegisterClassExW(&wc) } == 0 {
        // SAFETY: read straight after the failing call.
        let err = unsafe { GetLastError() };
        if err != ERROR_CLASS_ALREADY_EXISTS {
            return Err(os_error(
                "RegisterClassExW",
                &WinError::from(err.to_hresult()),
            ));
        }
    }
    let parent = message_only.then_some(HWND_MESSAGE);
    // SAFETY: a registered class, no menu and no creation parameter; the strings outlive it.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            &class,
            &HSTRING::from("MacPadify"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            parent,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|e| os_error("CreateWindowExW", &e))
}

/// Runs the calling thread's message loop until `WM_QUIT`, calling `on_message` for each
/// message before it is dispatched. `on_message` returns `false` to stop the loop early.
pub fn pump(mut on_message: impl FnMut(&MSG) -> bool) {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out pointer; any window of this thread.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        // 0 = WM_QUIT, -1 = error.
        if got.0 <= 0 {
            return;
        }
        if !on_message(&msg) {
            return;
        }
        // SAFETY: a message just returned by GetMessageW.
        unsafe { DispatchMessageW(&msg) };
    }
}

/// Reports the result of a window thread's setup to [`WindowThread::spawn`].
pub struct Ready(mpsc::Sender<Result<isize>>);

impl Ready {
    /// Setup succeeded: `hwnd` is the window [`WindowThread`] closes on drop.
    pub fn ok(self, hwnd: HWND) {
        let _ = self.0.send(Ok(hwnd.0 as isize));
    }

    /// Setup failed; `spawn` returns the error and the thread should return.
    pub fn fail(self, error: Error) {
        let _ = self.0.send(Err(error));
    }
}

/// A thread that owns a hidden window and runs its message loop.
pub struct WindowThread {
    hwnd: isize,
    join: Option<JoinHandle<()>>,
}

impl WindowThread {
    /// Starts `body` on a new thread named `name` and waits until it calls [`Ready::ok`] or
    /// [`Ready::fail`]. `body` creates its window, reports, then runs its loop.
    pub fn spawn(name: &str, body: impl FnOnce(Ready) + Send + 'static) -> Result<WindowThread> {
        let (tx, rx) = mpsc::channel();
        let join = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || body(Ready(tx)))
            .map_err(|e| Error::Os {
                api: "thread spawn",
                detail: e.to_string(),
            })?;
        match rx.recv() {
            Ok(Ok(hwnd)) => Ok(WindowThread {
                hwnd,
                join: Some(join),
            }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err(Error::Os {
                    api: "window thread",
                    detail: "window thread ended during setup".into(),
                })
            }
        }
    }

    /// The window, as an address.
    pub fn hwnd(&self) -> HWND {
        HWND(self.hwnd as *mut c_void)
    }
}

impl Drop for WindowThread {
    fn drop(&mut self) {
        // SAFETY: posting to a window that may already be gone is harmless (the call fails).
        let _ = unsafe { PostMessageW(Some(self.hwnd()), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        if let Some(join) = self.join.take() {
            if join.thread().id() != std::thread::current().id() {
                let _ = join.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_window_thread_starts_and_stops_on_drop() {
        let t = WindowThread::spawn("test-window", |ready| {
            match create_window("MacPadify.Test", Some(quit_on_destroy), true) {
                Ok(hwnd) => {
                    ready.ok(hwnd);
                    pump(|_| true);
                }
                Err(e) => ready.fail(e),
            }
        })
        .unwrap();
        assert!(!t.hwnd().is_invalid());
        drop(t); // joins: the test would hang if WM_CLOSE did not end the loop
    }

    #[test]
    fn a_failed_setup_is_reported() {
        let err = WindowThread::spawn("test-fail", |ready| {
            ready.fail(Error::Unsupported("test"));
        });
        assert!(matches!(err, Err(Error::Unsupported("test"))));
    }
}
