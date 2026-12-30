//! What the two windows the agent draws itself share: the windows of an app side by side
//! (`app_windows.rs`) and the small Look up window (`lookup_popup.rs`). Plain GDI, so the agent needs no
//! UI toolkit for them.

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, POINT, RECT, SIZE};
use windows::Win32::Graphics::Gdi::{
    BitBlt, CreateCompatibleBitmap, CreateCompatibleDC, CreateFontW, CreateSolidBrush, DeleteDC,
    DeleteObject, DrawTextW, FillRect, GetMonitorInfoW, MonitorFromPoint, SelectObject, SetBkMode,
    SetTextColor, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DRAW_TEXT_FORMAT,
    DT_CALCRECT, DT_NOPREFIX, HBRUSH, HDC, HFONT, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    OUT_DEFAULT_PRECIS, SRCCOPY, TRANSPARENT,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    LoadCursorW, SetCursor, SetWindowLongPtrW, GWL_EXSTYLE, GWL_STYLE, HCURSOR, WINDOW_EX_STYLE,
    WNDPROC, WS_POPUP,
};

use super::window_thread::create_window;
use crate::Result;

/// The colours of one window.
#[derive(Clone, Copy)]
pub struct Colors {
    /// Behind everything.
    pub back: COLORREF,
    /// What is read first.
    pub text: COLORREF,
    /// What matters less.
    pub faint: COLORREF,
    /// Around a window, so that it stands out from one of the same colour.
    pub edge: COLORREF,
    /// Links and the selection.
    pub accent: COLORREF,
}

const fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | (g << 8) | (b << 16))
}

/// White on dark.
pub const DARK: Colors = Colors {
    back: rgb(32, 32, 32),
    text: rgb(255, 255, 255),
    faint: rgb(176, 176, 176),
    edge: rgb(80, 80, 80),
    accent: rgb(96, 205, 255),
};

/// Black on light.
pub const LIGHT: Colors = Colors {
    back: rgb(249, 249, 249),
    text: rgb(26, 26, 26),
    faint: rgb(96, 96, 96),
    edge: rgb(200, 200, 200),
    accent: rgb(0, 95, 184),
};

/// The colours apps use now (Settings, Personalization, Colours).
pub fn app_colors() -> Colors {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";
    match super::registry::read_dword(KEY, "AppsUseLightTheme") {
        Ok(Some(0)) => DARK,
        _ => LIGHT,
    }
}

/// Creates a hidden window without a frame.
pub fn create(class: &str, wndproc: WNDPROC, ex_style: WINDOW_EX_STYLE) -> Result<HWND> {
    let hwnd = create_window(class, wndproc, false)?;
    // SAFETY: a window of this thread that is not shown yet.
    unsafe {
        SetWindowLongPtrW(hwnd, GWL_STYLE, WS_POPUP.0 as _);
        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex_style.0 as _);
    }
    Ok(hwnd)
}

/// The monitor at `at`: its area without the taskbar, and its scale (1.0 = 96 dpi).
pub fn monitor_at(at: POINT) -> (RECT, f32) {
    // SAFETY: plain call; NEAREST always gives a monitor.
    monitor(unsafe { MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST) })
}

/// See [`monitor_at`].
pub fn monitor(monitor: HMONITOR) -> (RECT, f32) {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut x, mut y) = (96u32, 96u32);
    // SAFETY: valid out pointers for the duration of the calls. On failure the defaults stay.
    unsafe {
        let _ = GetMonitorInfoW(monitor, &mut info);
        let _ = GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    (info.rcWork, x as f32 / 96.0)
}

/// Shows the arrow (or `cursor`) over a window whose class has none.
pub fn show_cursor(cursor: PCWSTR) {
    // SAFETY: a cursor of the system, which is shared and never freed.
    unsafe {
        let cursor: Option<HCURSOR> = LoadCursorW(None, cursor).ok();
        SetCursor(cursor);
    }
}

/// A font that is freed with this value.
pub struct Font(HFONT);

impl Font {
    /// The font of Windows' own windows, `px` high. Windows takes the characters it lacks (Chinese,
    /// Japanese) from other fonts.
    pub fn new(px: i32, bold: bool) -> Font {
        // SAFETY: the name is an owned string that outlives the call.
        Font(unsafe {
            CreateFontW(
                -px,
                0,
                0,
                0,
                if bold { 600 } else { 400 },
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                0,
                &HSTRING::from("Segoe UI"),
            )
        })
    }
}

impl Drop for Font {
    fn drop(&mut self) {
        // SAFETY: created above, and selected into no device context any more (`text`).
        let _ = unsafe { DeleteObject(self.0.into()) };
    }
}

/// Draws `text` into `rect`, or with `measure` only makes `rect` as large as the text needs.
pub fn text(
    dc: HDC,
    text: &str,
    font: &Font,
    color: COLORREF,
    rect: &mut RECT,
    format: DRAW_TEXT_FORMAT,
    measure: bool,
) {
    let mut units: Vec<u16> = text.encode_utf16().collect();
    if units.is_empty() {
        return;
    }
    let format = format | DT_NOPREFIX;
    let format = if measure {
        format | DT_CALCRECT
    } else {
        format
    };
    // SAFETY: a live device context and font; the text and the rectangle outlive the calls.
    unsafe {
        let old = SelectObject(dc, font.0.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        DrawTextW(dc, &mut units, rect, format);
        SelectObject(dc, old);
    }
}

/// Fills `rect` with one colour.
pub fn fill(dc: HDC, rect: &RECT, color: COLORREF) {
    // SAFETY: a live device context; the brush is freed after its only use.
    unsafe {
        let brush: HBRUSH = CreateSolidBrush(color);
        FillRect(dc, rect, brush);
        let _ = DeleteObject(brush.into());
    }
}

/// Runs `draw` on a picture of `size` and puts it on `dc` in one go, so nothing flickers.
pub fn buffered(dc: HDC, size: SIZE, draw: impl FnOnce(HDC)) {
    // SAFETY: the objects are created here, deselected before they are freed, and freed once.
    unsafe {
        let mem = CreateCompatibleDC(Some(dc));
        let bitmap = CreateCompatibleBitmap(dc, size.cx, size.cy);
        let old = SelectObject(mem, bitmap.into());
        draw(mem);
        let _ = BitBlt(dc, 0, 0, size.cx, size.cy, Some(mem), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
    }
}

/// Held by a test that looks at the window in front: there is one desktop for all of them.
#[cfg(test)]
pub fn desktop() -> std::sync::MutexGuard<'static, ()> {
    static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
    DESKTOP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Saves what is on the screen to `target/pictures/<name>.bmp`, for a look at it after a run on CI.
#[cfg(test)]
pub fn save_screen(name: &str) {
    use windows::Win32::Graphics::Gdi::{
        GetDC, GetDIBits, ReleaseDC, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};
    // SAFETY: as in `buffered`; the buffer holds 4 bytes for each of w × h pixels.
    let (w, h, pixels) = unsafe {
        let (w, h) = (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN));
        let screen = GetDC(None);
        let mem = CreateCompatibleDC(Some(screen));
        let bitmap = CreateCompatibleBitmap(screen, w, h);
        let old = SelectObject(mem, bitmap.into());
        let _ = BitBlt(mem, 0, 0, w, h, Some(screen), 0, 0, SRCCOPY);
        SelectObject(mem, old);
        let mut info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: h,
                biPlanes: 1,
                biBitCount: 32,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        GetDIBits(
            mem,
            bitmap,
            0,
            h as u32,
            Some(pixels.as_mut_ptr().cast()),
            &mut info,
            DIB_RGB_COLORS,
        );
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(mem);
        ReleaseDC(None, screen);
        (w, h, pixels)
    };
    let mut file = Vec::with_capacity(pixels.len() + 54);
    file.extend(b"BM");
    for v in [54 + pixels.len() as u32, 0, 54, 40, w as u32, h as u32] {
        file.extend(v.to_le_bytes());
    }
    file.extend([1, 0, 32, 0]);
    file.extend([0; 24]);
    file.extend(pixels);
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../target/pictures");
    std::fs::create_dir_all(folder).unwrap();
    std::fs::write(format!("{folder}/{name}.bmp"), file).unwrap();
}
