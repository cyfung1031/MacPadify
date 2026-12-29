//! Tray icon: hidden window + `Shell_NotifyIconW(NIM_ADD)`, context menu via `TrackPopupMenu`
//! (Open Settings / Pause / Quit), left-click = OpenSettings, re-add on `RegisterWindowMessageW("TaskbarCreated")`.
//! The same window reports session and power changes as `TrayCommand`s:
//! `WTSRegisterSessionNotification` → `WM_WTSSESSION_CHANGE` (lock/unlock),
//! `WM_POWERBROADCAST` (PBT_APMSUSPEND / PBT_APMRESUMEAUTOMATIC), and
//! `WM_QUERYENDSESSION` → TRUE, `WM_ENDSESSION` → send `EndSession`, then block (≤ 5 s) until
//! `Tray::show(false)` is called — the agent's shutdown does that last, after restoring
//! Windows settings — so nothing is cut off when the session ends.
//!
//! The window is a hidden top-level window, not message-only: message-only windows get no
//! broadcasts (`TaskbarCreated`, power, end of session). It also owns the pause hotkey
//! (`hotkeys.rs`). Icon operations from the agent thread call `Shell_NotifyIconW` directly
//! (it is not tied to a thread) under a lock, so they never wait on the tray thread, which may
//! itself be waiting in `WM_ENDSESSION`. The icons are drawn at start-up; the executable has no
//! icon resource yet (P6).

use std::cell::{OnceCell, RefCell};
use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crossbeam_channel::Sender;
use mp_i18n::t;
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIM_ADD, NIM_DELETE,
    NIM_MODIFY, NIM_SETVERSION, NOTIFYICONDATAW, NOTIFYICON_VERSION_4, NOTIFY_ICON_DATA_FLAGS,
    NOTIFY_ICON_MESSAGE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIcon, CreatePopupMenu, DefWindowProcW, DestroyIcon, DestroyMenu,
    GetCursorPos, KillTimer, PostMessageW, PostQuitMessage, RegisterWindowMessageW,
    SetForegroundWindow, SetTimer, TrackPopupMenu, HICON, MF_CHECKED, MF_GRAYED, MF_SEPARATOR,
    MF_STRING, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_CONTEXTMENU, WM_DESTROY,
    WM_ENDSESSION, WM_HOTKEY, WM_NULL, WM_POWERBROADCAST, WM_QUERYENDSESSION, WM_TIMER, WM_USER,
    WM_WTSSESSION_CHANGE,
};

use super::hotkeys::{self, PAUSE_HOTKEY_IDS, TRAY_WINDOW, WM_APP_HOTKEY};
use super::token::os_error;
use super::window_thread::{create_window, pump, WindowThread};
use crate::backoff::Backoff;
use crate::{Error, Result, Tray, TrayCommand, TrayState};

/// Callback message of the notification icon.
const WM_APP_TRAY: u32 = WM_APP + 1;
/// The icon's id within our window.
const ICON_ID: u32 = 1;
/// Longest `WM_ENDSESSION` waits for the agent's shutdown.
const END_SESSION_WAIT: Duration = Duration::from_secs(5);
/// Timers of the tray window: add the icon again, register for session changes again. Both can
/// fail while Windows is still starting its shell or services.
const TIMER_ICON: usize = 1;
const TIMER_SESSION: usize = 2;
/// `NIN_SELECT` / `NIN_KEYSELECT`: left click or Enter on the icon (version 4).
const NIN_SELECT: u32 = WM_USER;
const NIN_KEYSELECT: u32 = WM_USER + 1;
/// `WM_POWERBROADCAST` events.
const PBT_APMSUSPEND: usize = 0x4;
const PBT_APMRESUMEAUTOMATIC: usize = 0x12;
/// `WM_WTSSESSION_CHANGE` events.
const WTS_CONSOLE_CONNECT: usize = 0x1;
const WTS_CONSOLE_DISCONNECT: usize = 0x2;
const WTS_REMOTE_CONNECT: usize = 0x3;
const WTS_REMOTE_DISCONNECT: usize = 0x4;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
/// `NOTIFY_FOR_THIS_SESSION`.
const NOTIFY_FOR_THIS_SESSION: u32 = 0;
/// Context menu commands.
const CMD_OPEN: usize = 1;
const CMD_PAUSE: usize = 2;
const CMD_QUIT: usize = 3;

/// What a window message means for the agent, if anything. Pure, so it is unit-tested.
pub fn command_for(msg: u32, wparam: usize, lparam: isize) -> Option<TrayCommand> {
    match msg {
        WM_APP_TRAY => match (lparam as u32) & 0xFFFF {
            NIN_SELECT | NIN_KEYSELECT => Some(TrayCommand::OpenSettings),
            _ => None,
        },
        WM_HOTKEY if PAUSE_HOTKEY_IDS.iter().any(|id| wparam == *id as usize) => {
            Some(TrayCommand::TogglePaused)
        }
        WM_WTSSESSION_CHANGE => match wparam {
            WTS_SESSION_LOCK | WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => {
                Some(TrayCommand::SessionLocked)
            }
            WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT | WTS_REMOTE_CONNECT => {
                Some(TrayCommand::SessionUnlocked)
            }
            _ => None,
        },
        WM_POWERBROADCAST => match wparam {
            PBT_APMSUSPEND => Some(TrayCommand::Suspend),
            PBT_APMRESUMEAUTOMATIC => Some(TrayCommand::Resume),
            _ => None,
        },
        _ => None,
    }
}

/// Icon state shared by the agent thread (the `Tray` methods) and the tray thread.
struct IconState {
    hwnd: isize,
    /// The agent wants the icon shown.
    visible: bool,
    /// The shell does not have it (it restarted, and adding the icon again failed so far).
    missing: bool,
    state: TrayState,
    tip: String,
    /// Running and paused icons (HICON as addresses, so the state is `Send`).
    icons: [isize; 2],
}

/// The tooltip as `szTip` wants it: UTF-16, cut to 127 units, NUL-padded.
fn tip_buffer(tip: &str) -> [u16; 128] {
    let mut buf = [0u16; 128];
    for (slot, unit) in buf.iter_mut().zip(tip.encode_utf16().take(127)) {
        *slot = unit;
    }
    buf
}

impl IconState {
    fn data(&self, flags: NOTIFY_ICON_DATA_FLAGS) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: HWND(self.hwnd as *mut c_void),
            uID: ICON_ID,
            uFlags: flags,
            uCallbackMessage: WM_APP_TRAY,
            hIcon: HICON(self.icons[usize::from(self.state != TrayState::Active)] as *mut c_void),
            ..Default::default()
        };
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        // NOTIFYICONDATAW is packed on 32-bit Windows, so its fields are copied whole, never
        // borrowed: a reference to a packed field is undefined behaviour.
        data.szTip = tip_buffer(&self.tip);
        data
    }

    fn notify(&self, message: NOTIFY_ICON_MESSAGE) -> bool {
        let data = self.data(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP);
        // SAFETY: a fully initialized NOTIFYICONDATAW for our own window.
        unsafe { Shell_NotifyIconW(message, &data) }.as_bool()
    }

    fn add(&self) -> bool {
        // A busy shell can answer too late and still add the icon. Adding it again would then fail
        // for ever, but changing it works.
        let ok = self.notify(NIM_ADD) || self.notify(NIM_MODIFY);
        if ok {
            // SAFETY: as above; selects the version-4 callback format.
            let _ =
                unsafe { Shell_NotifyIconW(NIM_SETVERSION, &self.data(NOTIFY_ICON_DATA_FLAGS(0))) };
        }
        ok
    }
}

struct Shared {
    icon: Mutex<IconState>,
    /// Set by `show(false)`; `WM_ENDSESSION` waits for it.
    shut_down: Mutex<bool>,
    shut_down_cv: Condvar,
}

/// What the window procedure needs, per tray thread.
#[derive(Clone)]
struct Ctx {
    tx: Sender<TrayCommand>,
    shared: Arc<Shared>,
    taskbar_created: u32,
}

thread_local! {
    static CTX: OnceCell<Ctx> = const { OnceCell::new() };
    /// Delays of the two retry timers, only used on the tray thread.
    static RETRY: RefCell<[Backoff; 2]> = RefCell::default();
}

/// Tries `attempt` again later when it failed: `timer` fires after a growing delay. A success
/// stops the timer.
fn retry_unless(ok: bool, hwnd: HWND, timer: usize) {
    RETRY.with(|r| {
        let backoff = &mut r.borrow_mut()[timer - 1];
        // SAFETY: our own window, on its thread; without a callback the timer posts WM_TIMER.
        unsafe {
            if ok {
                backoff.reset();
                let _ = KillTimer(Some(hwnd), timer);
            } else {
                let ms = backoff.next_delay().as_millis() as u32;
                SetTimer(Some(hwnd), timer, ms, None);
            }
        }
    });
}

/// Puts the icon back after the shell restarted.
fn add_again(hwnd: HWND, ctx: &Ctx) {
    let ok = {
        let mut icon = ctx.shared.icon.lock().unwrap_or_else(|p| p.into_inner());
        icon.missing = icon.visible && !icon.add();
        !icon.missing
    };
    if !ok {
        log::warn!("the tray icon could not be added after the shell restarted; trying again");
    }
    retry_unless(ok, hwnd, TIMER_ICON);
}

/// Asks for lock/unlock notifications. Early at sign-in the service behind them may not run yet.
fn watch_session(hwnd: HWND) {
    // SAFETY: our own window, on its thread.
    let result = unsafe { WTSRegisterSessionNotification(hwnd, NOTIFY_FOR_THIS_SESSION) };
    if let Err(e) = &result {
        log::warn!("lock/unlock notifications are not available yet, trying again: {e}");
    }
    retry_unless(result.is_ok(), hwnd, TIMER_SESSION);
}

/// Draws a 32 × 32 touchpad glyph: a rounded pad with three finger dots and the button line.
fn draw_icon(rgb: [u8; 3]) -> Vec<u8> {
    const S: i32 = 32;
    let mut px = vec![0u8; (S * S * 4) as usize];
    let inside = |x: i32, y: i32| {
        let (l, t, r, b, rad) = (3, 5, 28, 26, 5);
        if x < l || x > r || y < t || y > b {
            return false;
        }
        let cx = x.clamp(l + rad, r - rad);
        let cy = y.clamp(t + rad, b - rad);
        (x - cx).pow(2) + (y - cy).pow(2) <= rad * rad
    };
    let dot = |x: i32, y: i32| {
        [10, 16, 22]
            .iter()
            .any(|&dx| (x - dx).pow(2) + (y - 13).pow(2) <= 4)
    };
    for y in 0..S {
        for x in 0..S {
            let i = ((y * S + x) * 4) as usize;
            if !inside(x, y) {
                continue;
            }
            let white = dot(x, y) || (y == 21 && (6..=25).contains(&x));
            let [r, g, b] = if white { [255, 255, 255] } else { rgb };
            px[i..i + 4].copy_from_slice(&[b, g, r, 255]); // BGRA
        }
    }
    px
}

fn make_icon(rgb: [u8; 3]) -> Result<isize> {
    let color = draw_icon(rgb);
    let mask = [0u8; 32 * 32 / 8]; // alpha decides; the AND mask is ignored at 32 bpp
                                   // SAFETY: buffers of exactly the sizes a 32 × 32, 32 bpp icon needs.
    unsafe { CreateIcon(None, 32, 32, 1, 32, mask.as_ptr(), color.as_ptr()) }
        .map(|h| h.0 as isize)
        .map_err(|e| os_error("CreateIcon", &e))
}

fn show_menu(hwnd: HWND, ctx: &Ctx) {
    let state = ctx
        .shared
        .icon
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .state;
    // SAFETY: a new menu, destroyed below; our own window owns the popup.
    unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let pause_flags = match state {
            TrayState::Active => MF_STRING,
            TrayState::Paused => MF_STRING | MF_CHECKED,
            // Off in the settings: there is nothing to pause or resume.
            TrayState::Off => MF_STRING | MF_GRAYED,
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_OPEN,
            &HSTRING::from(t("Open Settings")),
        );
        let _ = AppendMenuW(
            menu,
            pause_flags,
            CMD_PAUSE,
            &HSTRING::from(t("Pause gestures")),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            CMD_QUIT,
            &HSTRING::from(t("Quit MacPadify")),
        );
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        // Without this the menu does not close when the user clicks elsewhere.
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        );
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        let command = match cmd.0 as usize {
            CMD_OPEN => Some(TrayCommand::OpenSettings),
            CMD_PAUSE => Some(TrayCommand::TogglePaused),
            CMD_QUIT => Some(TrayCommand::Quit),
            _ => None,
        };
        if let Some(c) = command {
            let _ = ctx.tx.send(c);
        }
    }
}

/// # Safety
/// Called by Windows with a valid window handle.
unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(ctx) = CTX.with(|c| c.get().cloned()) else {
        // SAFETY: messages before the context is set (window creation) get default handling.
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    if let Some(cmd) = command_for(msg, wparam.0, lparam.0) {
        let _ = ctx.tx.send(cmd);
        if msg == WM_POWERBROADCAST {
            return LRESULT(1);
        }
        return LRESULT(0);
    }
    match msg {
        WM_APP_TRAY if (lparam.0 as u32) & 0xFFFF == WM_CONTEXTMENU => {
            show_menu(hwnd, &ctx);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_ICON => {
            add_again(hwnd, &ctx);
            LRESULT(0)
        }
        WM_TIMER if wparam.0 == TIMER_SESSION => {
            watch_session(hwnd);
            LRESULT(0)
        }
        WM_APP_HOTKEY => LRESULT(hotkeys::apply(hwnd) as isize),
        WM_POWERBROADCAST => LRESULT(1),
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                // Wait for the agent's shutdown (it ends with `show(false)`), so Windows
                // settings are restored before the session ends.
                *ctx.shared
                    .shut_down
                    .lock()
                    .unwrap_or_else(|p| p.into_inner()) = false;
                let _ = ctx.tx.send(TrayCommand::EndSession);
                let done = ctx
                    .shared
                    .shut_down
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                let _ =
                    ctx.shared
                        .shut_down_cv
                        .wait_timeout_while(done, END_SESSION_WAIT, |done| !*done);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            hotkeys::window_destroyed();
            // SAFETY: our own window, on its thread.
            unsafe {
                let _ = WTSUnRegisterSessionNotification(hwnd);
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        m if m == ctx.taskbar_created && m != 0 => {
            // Explorer restarted: the icon is gone and must be added again.
            add_again(hwnd, &ctx);
            LRESULT(0)
        }
        // SAFETY: forwards the message Windows gave us, unchanged.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Notification-area (tray) icon and its menu.
pub struct NotifyIconTray {
    shared: Arc<Shared>,
    _thread: WindowThread,
}

impl NotifyIconTray {
    /// Creates the tray window (hidden icon until `show(true)`); menu choices, the pause
    /// hotkey and session/power changes are sent on `commands`.
    pub fn new(commands: Sender<TrayCommand>) -> Result<Self> {
        let icons = [
            make_icon([0x2F, 0x6F, 0xED])?,
            make_icon([0x8A, 0x8A, 0x8A])?,
        ];
        let shared = Arc::new(Shared {
            icon: Mutex::new(IconState {
                hwnd: 0,
                visible: false,
                missing: false,
                state: TrayState::Active,
                tip: "MacPadify".into(),
                icons,
            }),
            shut_down: Mutex::new(false),
            shut_down_cv: Condvar::new(),
        });
        let thread_shared = shared.clone();
        let thread = WindowThread::spawn("tray", move |ready| {
            // SAFETY: an owned constant string.
            let taskbar_created =
                unsafe { RegisterWindowMessageW(&HSTRING::from("TaskbarCreated")) };
            CTX.with(|c| {
                let _ = c.set(Ctx {
                    tx: commands,
                    shared: thread_shared.clone(),
                    taskbar_created,
                });
            });
            let hwnd = match create_window("MacPadify.Tray", Some(wndproc), false) {
                Ok(h) => h,
                Err(e) => return ready.fail(e),
            };
            thread_shared
                .icon
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .hwnd = hwnd.0 as isize;
            watch_session(hwnd);
            TRAY_WINDOW.store(hwnd.0 as isize, Ordering::SeqCst);
            let code = hotkeys::apply(hwnd);
            if code != 0 {
                log::warn!("pause hotkey not registered (error {code})");
            }
            ready.ok(hwnd);
            pump(|_| true);
        })?;
        Ok(NotifyIconTray {
            shared,
            _thread: thread,
        })
    }

    fn icon(&self) -> std::sync::MutexGuard<'_, IconState> {
        self.shared.icon.lock().unwrap_or_else(|p| p.into_inner())
    }
}

impl Tray for NotifyIconTray {
    fn show(&mut self, visible: bool) -> Result<()> {
        let result = {
            let mut icon = self.icon();
            let ok = match (icon.visible, visible) {
                (false, true) => icon.add(),
                // One the shell does not have cannot be deleted, and is not added any more.
                (true, false) => icon.missing || icon.notify(NIM_DELETE),
                _ => true,
            };
            if ok {
                icon.visible = visible;
                icon.missing &= visible;
                Ok(())
            } else {
                Err(Error::Os {
                    api: "Shell_NotifyIconW",
                    detail: format!(
                        "could not {} the icon",
                        if visible { "add" } else { "remove" }
                    ),
                })
            }
        };
        if !visible {
            *self
                .shared
                .shut_down
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = true;
            self.shared.shut_down_cv.notify_all();
        }
        result
    }

    fn set_state(&mut self, state: TrayState) -> Result<()> {
        let mut icon = self.icon();
        icon.state = state;
        if icon.visible {
            icon.notify(NIM_MODIFY);
        }
        Ok(())
    }

    fn set_tooltip(&mut self, text: &str) -> Result<()> {
        let mut icon = self.icon();
        icon.tip = text.to_owned();
        if icon.visible {
            icon.notify(NIM_MODIFY);
        }
        Ok(())
    }
}

impl Drop for NotifyIconTray {
    fn drop(&mut self) {
        let icon = self.icon();
        if icon.visible {
            icon.notify(NIM_DELETE);
        }
        for h in icon.icons {
            // SAFETY: icons created by CreateIcon in `new`, destroyed once.
            let _ = unsafe { DestroyIcon(HICON(h as *mut c_void)) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_messages_map_to_tray_commands() {
        assert_eq!(
            command_for(WM_APP_TRAY, 0, NIN_SELECT as isize),
            Some(TrayCommand::OpenSettings)
        );
        assert_eq!(command_for(WM_APP_TRAY, 0, WM_CONTEXTMENU as isize), None);
        for id in PAUSE_HOTKEY_IDS {
            assert_eq!(
                command_for(WM_HOTKEY, id as usize, 0),
                Some(TrayCommand::TogglePaused)
            );
        }
        assert_eq!(
            command_for(WM_WTSSESSION_CHANGE, WTS_SESSION_LOCK, 0),
            Some(TrayCommand::SessionLocked)
        );
        assert_eq!(
            command_for(WM_WTSSESSION_CHANGE, WTS_SESSION_UNLOCK, 0),
            Some(TrayCommand::SessionUnlocked)
        );
        assert_eq!(
            command_for(WM_POWERBROADCAST, PBT_APMSUSPEND, 0),
            Some(TrayCommand::Suspend)
        );
        assert_eq!(
            command_for(WM_POWERBROADCAST, PBT_APMRESUMEAUTOMATIC, 0),
            Some(TrayCommand::Resume)
        );
        assert_eq!(command_for(WM_POWERBROADCAST, 0xA, 0), None);
    }

    #[test]
    fn the_icon_is_opaque_inside_the_pad_and_clear_outside() {
        let px = draw_icon([1, 2, 3]);
        let alpha = |x: usize, y: usize| px[(y * 32 + x) * 4 + 3];
        assert_eq!(alpha(0, 0), 0);
        assert_eq!(alpha(15, 25), 255);
        assert_eq!(&px[(25 * 32 + 15) * 4..][..3], &[3, 2, 1]); // BGR of the pad colour
    }

    #[test]
    fn the_tray_window_starts_and_stops() {
        let (tx, _rx) = crossbeam_channel::unbounded();
        let mut tray = NotifyIconTray::new(tx).unwrap();
        assert_ne!(TRAY_WINDOW.load(Ordering::SeqCst), 0);
        tray.set_state(TrayState::Paused).unwrap();
        tray.set_tooltip("MacPadify (paused)").unwrap();
        tray.show(false).unwrap();
        drop(tray);
        assert_eq!(TRAY_WINDOW.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_tooltip_is_cut_and_nul_terminated() {
        let long = "x".repeat(300);
        let buf = tip_buffer(&long);
        assert_eq!(buf[126], u16::from(b'x'));
        assert_eq!(buf[127], 0);
        assert_eq!(
            &tip_buffer("Hi")[..3],
            &[u16::from(b'H'), u16::from(b'i'), 0]
        );
    }
}
