//! `WH_MOUSE_LL` suppressor. WINDOWS_INTEGRATION.md §3. Own thread + message loop; callback
//! < 1 ms; ignores events with `LLMHF_INJECTED` or our `MACPADIFY_SIGNATURE`.
//!
//! The hook runs only while the policy needs it. "From the touchpad" means: not injected, and
//! the touchpad sent a report within the last 30 ms (the Raw Input thread records the time of
//! every report). **VERIFY** the correlation on hardware.
//! Clicks are swallowed only on a touchpad where the engine claims them (`crate::click_gate`), each
//! release with its press.

use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL,
    WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDOWN, WM_RBUTTONUP,
};

use super::hid_usages::MACPADIFY_SIGNATURE;
use super::token::os_error;
use super::window_thread::{create_window, pump, quit_on_destroy, WindowThread};
use crate::click_gate::{self, ClickGate, Origin, TOUCHPAD_WINDOW};
use crate::{Result, SuppressPolicy, Suppressor};

static SUPPRESS_MOTION: AtomicBool = AtomicBool::new(false);
static SUPPRESS_WHEEL: AtomicBool = AtomicBool::new(false);
static PASS_ZOOM: AtomicBool = AtomicBool::new(false);
static SUPPRESS_CLICKS: AtomicBool = AtomicBool::new(false);
/// `crate::now()` of the last touchpad report, in microseconds (0 = none yet).
static LAST_TOUCHPAD_REPORT: AtomicU64 = AtomicU64::new(0);

/// Called by the Raw Input thread for every touchpad report.
pub fn note_touchpad_report(report: &mp_core::RawReport) {
    LAST_TOUCHPAD_REPORT.store(report.t.0, Ordering::Relaxed);
    click_gate::note_report(report.device, report.t, report.button);
}

/// Whether an event should be swallowed. Pure, so it is unit-tested.
pub fn should_suppress(
    message: u32,
    flags: u32,
    extra_info: usize,
    since_touchpad_us: Option<u64>,
    motion: bool,
    wheel: bool,
) -> bool {
    let injected = flags & LLMHF_INJECTED != 0 || extra_info == MACPADIFY_SIGNATURE;
    let from_touchpad = since_touchpad_us.is_some_and(|d| d <= TOUCHPAD_WINDOW.0);
    if injected || !from_touchpad {
        return false;
    }
    match message {
        WM_MOUSEMOVE => motion,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => wheel,
        _ => false,
    }
}

/// Whether the wheel is to be swallowed for `message`. Windows' pinch zoom may pass: the vertical
/// wheel with Ctrl, which Windows holds down for it. **VERIFY** on hardware that the key state shows it.
fn holds_wheel(message: u32, wheel: bool, pass_zoom: bool, ctrl: impl FnOnce() -> bool) -> bool {
    wheel && !(pass_zoom && message == WM_MOUSEWHEEL && ctrl())
}

fn ctrl_is_down() -> bool {
    // SAFETY: no arguments but a key code.
    unsafe { GetAsyncKeyState(i32::from(VK_CONTROL.0)) < 0 }
}

/// The button of a click message, and whether it goes down.
fn button_of(message: u32) -> Option<(u8, bool)> {
    match message {
        WM_LBUTTONDOWN => Some((0, true)),
        WM_LBUTTONUP => Some((0, false)),
        WM_RBUTTONDOWN => Some((1, true)),
        WM_RBUTTONUP => Some((1, false)),
        WM_MBUTTONDOWN => Some((2, true)),
        WM_MBUTTONUP => Some((2, false)),
        _ => None,
    }
}

/// Whether a click message should be swallowed. `origin` tells whose button went down (or up); it
/// is asked only about a click of hardware.
fn swallow_click(
    gate: &mut ClickGate,
    message: u32,
    flags: u32,
    extra_info: usize,
    origin: impl FnOnce(bool) -> Origin,
) -> bool {
    if flags & LLMHF_INJECTED != 0 || extra_info == MACPADIFY_SIGNATURE {
        return false;
    }
    button_of(message).is_some_and(|(b, down)| gate.swallows(b, down, origin(down)))
}

thread_local! {
    /// The hook runs on one thread, the one that installed it. A new hook starts afresh.
    static GATE: RefCell<ClickGate> = const { RefCell::new(ClickGate::new()) };
}

/// # Safety
/// Called by Windows as a `WH_MOUSE_LL` hook procedure.
unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 {
        // SAFETY: for WH_MOUSE_LL with code >= 0, lparam points to an MSLLHOOKSTRUCT.
        let info = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let last = LAST_TOUCHPAD_REPORT.load(Ordering::Relaxed);
        let since = (last != 0).then(|| crate::now().0.saturating_sub(last));
        if should_suppress(
            wparam.0 as u32,
            info.flags,
            info.dwExtraInfo,
            since,
            SUPPRESS_MOTION.load(Ordering::Relaxed),
            holds_wheel(
                wparam.0 as u32,
                SUPPRESS_WHEEL.load(Ordering::Relaxed),
                PASS_ZOOM.load(Ordering::Relaxed),
                ctrl_is_down,
            ),
        ) {
            return LRESULT(1);
        }
        let origin = |down| {
            let origin = click_gate::attribute(crate::now(), down);
            Origin {
                claimed: origin.claimed && SUPPRESS_CLICKS.load(Ordering::Relaxed),
                ..origin
            }
        };
        let swallow = GATE.with(|g| {
            // Never borrowed twice: nothing below calls back into the hook.
            g.try_borrow_mut().is_ok_and(|mut g| {
                let message = wparam.0 as u32;
                swallow_click(&mut g, message, info.flags, info.dwExtraInfo, origin)
            })
        });
        if swallow {
            return LRESULT(1);
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// `WH_MOUSE_LL` hook that suppresses hardware pointer input per the current [`SuppressPolicy`].
pub struct MouseHook {
    thread: Option<WindowThread>,
}

impl Default for MouseHook {
    fn default() -> Self {
        Self::new()
    }
}

impl MouseHook {
    /// Creates the hook with an empty policy; nothing is installed until a policy is set.
    pub fn new() -> Self {
        MouseHook { thread: None }
    }

    fn install() -> Result<WindowThread> {
        WindowThread::spawn("mouse-hook", |ready| {
            crate::perf::boost_current_thread();
            let hwnd = match create_window("MacPadify.Hook", Some(quit_on_destroy), true) {
                Ok(h) => h,
                Err(e) => return ready.fail(e),
            };
            // SAFETY: the handle of this executable; needs no release.
            let module: Option<HINSTANCE> = unsafe { GetModuleHandleW(PCWSTR::null()) }
                .ok()
                .map(Into::into);
            // SAFETY: a global low-level hook with a valid procedure; removed below on this
            // thread, which runs the message loop the hook needs.
            let hook = match unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), module, 0) } {
                Ok(h) => h,
                Err(e) => return ready.fail(os_error("SetWindowsHookExW", &e)),
            };
            ready.ok(hwnd);
            pump(|_| true);
            // SAFETY: the hook installed above, on this thread.
            let _ = unsafe { UnhookWindowsHookEx(hook) };
        })
    }
}

impl Suppressor for MouseHook {
    fn set_policy(&mut self, policy: SuppressPolicy) -> Result<()> {
        SUPPRESS_MOTION.store(policy.pointer_motion, Ordering::Relaxed);
        SUPPRESS_WHEEL.store(policy.wheel, Ordering::Relaxed);
        PASS_ZOOM.store(policy.pass_zoom, Ordering::Relaxed);
        SUPPRESS_CLICKS.store(policy.clicks, Ordering::Relaxed);
        match (!policy.is_empty(), self.thread.is_some()) {
            (true, false) => self.thread = Some(Self::install()?),
            (false, true) => self.thread = None, // drop: closes the window, unhooks, joins
            _ => {}
        }
        Ok(())
    }

    fn is_active(&self) -> bool {
        self.thread.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_recent_non_injected_events_of_a_suppressed_kind_are_swallowed() {
        let fresh = Some(1_000);
        assert!(should_suppress(WM_MOUSEMOVE, 0, 0, fresh, true, false));
        assert!(!should_suppress(WM_MOUSEMOVE, 0, 0, fresh, false, true));
        assert!(should_suppress(WM_MOUSEWHEEL, 0, 0, fresh, false, true));
        assert!(should_suppress(WM_MOUSEHWHEEL, 0, 0, fresh, false, true));
        // Injected (by anyone, or tagged by us), stale, or no touchpad report at all: passes.
        assert!(!should_suppress(
            WM_MOUSEMOVE,
            LLMHF_INJECTED,
            0,
            fresh,
            true,
            true
        ));
        assert!(!should_suppress(
            WM_MOUSEMOVE,
            0,
            MACPADIFY_SIGNATURE,
            fresh,
            true,
            true
        ));
        assert!(!should_suppress(
            WM_MOUSEMOVE,
            0,
            0,
            Some(31_000),
            true,
            true
        ));
        assert!(!should_suppress(WM_MOUSEMOVE, 0, 0, None, true, true));
    }

    #[test]
    fn only_a_claimed_touchpad_click_is_swallowed_and_as_a_whole() {
        let mut g = ClickGate::new();
        let mut click = |m, flags, extra, claimed| {
            swallow_click(&mut g, m, flags, extra, |_| Origin {
                device: None,
                claimed,
            })
        };
        assert!(click(WM_LBUTTONDOWN, 0, 0, true));
        // MacPadify's own right click comes in between, tagged and injected.
        assert!(!click(
            WM_RBUTTONDOWN,
            LLMHF_INJECTED,
            MACPADIFY_SIGNATURE,
            true
        ));
        assert!(!click(
            WM_RBUTTONUP,
            LLMHF_INJECTED,
            MACPADIFY_SIGNATURE,
            true
        ));
        assert!(click(WM_LBUTTONUP, 0, 0, false));
        // An unclaimed press, whose release comes while the engine claims.
        assert!(!click(WM_LBUTTONDOWN, 0, 0, false));
        assert!(!click(WM_LBUTTONUP, 0, 0, true));
        assert!(!click(WM_MOUSEMOVE, 0, 0, true));
    }

    #[test]
    fn only_the_wheel_of_a_pinch_passes() {
        for message in [WM_MOUSEWHEEL, WM_MOUSEHWHEEL] {
            for (pass, ctrl) in [(false, false), (false, true), (true, false), (true, true)] {
                let pinch = message == WM_MOUSEWHEEL && pass && ctrl;
                assert_eq!(holds_wheel(message, true, pass, || ctrl), !pinch);
                assert!(!holds_wheel(message, false, pass, || ctrl));
            }
        }
    }

    #[test]
    fn the_hook_is_installed_only_while_the_policy_needs_it() {
        let mut hook = MouseHook::new();
        assert!(!hook.is_active());
        hook.set_policy(SuppressPolicy {
            clicks: true,
            ..Default::default()
        })
        .unwrap();
        assert!(hook.is_active());
        hook.set_policy(SuppressPolicy {
            wheel: true,
            ..Default::default()
        })
        .unwrap();
        assert!(hook.is_active());
        hook.set_policy(SuppressPolicy::default()).unwrap();
        assert!(!hook.is_active());
    }
}
