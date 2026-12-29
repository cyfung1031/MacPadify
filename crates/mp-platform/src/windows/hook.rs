//! `WH_MOUSE_LL` suppressor. WINDOWS_INTEGRATION.md §3. Own thread + message loop; callback
//! < 1 ms; ignores events with `LLMHF_INJECTED` or our `MACPADIFY_SIGNATURE`.
//!
//! The hook runs only while the policy needs it. "From the touchpad" means: not injected, and
//! the touchpad sent a report within the last 30 ms (the Raw Input thread records the time of
//! every report). **VERIFY** the correlation on hardware.
//! Suppressing the bottom-left click needs the engine's zone state, which is not wired yet
//! (P5): that part of the policy is accepted and logged, and nothing is swallowed for it.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, SetWindowsHookExW, UnhookWindowsHookEx, LLMHF_INJECTED, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL,
};

use super::hid_usages::MACPADIFY_SIGNATURE;
use super::token::os_error;
use super::window_thread::{create_window, pump, quit_on_destroy, WindowThread};
use crate::{Result, SuppressPolicy, Suppressor};

/// A mouse event this soon after a touchpad report counts as coming from the touchpad.
const TOUCHPAD_WINDOW_US: u64 = 30_000;

static SUPPRESS_MOTION: AtomicBool = AtomicBool::new(false);
static SUPPRESS_WHEEL: AtomicBool = AtomicBool::new(false);
/// `crate::now()` of the last touchpad report, in microseconds (0 = none yet).
static LAST_TOUCHPAD_REPORT: AtomicU64 = AtomicU64::new(0);

/// Called by the Raw Input thread for every touchpad report.
pub fn note_touchpad_report(t: mp_core::Micros) {
    LAST_TOUCHPAD_REPORT.store(t.0, Ordering::Relaxed);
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
    let from_touchpad = since_touchpad_us.is_some_and(|d| d <= TOUCHPAD_WINDOW_US);
    if injected || !from_touchpad {
        return false;
    }
    match message {
        WM_MOUSEMOVE => motion,
        WM_MOUSEWHEEL | WM_MOUSEHWHEEL => wheel,
        _ => false,
    }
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
            SUPPRESS_WHEEL.load(Ordering::Relaxed),
        ) {
            return LRESULT(1);
        }
    }
    // SAFETY: passes the event on unchanged.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// `WH_MOUSE_LL` hook that suppresses hardware pointer input per the current [`SuppressPolicy`].
pub struct MouseHook {
    policy: SuppressPolicy,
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
        MouseHook {
            policy: SuppressPolicy::default(),
            thread: None,
        }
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
        if policy.bottom_left_click && !self.policy.bottom_left_click {
            log::info!("bottom-left click suppression is not available yet; the OS click passes");
        }
        SUPPRESS_MOTION.store(policy.pointer_motion, Ordering::Relaxed);
        SUPPRESS_WHEEL.store(policy.wheel, Ordering::Relaxed);
        let needed = policy.pointer_motion || policy.wheel;
        match (needed, self.thread.is_some()) {
            (true, false) => self.thread = Some(Self::install()?),
            (false, true) => self.thread = None, // drop: closes the window, unhooks, joins
            _ => {}
        }
        self.policy = policy;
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
    fn the_hook_is_installed_only_while_the_policy_needs_it() {
        let mut hook = MouseHook::new();
        hook.set_policy(SuppressPolicy {
            bottom_left_click: true,
            ..Default::default()
        })
        .unwrap();
        assert!(!hook.is_active());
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
