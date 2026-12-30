//! App Exposé: the windows of the app in front, side by side, to pick one.
//! docs/WINDOWS_INTEGRATION.md §2.
//!
//! `EnumWindows` finds the windows of the same app on this desktop, `DwmRegisterThumbnail` shows
//! each of them live. A click, or the arrow keys and Enter, brings one to the front; Esc, a click
//! beside them or the same gesture closes it. It runs on a thread of its own, once at a time.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};

use mp_config::SystemAction;
use windows::core::{BOOL, HSTRING};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, PROPERTYKEY, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DwmQueryThumbnailSourceSize, DwmRegisterThumbnail,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties, DWMWA_CLOAKED, DWM_THUMBNAIL_PROPERTIES,
    DWM_TNP_RECTDESTINATION, DWM_TNP_VISIBLE,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, MonitorFromWindow, DT_CENTER, DT_END_ELLIPSIS,
    DT_SINGLELINE, MONITOR_DEFAULTTONEAREST, PAINTSTRUCT,
};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, EnumWindows, GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextW, IsIconic, IsWindowVisible, PostMessageW, SetForegroundWindow,
    SetTimer, SetWindowPos, SetWindowTextW, ShowWindow, GWL_EXSTYLE, GW_OWNER, HWND_TOPMOST,
    IDC_ARROW, SWP_NOACTIVATE, SW_RESTORE, SW_SHOWNA, WA_INACTIVE, WM_ACTIVATE, WM_CLOSE,
    WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_SETCURSOR, WM_TIMER,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use super::panel::{self, Font, DARK};
use super::window_thread::{pump, quit_on_destroy};
use crate::tiles::{arrange, Grid, Step, Tile};
use crate::{Error, Result};

const CLASS: &str = "MacPadify.AppWindows";
/// How long Task View may take to open.
const TASK_VIEW_OPENS_MS: u32 = 800;
/// `PKEY_AppUserModel_ID`: which app a window belongs to, when it is not simply its program. Store
/// apps share one program, and so do the web apps of a browser.
const APP_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: windows::core::GUID::from_u128(0x9f4c2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};
/// Pixels at 100 %.
const GAP: f32 = 36.0;
const LABEL: f32 = 30.0;
const TEXT: f32 = 14.0;
/// How often it is checked that this window is still the one in use.
const CHECK_MS: u32 = 150;

static RUNNING: AtomicBool = AtomicBool::new(false);
/// The window while it is open, so that the gesture closes it again.
static OPEN: AtomicIsize = AtomicIsize::new(0);

struct Done;

impl Drop for Done {
    fn drop(&mut self) {
        OPEN.store(0, Ordering::Release);
        RUNNING.store(false, Ordering::Release);
    }
}

/// Shows the windows of the app in front, or closes them when they are shown. Returns at once.
pub fn toggle() -> Result<()> {
    if RUNNING.swap(true, Ordering::AcqRel) {
        close();
        return Ok(());
    }
    let done = Done;
    std::thread::Builder::new()
        .name("app-windows".into())
        .spawn(move || {
            let _done = done;
            // SAFETY: takes nothing.
            let front = unsafe { GetForegroundWindow() };
            // As on a Mac, the swipe down also closes what the swipe up opened.
            let windows = if is_task_view(front) {
                Vec::new()
            } else {
                windows_like(front)
            };
            if windows.is_empty() {
                log::info!("app windows: none to show; Task View opens or closes");
                if let Err(e) = super::sendinput::shortcut(SystemAction::TaskView) {
                    log::warn!("app windows: {e}");
                }
                return;
            }
            if let Err(e) = show(front, windows) {
                log::warn!("app windows: {e}");
            }
        })
        .map(drop)
        .map_err(|e| Error::Os {
            api: "app-windows thread",
            detail: e.to_string(),
        })
}

/// Whether Task View is in front.
pub(super) fn task_view_is_open() -> bool {
    // SAFETY: takes nothing.
    is_task_view(unsafe { GetForegroundWindow() })
}

/// Closes Task View. It may still be opening, so this waits for it, on a thread of its own.
pub fn close_task_view() -> Result<()> {
    std::thread::Builder::new()
        .name("close-task-view".into())
        .spawn(|| {
            for _ in 0..TASK_VIEW_OPENS_MS / 20 {
                if task_view_is_open() {
                    if let Err(e) = super::sendinput::shortcut(SystemAction::TaskView) {
                        log::warn!("{e}");
                    }
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        })
        .map(drop)
        .map_err(|e| Error::Os {
            api: "close-task-view thread",
            detail: e.to_string(),
        })
}

fn close() {
    let hwnd = HWND(OPEN.load(Ordering::Acquire) as *mut c_void);
    if !hwnd.is_invalid() {
        // SAFETY: posting to a window that is gone already just fails.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// The windows of the app that `hwnd` belongs to, the one used last first.
fn windows_like(hwnd: HWND) -> Vec<HWND> {
    // SAFETY: balanced below, on the same thread. Without COM the program alone decides.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
    let mut all: Vec<HWND> = Vec::new();
    // SAFETY: `collect` gets `all`, which outlives the call.
    let listed = unsafe { EnumWindows(Some(collect), LPARAM(&raw mut all as isize)) };
    if let Err(e) = listed {
        log::warn!("app windows: EnumWindows: {e}");
    }
    let app = app_of(root_owner(hwnd));
    if app.is_some() {
        all.retain(|w| app_of(*w) == app);
    } else {
        all.clear();
    }
    if com {
        // SAFETY: balances the call above; `app_of` keeps no interface.
        unsafe { CoUninitialize() };
    }
    all
}

/// # Safety
/// Called by `EnumWindows` with a pointer to a `Vec<HWND>`.
unsafe extern "system" fn collect(hwnd: HWND, all: LPARAM) -> BOOL {
    if is_app_window(hwnd) {
        // SAFETY: the vector `windows_like` passed, used by nobody else meanwhile.
        unsafe { (*(all.0 as *mut Vec<HWND>)).push(hwnd) };
    }
    BOOL(1)
}

/// A dialog belongs to the app window it was opened from.
fn root_owner(mut hwnd: HWND) -> HWND {
    // SAFETY: plain calls; a window without an owner gives an error.
    while let Ok(owner) = unsafe { GetWindow(hwnd, GW_OWNER) } {
        if owner.is_invalid() {
            break;
        }
        hwnd = owner;
    }
    hwnd
}

/// Whether the user would call this a window: one that Alt+Tab shows too.
fn is_app_window(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: plain calls with valid out pointers of the sizes passed; a stale window gives errors.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
        if ex & WS_EX_APPWINDOW.0 == 0
            && (owned || ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0)
        {
            return false;
        }
        // Hidden by Windows: on another desktop, or a sleeping Store app.
        let _ = DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
    }
    cloaked == 0
        && !["Progman", "WorkerW"].contains(&class(hwnd).as_str())
        && !title(hwnd).is_empty()
}

fn class(hwnd: HWND) -> String {
    let mut name = [0u16; 64];
    // SAFETY: the buffer's length is taken from the slice.
    let len = unsafe { GetClassNameW(hwnd, &mut name) } as usize;
    String::from_utf16_lossy(&name[..len.min(name.len())])
}

/// Whether `front` is Task View (Windows 11, Windows 10). The class names are not documented.
/// **VERIFY** after an update of Windows.
fn is_task_view(front: HWND) -> bool {
    ["XamlExplorerHostIslandWindow", "MultitaskingViewFrame"].contains(&class(front).as_str())
}

fn title(hwnd: HWND) -> String {
    let mut text = [0u16; 256];
    // SAFETY: the buffer's length is taken from the slice.
    let len = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
    String::from_utf16_lossy(&text[..len.min(text.len())])
}

/// What tells the apps apart.
fn app_of(hwnd: HWND) -> Option<String> {
    app_id(hwnd).or_else(|| super::foreground::process_path(hwnd).map(|p| p.to_lowercase()))
}

fn app_id(hwnd: HWND) -> Option<String> {
    // SAFETY: COM is initialized by `windows_like`; the interface and the value are locals.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd).ok()?;
        let value = store.GetValue(&APP_ID).ok()?;
        let id = value.to_string();
        (!id.is_empty()).then_some(id)
    }
}

struct Item {
    hwnd: HWND,
    title: String,
    thumbnail: Option<isize>,
}

struct View {
    items: Vec<Item>,
    grid: Grid,
    selected: usize,
    scale: f32,
    size: SIZE,
    font: Font,
    /// The window in front before this one.
    before: HWND,
    /// This window has been in front, so losing that closes it.
    active: bool,
    /// Where the pointer was at the last message: Windows sends moves that are none.
    pointer: Option<(i32, i32)>,
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

impl Drop for Item {
    fn drop(&mut self) {
        if let Some(t) = self.thumbnail.take() {
            // SAFETY: registered in `show`, released once.
            let _ = unsafe { DwmUnregisterThumbnail(t) };
        }
    }
}

/// Opens the window and runs it until something is picked or it is closed.
fn show(front: HWND, windows: Vec<HWND>) -> Result<()> {
    // SAFETY: plain call; NEAREST always gives a monitor.
    let (area, scale) =
        panel::monitor(unsafe { MonitorFromWindow(front, MONITOR_DEFAULTTONEAREST) });
    let size = SIZE {
        cx: area.right - area.left,
        cy: area.bottom - area.top,
    };
    let hwnd = panel::create(CLASS, Some(proc), WS_EX_TOPMOST | WS_EX_TOOLWINDOW)?;
    let items: Vec<Item> = windows
        .into_iter()
        .map(|w| Item {
            title: title(w),
            // SAFETY: a window of this thread and another top-level window. One that is gone, or
            // that DWM cannot show, stays a tile with its title.
            thumbnail: unsafe { DwmRegisterThumbnail(hwnd, w) }
                .inspect_err(|e| log::info!("app windows: no picture: {e}"))
                .ok(),
            hwnd: w,
        })
        .collect();
    let sizes: Vec<(i32, i32)> = items.iter().map(source_size).collect();
    let px = |v: f32| (v * scale) as i32;
    let grid = arrange(size.cx, size.cy, &sizes, px(GAP), px(LABEL));
    for (item, tile) in items.iter().zip(&grid.tiles) {
        place(item, tile);
    }
    let view = View {
        items,
        grid,
        selected: 0,
        scale,
        size,
        font: Font::new(px(TEXT), false),
        before: front,
        active: false,
        pointer: None,
    };
    VIEW.with(|v| *v.borrow_mut() = Some(view));
    OPEN.store(hwnd.0 as isize, Ordering::Release);
    // SAFETY: plain calls on a window of this thread.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            area.left,
            area.top,
            size.cx,
            size.cy,
            SWP_NOACTIVATE,
        );
        let _ = ShowWindow(hwnd, SW_SHOWNA);
        // Windows lets only the process that got the last input take the foreground. An event of
        // our own that moves nothing makes this process that one. **VERIFY** after a gesture.
        super::sendinput::nudge();
        let _ = SetForegroundWindow(hwnd);
        SetTimer(Some(hwnd), 1, CHECK_MS, None);
    }
    announce(hwnd);
    pump(|_| true);
    VIEW.with(|v| *v.borrow_mut() = None);
    Ok(())
}

fn source_size(item: &Item) -> (i32, i32) {
    if let Some(size) = item
        .thumbnail
        // SAFETY: a registered thumbnail.
        .and_then(|t| unsafe { DwmQueryThumbnailSourceSize(t) }.ok())
        .filter(|s| s.cx > 0 && s.cy > 0)
    {
        return (size.cx, size.cy);
    }
    let mut r = RECT::default();
    // SAFETY: a valid out pointer; a window that is gone leaves it empty.
    let _ = unsafe { GetWindowRect(item.hwnd, &mut r) };
    ((r.right - r.left).max(200), (r.bottom - r.top).max(120))
}

fn place(item: &Item, tile: &Tile) {
    let Some(t) = item.thumbnail else { return };
    let to = DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE,
        rcDestination: rect(tile, 0),
        fVisible: BOOL(1),
        ..Default::default()
    };
    // SAFETY: a registered thumbnail; the properties outlive the call.
    if let Err(e) = unsafe { DwmUpdateThumbnailProperties(t, &to) } {
        log::info!("app windows: no picture: {e}");
    }
}

/// `tile`, larger by `by` on every side.
fn rect(tile: &Tile, by: i32) -> RECT {
    RECT {
        left: tile.x - by,
        top: tile.y - by,
        right: tile.x + tile.w + by,
        bottom: tile.y + tile.h + by,
    }
}

/// The selected window's title is this window's title, which a screen reader reads out.
fn announce(hwnd: HWND) {
    let title = VIEW.with(|v| {
        let v = v.borrow();
        v.as_ref()
            .and_then(|v| Some(v.items.get(v.selected)?.title.clone()))
    });
    if let Some(title) = title {
        // SAFETY: an owned string. It sends this window a message, so nothing is borrowed here.
        let _ = unsafe { SetWindowTextW(hwnd, &HSTRING::from(title)) };
    }
}

fn select(hwnd: HWND, pick: impl FnOnce(&mut View) -> Option<usize>) {
    let changed = VIEW.with(|v| {
        let mut v = v.borrow_mut();
        let Some(v) = v.as_mut() else { return false };
        match pick(v) {
            Some(to) if to != v.selected => {
                v.selected = to;
                true
            }
            _ => false,
        }
    });
    if changed {
        // SAFETY: a window of this thread.
        let _ = unsafe { InvalidateRect(Some(hwnd), None, false) };
        announce(hwnd);
    }
}

/// Brings the window `at` to the front and closes this one.
fn activate(hwnd: HWND, at: Option<usize>) {
    let target = VIEW.with(|v| {
        let v = v.borrow();
        v.as_ref().and_then(|v| Some(v.items.get(at?)?.hwnd))
    });
    // SAFETY: plain calls; a target that is gone by now just fails. This window is in front, so it
    // may pass that on.
    unsafe {
        if let Some(target) = target {
            if IsIconic(target).as_bool() {
                let _ = ShowWindow(target, SW_RESTORE);
            }
            super::sendinput::nudge();
            let _ = SetForegroundWindow(target);
        }
        let _ = DestroyWindow(hwnd);
    }
}

fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: called for WM_PAINT; ended below.
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    VIEW.with(|v| {
        let v = v.borrow();
        let Some(v) = v.as_ref() else { return };
        let px = |n: f32| (n * v.scale) as i32;
        panel::buffered(dc, v.size, |dc| {
            let all = RECT {
                right: v.size.cx,
                bottom: v.size.cy,
                ..Default::default()
            };
            panel::fill(dc, &all, DARK.back);
            for (i, (item, tile)) in v.items.iter().zip(&v.grid.tiles).enumerate() {
                if i == v.selected {
                    panel::fill(dc, &rect(tile, px(6.0)), DARK.accent);
                }
                // Under the picture, which Windows draws on top.
                panel::fill(dc, &rect(tile, 0), DARK.back);
                let wide = (px(160.0) - tile.w).max(0) / 2;
                let mut label = RECT {
                    left: tile.x - wide,
                    top: tile.y + tile.h + px(10.0),
                    right: tile.x + tile.w + wide,
                    bottom: tile.y + tile.h + px(LABEL),
                };
                let color = if i == v.selected {
                    DARK.text
                } else {
                    DARK.faint
                };
                let format = DT_CENTER | DT_SINGLELINE | DT_END_ELLIPSIS;
                panel::text(dc, &item.title, &v.font, color, &mut label, format, false);
            }
        });
    });
    // SAFETY: ends the paint begun above.
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

fn point(lparam: LPARAM) -> (i32, i32) {
    let v = lparam.0 as u32;
    (
        i32::from(v as u16 as i16),
        i32::from((v >> 16) as u16 as i16),
    )
}

/// # Safety
/// Called by Windows with a valid window handle.
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let tile =
        |(x, y): (i32, i32)| VIEW.with(|v| v.borrow().as_ref().and_then(|v| v.grid.at(x, y)));
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_SETCURSOR => {
            panel::show_cursor(IDC_ARROW);
            return LRESULT(1);
        }
        WM_MOUSEMOVE => {
            let at = point(lparam);
            select(hwnd, |v| {
                let moved = v.pointer.replace(at).is_some_and(|before| before != at);
                moved.then(|| v.grid.at(at.0, at.1)).flatten()
            });
        }
        WM_LBUTTONUP => activate(hwnd, tile(point(lparam))),
        WM_KEYDOWN => {
            let step = match wparam.0 {
                0x25 => Step::Left,
                0x26 => Step::Up,
                0x27 | 0x09 => Step::Right,
                0x28 => Step::Down,
                0x0D | 0x20 => {
                    let at = VIEW.with(|v| v.borrow().as_ref().map(|v| v.selected));
                    activate(hwnd, at);
                    return LRESULT(0);
                }
                0x1B => {
                    activate(hwnd, None);
                    return LRESULT(0);
                }
                _ => return LRESULT(0),
            };
            select(hwnd, |v| Some(v.grid.step(v.selected, step)));
        }
        WM_ACTIVATE => {
            let active = wparam.0 as u32 & 0xFFFF != WA_INACTIVE;
            let lost = VIEW.with(|v| {
                // Not while it is being drawn or taken down: then there is nothing to note.
                let Ok(mut v) = v.try_borrow_mut() else {
                    return false;
                };
                let Some(v) = v.as_mut() else { return false };
                let lost = v.active && !active;
                v.active |= active;
                lost
            });
            if lost {
                close();
            }
        }
        WM_TIMER => {
            // SAFETY: takes nothing.
            let front = unsafe { GetForegroundWindow() };
            let elsewhere = VIEW.with(|v| {
                v.borrow()
                    .as_ref()
                    .is_some_and(|v| front != hwnd && front != v.before)
            });
            if elsewhere {
                close();
            }
        }
        // SAFETY: forwards the message Windows gave us; ends the loop on WM_DESTROY.
        _ => return unsafe { quit_on_destroy(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        SetWindowLongPtrW, WindowFromPoint, GWL_STYLE, WINDOW_EX_STYLE, WS_OVERLAPPEDWINDOW,
        WS_VISIBLE,
    };

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let begun = Instant::now();
        while !done() {
            assert!(begun.elapsed() < Duration::from_secs(10), "{what}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    /// A window of this program with a title, on a thread of its own.
    fn app_window(
        title: &'static str,
        at: (i32, i32, i32, i32),
    ) -> super::super::window_thread::WindowThread {
        super::super::window_thread::WindowThread::spawn("test-window", move |ready| {
            let hwnd =
                panel::create("MacPadify.Test", Some(quit_on_destroy), WINDOW_EX_STYLE(0)).unwrap();
            // SAFETY: plain calls on a window of this thread.
            unsafe {
                let style = (WS_OVERLAPPEDWINDOW | WS_VISIBLE).0;
                SetWindowLongPtrW(hwnd, GWL_STYLE, style as _);
                let _ = SetWindowTextW(hwnd, &HSTRING::from(title));
                let _ = SetWindowPos(hwnd, None, at.0, at.1, at.2, at.3, SWP_NOACTIVATE);
            }
            ready.ok(hwnd);
            pump(|_| true);
        })
        .unwrap()
    }

    /// The whole way on a real desktop: finds the windows of this program and no others, shows
    /// them, and brings the picked one to the front.
    #[test]
    fn the_windows_of_an_app_are_shown_and_one_is_picked() {
        let _desktop = panel::desktop();
        let mine = [
            app_window("Letter", (40, 40, 700, 480)),
            app_window("Budget 2026", (200, 120, 480, 520)),
            app_window("Holiday pictures", (320, 60, 600, 360)),
        ];
        std::thread::sleep(Duration::from_millis(500));
        // SAFETY: a window of this process.
        unsafe {
            super::super::sendinput::nudge();
            let _ = SetForegroundWindow(mine[0].hwnd());
        }
        let found = windows_like(mine[0].hwnd());
        for w in &mine {
            assert!(found.contains(&w.hwnd()));
        }
        let own = super::super::foreground::process_path(mine[0].hwnd());
        for w in &found {
            assert_eq!(super::super::foreground::process_path(*w), own);
        }

        let front = mine[0].hwnd().0 as isize;
        let shown: Vec<isize> = mine.iter().map(|w| w.hwnd().0 as isize).collect();
        let run = |keys: &'static [usize]| {
            let shown = shown.clone();
            let open = std::thread::spawn(move || {
                let as_window = |w: isize| HWND(w as *mut c_void);
                let list = shown.iter().map(|w| as_window(*w)).collect();
                show(as_window(front), list).unwrap();
                OPEN.store(0, Ordering::Release);
            });
            wait("it opens", || OPEN.load(Ordering::Acquire) != 0);
            std::thread::sleep(Duration::from_millis(700));
            panel::save_screen("app-windows");
            let hwnd = HWND(OPEN.load(Ordering::Acquire) as *mut c_void);
            assert_eq!(title(hwnd), "Letter", "what a screen reader reads");
            // SAFETY: a plain call with a valid out pointer.
            let on_top = unsafe {
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).unwrap();
                WindowFromPoint(POINT {
                    x: (r.left + r.right) / 2,
                    y: (r.top + r.bottom) / 2,
                })
            };
            assert_eq!(on_top, hwnd, "nothing covers it");
            for key in keys {
                // SAFETY: a window of this process.
                unsafe { PostMessageW(Some(hwnd), WM_KEYDOWN, WPARAM(*key), LPARAM(0)) }.unwrap();
            }
            wait("it closes", || open.is_finished());
            open.join().unwrap();
        };
        run(&[0x27, 0x0D]);
        // SAFETY: takes nothing.
        let now = || unsafe { GetForegroundWindow() };
        wait("the second window comes to the front", || {
            now() == mine[1].hwnd()
        });
        run(&[0x1B]);
    }
}
