//! Latency and power knobs (ARCHITECTURE.md §11). No-ops off Windows.

/// Once at agent start: opt the process out of Windows 11 power throttling (EcoQoS). A process
/// without a visible window is otherwise moved to efficiency cores with coalesced timers,
/// which adds tens of milliseconds to every gesture.
pub fn init_process() {
    #[cfg(windows)]
    crate::windows::perf::init_process();
}

/// On the input, engine and output threads: `THREAD_PRIORITY_ABOVE_NORMAL`.
pub fn boost_current_thread() {
    #[cfg(windows)]
    crate::windows::perf::boost_current_thread();
}

/// 1 ms timer resolution while the engine has a deadline closer than ~20 ms (momentum scroll,
/// tap timeouts); off again when idle so the agent does not cost battery. Reference counted by
/// Windows, so calls must be balanced; the engine thread tracks the state and calls on change.
pub fn precise_timers(on: bool) {
    #[cfg(windows)]
    crate::windows::perf::precise_timers(on);
    #[cfg(not(windows))]
    let _ = on;
}
