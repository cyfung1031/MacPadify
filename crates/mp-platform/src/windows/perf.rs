//! `SetProcessInformation(ProcessPowerThrottling, { ControlMask = EXECUTION_SPEED |
//! IGNORE_TIMER_RESOLUTION, StateMask = 0 })`, `SetThreadPriority`, `timeBeginPeriod(1)` /
//! `timeEndPeriod(1)`. See `crate::perf` for when each is called. Every failure is logged and
//! otherwise ignored: these only tune latency, and the agent works without them.

use std::ffi::c_void;

use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, ProcessPowerThrottling, SetProcessInformation,
    SetThreadPriority, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
    PROCESS_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL,
};

/// `TIMERR_NOERROR` from `timeapi.h`.
const TIMERR_NOERROR: u32 = 0;

/// Opts the process out of power throttling (EcoQoS) so input timing stays steady.
pub fn init_process() {
    // A set ControlMask bit with a clear StateMask bit means "never throttle this".
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED
            | PROCESS_POWER_THROTTLING_IGNORE_TIMER_RESOLUTION,
        StateMask: 0,
    };
    // SAFETY: `state` is a PROCESS_POWER_THROTTLING_STATE and the size passed matches it; the
    // pseudo-handle needs no closing.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast::<c_void>(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    // Windows 10 before 1709 has no ProcessPowerThrottling: nothing to opt out of.
    if let Err(e) = result {
        log::info!("power throttling opt-out unavailable: {e}");
    }
}

/// Raises the calling thread's priority; called first by the input and engine threads.
pub fn boost_current_thread() {
    // SAFETY: the pseudo-handle refers to the calling thread and needs no closing.
    if let Err(e) = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) }
    {
        log::warn!("SetThreadPriority failed: {e}");
    }
}

/// Turns 1 ms timer resolution on (`true`) or off (`false`) while gestures run. Windows counts
/// the calls, so the caller keeps them balanced (the engine thread calls on change only).
pub fn precise_timers(on: bool) {
    // SAFETY: plain calls with a constant period.
    let status = unsafe {
        if on {
            timeBeginPeriod(1)
        } else {
            timeEndPeriod(1)
        }
    };
    if status != TIMERR_NOERROR {
        log::warn!("timer resolution change (on = {on}) failed: {status}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_latency_knobs_do_not_panic() {
        init_process();
        boost_current_thread();
        precise_timers(true);
        precise_timers(false);
    }
}
