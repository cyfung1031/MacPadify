//! Passes a swipe on to Windows as touches, so that its desktops move with the fingers
//! (`crate::desktop_swipe`). WINDOWS_INTEGRATION.md §2.
//!
//! Windows 11 changes the desktop for four fingers on a touch screen, with the animation of the
//! touchpad. The touch device is made for one swipe and removed after it: while there is one, Windows
//! tells programs that this is a touch computer. No program sees the touches, the pointer stays where
//! it is and is back with the next movement (all measured on Windows 11 25H2, see `e2e/`).

use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use mp_config::{Shell, SystemAction};
use mp_core::DesktopSwipe;
use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::Controls::{
    CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
    POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
};
use windows::Win32::UI::Input::Pointer::{
    InjectSyntheticPointerInput, POINTER_FLAGS, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
    POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_INFO, POINTER_TOUCH_INFO,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, PT_TOUCH, SM_CXSCREEN, SM_CYSCREEN, TOUCH_MASK_CONTACTAREA,
};

use super::token::os_error;
use super::{registry, sendinput, shell};
use crate::desktop_swipe::{run, Desktops, Stage};
use crate::{Error, Result};

const FINGERS: usize = 4;
/// Where the leftmost touch goes down, in widths of the screen: on the side the swipe comes from.
const FROM_RIGHT: f32 = 0.62;
const FROM_LEFT: f32 = 0.2;
/// Between two touches, in widths.
const APART: f32 = 0.05;
/// How far down, in heights: above the taskbar.
const DOWN: f32 = 0.7;

const DESKTOPS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\VirtualDesktops";

/// The thread that does the swipes, started with the first one.
static WORKER: Mutex<Option<(Sender<DesktopSwipe>, JoinHandle<()>)>> = Mutex::new(None);

/// Longest [`finish`] waits. The way back takes about 60 ms, and to see the desktop change up to 400.
const FINISH: Duration = Duration::from_millis(600);
/// How long the desktops may still glide after the touches lifted.
const GLIDE: Duration = Duration::from_millis(500);
/// When the last touches lifted.
static LIFTED: Mutex<Option<Instant>> = Mutex::new(None);

/// Does one step. Returns at once.
pub fn step(step: DesktopSwipe) -> Result<()> {
    let mut worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some((steps, _)) = &*worker {
        if steps.send(step).is_ok() {
            return Ok(());
        }
    }
    if !matches!(step, DesktopSwipe::Begin { .. }) {
        return Ok(());
    }
    let (send, steps) = channel();
    let thread = std::thread::Builder::new()
        .name("desktop-swipe".into())
        .spawn(move || run(&mut Touches::new(), &steps))
        .map_err(|e| Error::Os {
            api: "desktop-swipe thread",
            detail: e.to_string(),
        })?;
    let _ = send.send(step);
    *worker = Some((send, thread));
    Ok(())
}

/// Ends the swipe in progress, and waits for the desktop to come to rest. Before the process ends too:
/// touches that vanish half-way leave it to Windows where the desktop ends up.
pub fn finish() {
    let worker = WORKER.lock().unwrap_or_else(PoisonError::into_inner).take();
    if let Some((steps, thread)) = worker {
        drop(steps);
        let until = Instant::now() + FINISH;
        while !thread.is_finished() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let lifted = *LIFTED.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(left) = lifted.and_then(|t| GLIDE.checked_sub(t.elapsed())) {
        std::thread::sleep(left);
    }
}

/// Four touches on the main screen, on a device of their own.
struct Touches {
    windows_11: bool,
    device: Option<HSYNTHETICPOINTERDEVICE>,
    /// The size of the screen when they went down.
    screen: (f32, f32),
    next: bool,
    shift: f32,
}

impl Touches {
    fn new() -> Touches {
        Touches {
            windows_11: shell::current() == Shell::Windows11,
            device: None,
            screen: (0.0, 0.0),
            next: true,
            shift: 0.0,
        }
    }

    fn send(&self, flags: POINTER_FLAGS) -> Result<()> {
        let device = self.device.ok_or(Error::Unsupported("touches"))?;
        let touches: [POINTER_TYPE_INFO; FINGERS] = std::array::from_fn(|i| {
            let left = if self.next {
                FROM_RIGHT - self.shift
            } else {
                FROM_LEFT + self.shift
            };
            let x = ((left + APART * i as f32) * self.screen.0) as i32;
            let y = (DOWN * self.screen.1) as i32;
            POINTER_TYPE_INFO {
                r#type: PT_TOUCH,
                Anonymous: POINTER_TYPE_INFO_0 {
                    touchInfo: POINTER_TOUCH_INFO {
                        pointerInfo: POINTER_INFO {
                            pointerType: PT_TOUCH,
                            pointerId: i as u32,
                            pointerFlags: flags,
                            ptPixelLocation: POINT { x, y },
                            ..Default::default()
                        },
                        touchMask: TOUCH_MASK_CONTACTAREA,
                        rcContact: RECT {
                            left: x - 4,
                            top: y - 4,
                            right: x + 4,
                            bottom: y + 4,
                        },
                        ..Default::default()
                    },
                },
            }
        });
        // SAFETY: a live device made for this many touches, and a slice of initialized ones.
        unsafe { InjectSyntheticPointerInput(device, &touches) }
            .map_err(|e| os_error("InjectSyntheticPointerInput", &e))
    }

    fn remove(&mut self) {
        if let Some(device) = self.device.take() {
            // SAFETY: created in `begin`, destroyed once.
            unsafe { DestroySyntheticPointerDevice(device) };
        }
    }
}

impl Drop for Touches {
    fn drop(&mut self) {
        self.remove();
    }
}

impl Stage for Touches {
    fn begin(&mut self, next: bool) -> Result<()> {
        if !self.windows_11 {
            return Err(Error::Unsupported("four fingers on a touch screen"));
        }
        // Task View does not react to them, only to the shortcut.
        if super::app_windows::task_view_is_open() {
            return Err(Error::Unsupported("touches in Task View"));
        }
        self.remove();
        // SAFETY: plain calls.
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        self.screen = (w as f32, h as f32);
        self.next = next;
        self.shift = 0.0;
        // SAFETY: plain call; the device is destroyed in `remove`.
        let device = unsafe {
            CreateSyntheticPointerDevice(PT_TOUCH, FINGERS as u32, POINTER_FEEDBACK_NONE)
        }
        .map_err(|e| os_error("CreateSyntheticPointerDevice", &e))?;
        self.device = Some(device);
        let result = self.send(POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_DOWN);
        if result.is_err() {
            self.remove();
        }
        result
    }

    fn place(&mut self, shift: f32) -> Result<()> {
        self.shift = shift;
        self.send(POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT | POINTER_FLAG_UPDATE)
    }

    fn lift(&mut self) {
        if let Err(e) = self.send(POINTER_FLAG_UP) {
            // Removing the device lifts them too.
            log::info!("{e}");
        }
        self.remove();
        *LIFTED.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    fn desktops(&self) -> Option<Desktops> {
        let read = |name| match registry::read_binary(DESKTOPS_KEY, name) {
            Ok(value) => value,
            Err(e) => {
                log::info!("{name}: {e}");
                None
            }
        };
        let (all, current) = (read("VirtualDesktopIDs")?, read("CurrentVirtualDesktop")?);
        if current.len() != 16 {
            return None;
        }
        Some(Desktops {
            current: all
                .as_chunks::<16>()
                .0
                .iter()
                .position(|id| id[..] == current)?,
            count: all.len() / 16,
        })
    }

    fn shortcut(&mut self, next: bool) {
        let action = if next {
            SystemAction::NextDesktop
        } else {
            SystemAction::PrevDesktop
        };
        if let Err(e) = sendinput::shortcut(action) {
            log::warn!("{e}");
        }
    }

    fn wait(&mut self, time: Duration) {
        std::thread::sleep(time);
    }
}
