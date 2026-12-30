//! The small window that Look up opens beside the word: its meanings from Wiktionary, and a link to
//! a web search. docs/WINDOWS_INTEGRATION.md §2.
//!
//! It never takes the focus, so typing goes on in the app. A click elsewhere, Esc or another window
//! closes it. The word is the user's text: it is sent to the dictionary and never logged.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::mpsc;

use mp_i18n::t;
use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, GetDC, InvalidateRect, ReleaseDC, DT_END_ELLIPSIS, DT_LEFT, DT_RIGHT,
    DT_SINGLELINE, DT_WORDBREAK, HDC, PAINTSTRUCT,
};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest, WinHttpQueryHeaders,
    WinHttpReadData, WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
use windows::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetCursorPos, GetForegroundWindow, GetWindowRect, PostMessageW, SetTimer,
    SetWindowPos, SetWindowTextW, ShowWindow, EVENT_SYSTEM_ALERT, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, MA_NOACTIVATE, OBJID_WINDOW, SWP_NOACTIVATE, SW_SHOWNA, WM_CLOSE, WM_ERASEBKGND,
    WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_PAINT, WM_SETCURSOR, WM_TIMER, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
};

use super::panel::{self, Colors, Font};
use super::token::os_error;
use super::window_thread::{pump, quit_on_destroy};
use crate::lookup::{dictionary_path, in_lower_case, senses, web_address, Sense, HOST};
use crate::tiles::Tile;
use crate::Result;

const CLASS: &str = "MacPadify.LookUp";
/// Pixels at 100 %.
const WIDTH: f32 = 360.0;
const PAD: f32 = 16.0;
/// Between the pointer and the window, so that the word stays in view.
const AWAY: f32 = 20.0;
/// How often clicks elsewhere and the answer are looked for.
const CHECK_MS: u32 = 30;
/// Longest wait for each step of the request.
const TIMEOUT_MS: i32 = 6000;
/// Longest answer read. The longest entries have a few hundred kilobytes.
const MAX_ANSWER: usize = 4 << 20;

/// What the dictionary said.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// At least one meaning.
    Found(Vec<Sense>),
    /// It has no such word.
    Unknown,
    /// It could not be asked.
    Offline,
}

/// The window while it is open.
static OPEN: AtomicIsize = AtomicIsize::new(0);

/// Closes the window if it is open.
pub fn close() {
    let hwnd = HWND(OPEN.load(Ordering::Acquire) as *mut c_void);
    if !hwnd.is_invalid() {
        // SAFETY: posting to a window that is gone already just fails.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
}

/// Asks the dictionary for `term`.
pub fn ask(term: &str) -> Answer {
    let language = super::shell::ui_language();
    let language = language.split('-').next().unwrap_or_default();
    let mut offline = false;
    for word in [Some(term.to_owned()), in_lower_case(term)]
        .into_iter()
        .flatten()
    {
        match get(HOST, 443, true, &dictionary_path(&word)) {
            Ok(Some(json)) => {
                let found = senses(&json, language);
                if !found.is_empty() {
                    return Answer::Found(found);
                }
            }
            Ok(None) => {}
            Err(e) => {
                log::info!("look up: the dictionary cannot be asked: {e}");
                offline = true;
            }
        }
    }
    if offline {
        Answer::Offline
    } else {
        Answer::Unknown
    }
}

/// A handle of WinHTTP, closed when dropped.
struct Handle(*mut c_void);

impl Handle {
    fn new(api: &'static str, raw: *mut c_void) -> Result<Handle> {
        if raw.is_null() {
            return Err(os_error(api, &windows::core::Error::from_thread()));
        }
        Ok(Handle(raw))
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: opened by `get`, closed once.
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}

/// The body of `path`, or `None` when the server has no such page. Errors do not name the path.
fn get(host: &str, port: u16, secure: bool, path: &str) -> Result<Option<String>> {
    let agent = HSTRING::from(concat!("MacPadify/", env!("CARGO_PKG_VERSION")));
    let none = PCWSTR::null();
    let flags = if secure {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    // SAFETY: every string outlives its call, every handle is live until the end of the function
    // and dropped in the reverse order, and the out pointers are locals of the sizes passed.
    unsafe {
        let session = Handle::new(
            "WinHttpOpen",
            WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, none, none, 0),
        )?;
        WinHttpSetTimeouts(session.0, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS, TIMEOUT_MS)
            .map_err(|e| os_error("WinHttpSetTimeouts", &e))?;
        let connection = Handle::new(
            "WinHttpConnect",
            WinHttpConnect(session.0, &HSTRING::from(host), port, 0),
        )?;
        let request = Handle::new(
            "WinHttpOpenRequest",
            WinHttpOpenRequest(
                connection.0,
                w!("GET"),
                &HSTRING::from(path),
                none,
                none,
                std::ptr::null(),
                flags,
            ),
        )?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0)
            .map_err(|e| os_error("WinHttpSendRequest", &e))?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut())
            .map_err(|e| os_error("WinHttpReceiveResponse", &e))?;
        let (mut status, mut size) = (0u32, 4u32);
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            none,
            Some((&raw mut status).cast()),
            &mut size,
            std::ptr::null_mut(),
        )
        .map_err(|e| os_error("WinHttpQueryHeaders", &e))?;
        match status {
            200 => {}
            404 => return Ok(None),
            other => {
                return Err(crate::Error::Os {
                    api: "dictionary",
                    detail: format!("status {other}"),
                })
            }
        }
        let mut body = Vec::new();
        let mut part = vec![0u8; 16 << 10];
        while body.len() < MAX_ANSWER {
            let mut read = 0u32;
            WinHttpReadData(
                request.0,
                part.as_mut_ptr().cast(),
                part.len() as u32,
                &mut read,
            )
            .map_err(|e| os_error("WinHttpReadData", &e))?;
            if read == 0 {
                break;
            }
            body.extend_from_slice(&part[..read as usize]);
        }
        Ok(Some(String::from_utf8_lossy(&body).into_owned()))
    }
}

struct View {
    term: String,
    answer: Option<Answer>,
    waiting: mpsc::Receiver<Answer>,
    at: POINT,
    area: RECT,
    scale: f32,
    size: SIZE,
    colors: Colors,
    title: Font,
    body: Font,
    small: Font,
    /// Where the link is.
    link: Tile,
    /// The window in front when this one opened.
    front: HWND,
}

thread_local! {
    static VIEW: RefCell<Option<View>> = const { RefCell::new(None) };
}

/// Opens the window for `term` beside `at` and runs it until it is closed. `ask` runs on a thread of
/// its own meanwhile.
pub fn show(
    at: POINT,
    term: String,
    ask: impl FnOnce(&str) -> Answer + Send + 'static,
) -> Result<()> {
    let (tx, waiting) = mpsc::channel();
    let asked = term.clone();
    std::thread::Builder::new()
        .name("dictionary".into())
        .spawn(move || {
            // Nobody waits any more when the window is closed by now.
            let _ = tx.send(ask(&asked));
        })
        .map_err(|e| crate::Error::Os {
            api: "dictionary thread",
            detail: e.to_string(),
        })?;
    let hwnd = panel::create(
        CLASS,
        Some(proc),
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
    )?;
    let (area, scale) = panel::monitor_at(at);
    let px = |v: f32| (v * scale) as i32;
    let view = View {
        term,
        answer: None,
        waiting,
        at,
        area,
        scale,
        size: SIZE::default(),
        colors: panel::app_colors(),
        title: Font::new(px(20.0), true),
        body: Font::new(px(14.0), false),
        small: Font::new(px(12.0), false),
        link: Tile::default(),
        // SAFETY: takes nothing.
        front: unsafe { GetForegroundWindow() },
    };
    VIEW.with(|v| *v.borrow_mut() = Some(view));
    OPEN.store(hwnd.0 as isize, Ordering::Release);
    // SAFETY: plain calls on a window of this thread; the attribute outlives its call. Windows 10
    // has no round corners and says so.
    unsafe {
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&raw const round).cast(),
            4,
        );
        // Presses from before this window do not close it.
        for key in CLOSING_KEYS {
            GetAsyncKeyState(key);
        }
        SetTimer(Some(hwnd), 1, CHECK_MS, None);
    }
    refresh(hwnd);
    // SAFETY: as above.
    let _ = unsafe { ShowWindow(hwnd, SW_SHOWNA) };
    pump(|_| true);
    OPEN.store(0, Ordering::Release);
    VIEW.with(|v| *v.borrow_mut() = None);
    Ok(())
}

/// The mouse buttons and Esc.
const CLOSING_KEYS: [i32; 4] = [0x01, 0x02, 0x04, 0x1B];

/// Fits the window to what it says now.
fn refresh(hwnd: HWND) {
    let place = VIEW.with(|v| {
        let mut v = v.borrow_mut();
        let v = v.as_mut()?;
        // SAFETY: a device context of this window, released below.
        let dc = unsafe { GetDC(Some(hwnd)) };
        v.size = SIZE {
            cx: ((WIDTH * v.scale) as i32).min(v.area.right - v.area.left),
            cy: 0,
        };
        v.size.cy = draw(v, dc, true);
        // SAFETY: got above.
        unsafe { ReleaseDC(Some(hwnd), dc) };
        let away = (AWAY * v.scale) as i32;
        let below = v.at.y + away;
        let y = if below + v.size.cy <= v.area.bottom {
            below
        } else {
            v.at.y - away - v.size.cy
        };
        let x = v.at.x - v.size.cx / 2;
        Some((
            x.min(v.area.right - v.size.cx).max(v.area.left),
            y.min(v.area.bottom - v.size.cy).max(v.area.top),
            v.size,
            spoken(v),
        ))
    });
    let Some((x, y, size, spoken)) = place else {
        return;
    };
    // SAFETY: a window of this thread; the string is owned. These send it messages, so nothing is
    // borrowed here. The event makes a screen reader read the title, which has the whole text.
    unsafe {
        let _ = SetWindowTextW(hwnd, &HSTRING::from(spoken));
        let _ = SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            x,
            y,
            size.cx,
            size.cy,
            SWP_NOACTIVATE,
        );
        let _ = InvalidateRect(Some(hwnd), None, false);
        NotifyWinEvent(EVENT_SYSTEM_ALERT, hwnd, OBJID_WINDOW.0, 0);
    }
}

/// What stands in for the meanings while there are none.
fn note(answer: &Option<Answer>) -> Option<&'static str> {
    match answer {
        None => Some(t("Looking it up…")),
        Some(Answer::Unknown) => Some(t("No definition found.")),
        Some(Answer::Offline) => Some(t("The dictionary cannot be reached.")),
        Some(Answer::Found(_)) => None,
    }
}

fn spoken(v: &View) -> String {
    let mut out = v.term.clone();
    if let Some(note) = note(&v.answer) {
        out = format!("{out}. {note}");
    }
    if let Some(Answer::Found(all)) = &v.answer {
        for s in all {
            out.push_str(&format!(". {}: {}", s.part, s.meaning));
        }
    }
    out
}

/// Draws everything, or with `measure` nothing, and returns the height it takes.
fn draw(v: &mut View, dc: HDC, measure: bool) -> i32 {
    let px = |n: f32| (n * v.scale) as i32;
    let (left, right) = (px(PAD), v.size.cx - px(PAD));
    let mut y = px(PAD) - px(4.0);
    let mut line = |text: &str, font: &Font, color, format, gap: f32| {
        let mut r = RECT {
            left,
            top: y,
            right,
            bottom: y,
        };
        panel::text(dc, text, font, color, &mut r, format, true);
        // Measuring one line makes it as wide as its text.
        r.right = right;
        if !measure {
            panel::text(dc, text, font, color, &mut r, format, false);
        }
        y = r.bottom + px(gap);
    };
    let one = DT_LEFT | DT_SINGLELINE | DT_END_ELLIPSIS;
    let wrapped = DT_LEFT | DT_WORDBREAK;
    let c = v.colors;
    line(&v.term, &v.title, c.text, one, 6.0);
    if let Some(note) = note(&v.answer) {
        line(note, &v.body, c.faint, wrapped, 8.0);
    }
    if let Some(Answer::Found(all)) = &v.answer {
        let mut last = "";
        for s in all {
            if s.part != last {
                line(&s.part, &v.small, c.faint, one, 2.0);
                last = &s.part;
            }
            line(&s.meaning, &v.body, c.text, wrapped, 8.0);
        }
    }
    y += px(2.0);
    let search = t("Search the web");
    let mut link = RECT {
        left,
        top: y,
        right,
        bottom: y,
    };
    panel::text(dc, search, &v.body, c.accent, &mut link, one, true);
    if !measure {
        panel::text(dc, search, &v.body, c.accent, &mut link, one, false);
        let mut source = RECT {
            left: link.right,
            right,
            ..link
        };
        let format = DT_RIGHT | DT_SINGLELINE;
        panel::text(
            dc,
            "Wiktionary",
            &v.small,
            c.faint,
            &mut source,
            format,
            false,
        );
    }
    v.link = Tile {
        x: link.left,
        y: link.top,
        w: link.right - link.left,
        h: link.bottom - link.top,
    };
    link.bottom + px(PAD) - px(2.0)
}

fn paint(hwnd: HWND) {
    let mut ps = PAINTSTRUCT::default();
    // SAFETY: called for WM_PAINT; ended below.
    let dc = unsafe { BeginPaint(hwnd, &mut ps) };
    VIEW.with(|v| {
        let mut v = v.borrow_mut();
        let Some(v) = v.as_mut() else { return };
        panel::buffered(dc, v.size, |dc| {
            let all = RECT {
                right: v.size.cx,
                bottom: v.size.cy,
                ..Default::default()
            };
            panel::fill(dc, &all, v.colors.edge);
            let inside = RECT {
                left: 1,
                top: 1,
                right: all.right - 1,
                bottom: all.bottom - 1,
            };
            panel::fill(dc, &inside, v.colors.back);
            draw(v, dc, false);
        });
    });
    // SAFETY: ends the paint begun above.
    let _ = unsafe { EndPaint(hwnd, &ps) };
}

/// Whether the pointer is over the link.
fn over_link(hwnd: HWND) -> bool {
    let (mut at, mut r) = (POINT::default(), RECT::default());
    // SAFETY: valid out pointers.
    let read = unsafe { GetCursorPos(&mut at).and_then(|()| GetWindowRect(hwnd, &mut r)) };
    read.is_ok()
        && VIEW.with(|v| {
            v.borrow()
                .as_ref()
                .is_some_and(|v| v.link.contains(at.x - r.left, at.y - r.top))
        })
}

/// Whether the user turned to something else.
fn dismissed(hwnd: HWND) -> bool {
    let mut pressed = [false; CLOSING_KEYS.len()];
    let (mut at, mut r) = (POINT::default(), RECT::default());
    // SAFETY: plain calls with valid out pointers.
    let front = unsafe {
        for (key, pressed) in CLOSING_KEYS.iter().zip(&mut pressed) {
            // Down now, or pressed since the last call.
            *pressed = GetAsyncKeyState(*key) as u16 & 0x8001 != 0;
        }
        let _ = GetCursorPos(&mut at);
        let _ = GetWindowRect(hwnd, &mut r);
        GetForegroundWindow()
    };
    let inside = (r.left..r.right).contains(&at.x) && (r.top..r.bottom).contains(&at.y);
    let [buttons @ .., esc] = pressed;
    let elsewhere = VIEW.with(|v| v.borrow().as_ref().is_some_and(|v| v.front != front));
    esc || elsewhere || (!inside && buttons.contains(&true))
}

/// # Safety
/// Called by Windows with a valid window handle.
unsafe extern "system" fn proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_PAINT => paint(hwnd),
        WM_ERASEBKGND => return LRESULT(1),
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            panel::show_cursor(if over_link(hwnd) { IDC_HAND } else { IDC_ARROW });
            return LRESULT(1);
        }
        WM_LBUTTONUP if over_link(hwnd) => {
            let term = VIEW.with(|v| v.borrow().as_ref().map(|v| v.term.clone()));
            if let Some(Err(e)) = term.map(|t| super::sendinput::launch(&web_address(&t), &[])) {
                // The full message would contain the address, and with it the word.
                log::warn!(
                    "look up: the browser did not open: {}",
                    super::lookup::error_kind(&e)
                );
            }
            // SAFETY: a window of this thread.
            let _ = unsafe { DestroyWindow(hwnd) };
        }
        WM_TIMER => {
            if dismissed(hwnd) {
                // SAFETY: a window of this thread.
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            let news = VIEW.with(|v| {
                let mut v = v.borrow_mut();
                let Some(v) = v.as_mut() else { return false };
                let news = v.waiting.try_recv().ok();
                let any = news.is_some();
                v.answer = news.or(v.answer.take());
                any
            });
            if news {
                refresh(hwnd);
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
    use std::io::{Read, Write};
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowTextW, WindowFromPoint};

    /// Answers one request with `reply` and returns the first line of it.
    fn server(reply: String) -> (u16, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let served = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut part = [0u8; 512];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = stream.read(&mut part).unwrap();
                assert!(n > 0);
                request.extend_from_slice(&part[..n]);
            }
            stream.write_all(reply.as_bytes()).unwrap();
            String::from_utf8(request).unwrap()
        });
        (port, served)
    }

    #[test]
    fn the_page_is_read_whole_and_a_missing_one_is_no_error() {
        let long = "é".repeat(40_000);
        let reply = |status: &str, body: &str| {
            let len = body.len();
            format!("HTTP/1.1 {status}\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n{body}")
        };
        let (port, served) = server(reply("200 OK", &long));
        let got = get("127.0.0.1", port, false, "/a/%C3%A9_b").unwrap();
        assert_eq!(got.as_deref(), Some(long.as_str()));
        let request = served.join().unwrap();
        assert!(
            request.starts_with("GET /a/%C3%A9_b HTTP/1.1\r\n"),
            "{request}"
        );
        assert!(request.contains("User-Agent: MacPadify/"), "{request}");

        let (port, served) = server(reply("404 Not Found", "{}"));
        assert_eq!(get("127.0.0.1", port, false, "/x").unwrap(), None);
        served.join().unwrap();
        let (port, served) = server(reply("503 Busy", ""));
        assert!(get("127.0.0.1", port, false, "/x").is_err());
        served.join().unwrap();
    }

    fn text_of(hwnd: HWND) -> String {
        let mut text = [0u16; 2048];
        // SAFETY: the buffer's length is taken from the slice.
        let len = unsafe { GetWindowTextW(hwnd, &mut text) } as usize;
        String::from_utf16_lossy(&text[..len])
    }

    fn wait(what: &str, mut done: impl FnMut() -> bool) {
        let begun = Instant::now();
        while !done() {
            assert!(begun.elapsed() < Duration::from_secs(30), "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Opens on a real desktop without taking the focus, shows what the dictionary says, and
    /// closes. The first word goes to the real dictionary, whose answer is only looked at in the
    /// picture: a test must not fail because a website is down.
    #[test]
    fn the_window_shows_the_answer_and_keeps_the_focus() {
        let _desktop = panel::desktop();
        let found = Answer::Found(vec![Sense {
            part: "Noun".into(),
            meaning: "A lucky find. ".repeat(12),
        }]);
        type Ask = Box<dyn FnOnce(&str) -> Answer + Send>;
        let cases: [(&str, Ask, &str); 4] = [
            ("serendipity", Box::new(ask), ""),
            ("found", Box::new(move |_| found), "Noun: A lucky find."),
            ("unknown", Box::new(|_| Answer::Unknown), "No definition"),
            (
                "offline",
                Box::new(|_| Answer::Offline),
                "cannot be reached",
            ),
        ];
        for (word, ask, want) in cases {
            // SAFETY: takes nothing.
            let front = unsafe { GetForegroundWindow() }.0 as isize;
            let open = std::thread::spawn(move || {
                show(POINT { x: 500, y: 200 }, word.to_owned(), ask).unwrap();
            });
            wait("it opens", || OPEN.load(Ordering::Acquire) != 0);
            let hwnd = HWND(OPEN.load(Ordering::Acquire) as *mut c_void);
            wait("the answer is shown", || {
                let text = text_of(hwnd);
                text.starts_with(word) && !text.contains("Looking") && text.contains(want)
            });
            std::thread::sleep(Duration::from_millis(300));
            panel::save_screen(&format!("look-up-{word}"));
            println!("{}", text_of(hwnd));
            // SAFETY: a plain call with valid out pointers.
            let on_top = unsafe {
                let mut r = RECT::default();
                GetWindowRect(hwnd, &mut r).unwrap();
                WindowFromPoint(POINT {
                    x: (r.left + r.right) / 2,
                    y: (r.top + r.bottom) / 2,
                })
            };
            assert_eq!(on_top, hwnd, "nothing covers it");
            // SAFETY: takes nothing.
            assert_eq!(unsafe { GetForegroundWindow() }.0 as isize, front);
            close();
            wait("it closes", || open.is_finished());
            open.join().unwrap();
        }
    }
}
