//! `SetProcessInformation(ProcessPowerThrottling, { ControlMask = EXECUTION_SPEED |
//! IGNORE_TIMER_RESOLUTION, StateMask = 0 })`, `SetThreadPriority`, `timeBeginPeriod(1)` /
//! `timeEndPeriod(1)`. See `crate::perf` for when each is called.

/// Opts the process out of power throttling (EcoQoS) so input timing stays steady.
pub fn init_process() {
    todo!("[P2] opt out of power throttling")
}

/// Raises the calling thread's priority; called first by the input and engine threads.
pub fn boost_current_thread() {
    todo!("[P2] SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL)")
}

/// Turns 1 ms timer resolution on (`true`) or off (`false`) while gestures run.
pub fn precise_timers(on: bool) {
    let _ = on;
    todo!("[P2] timeBeginPeriod(1) / timeEndPeriod(1)")
}
