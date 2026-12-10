//! Frozen-window guard (UI_DESIGN.md §7 "Frozen window").
//!
//! The window's UI thread bumps a tick counter from a Slint timer. The IPC reader is a separate
//! thread, so a frozen UI leaves the connection alive: the agent then sends every tray click to a
//! window nobody can see, and Settings can never reopen. A watchdog thread ends the process once
//! the counter has stopped moving for `UI_STALL_CHECKS` consecutive checks. Exiting closes the
//! connection (the agent sees `ClientGone`, so the next click starts a fresh window) and stops any
//! reconnect, since the process is gone.
//!
//! The decision counts checks the watchdog itself ran. It never reads a clock. After a laptop
//! sleep or hibernate the watchdog may wake before the UI timer fires again; that is one unchanged
//! check, not minutes of stall, and the counter moving again resets the count.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

/// Consecutive watchdog checks with no tick before the window counts as frozen. The checks are
/// one second apart, so this is about ten seconds, far longer than any normal UI pause.
pub const UI_STALL_CHECKS: u32 = 10;

/// How often the Slint timer ticks and the watchdog checks the counter.
const TICK: Duration = Duration::from_secs(1);

/// The missed-check count after one more watchdog check. `prev_seen` is the counter value the
/// previous check saw and `current` is the value this check sees. A moved counter resets the
/// count to zero. An unchanged one adds one missed check. Pure: no clock is read.
pub fn next_missed(prev_seen: u64, current: u64, missed: u32) -> u32 {
    if current != prev_seen {
        0
    } else {
        missed.saturating_add(1)
    }
}

/// `true` once the missed-check count reaches `UI_STALL_CHECKS`.
pub fn stalled(missed: u32) -> bool {
    missed >= UI_STALL_CHECKS
}

/// Starts the watchdog. It runs on its own thread because the UI thread that bumps the counter is
/// the one that may be frozen. When the window is stalled the process exits with status 2.
pub fn end_when_ui_stalls(heartbeat: Arc<AtomicU64>) {
    let spawned = std::thread::Builder::new()
        .name("ui-watchdog".into())
        .spawn(move || {
            let mut seen = heartbeat.load(Ordering::Relaxed);
            let mut missed = 0;
            loop {
                std::thread::sleep(TICK);
                let now = heartbeat.load(Ordering::Relaxed);
                missed = next_missed(seen, now, missed);
                seen = now;
                if stalled(missed) {
                    log::error!("settings window frozen: no UI tick for {missed} checks; exiting");
                    std::process::exit(2);
                }
            }
        });
    if let Err(e) = spawned {
        log::error!("cannot start the UI watchdog: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feeds counter readings to the watchdog's decision, as the thread would, and returns the
    /// index of the reading at which the window is first stalled, if any.
    fn first_stall(samples: &[u64]) -> Option<usize> {
        let mut seen = *samples.first()?;
        let mut missed = 0;
        for (i, &now) in samples.iter().enumerate().skip(1) {
            missed = next_missed(seen, now, missed);
            seen = now;
            if stalled(missed) {
                return Some(i);
            }
        }
        None
    }

    #[test]
    fn a_moved_counter_resets_the_count() {
        assert_eq!(next_missed(3, 4, 7), 0);
        assert_eq!(next_missed(3, 100, u32::MAX), 0);
    }

    #[test]
    fn an_unchanged_counter_adds_one_missed_check() {
        assert_eq!(next_missed(5, 5, 0), 1);
        assert_eq!(next_missed(5, 5, 3), 4);
    }

    #[test]
    fn the_count_saturates_instead_of_wrapping() {
        assert_eq!(next_missed(5, 5, u32::MAX), u32::MAX);
        assert!(stalled(u32::MAX));
    }

    #[test]
    fn stalled_starts_exactly_at_the_check_limit() {
        assert!(!stalled(0));
        assert!(!stalled(UI_STALL_CHECKS - 1));
        assert!(stalled(UI_STALL_CHECKS));
    }

    #[test]
    fn a_healthy_ui_is_never_stalled() {
        let ticking: Vec<u64> = (0..=1_000).collect();
        assert_eq!(first_stall(&ticking), None);
    }

    #[test]
    fn a_frozen_ui_is_stalled_at_the_tenth_unchanged_check() {
        // Ticks 5, 6, 7, then frozen at 7. The reading at index 2 moved, so the count starts at
        // index 3 and reaches the limit at index 2 + UI_STALL_CHECKS.
        let mut samples = vec![5, 6, 7];
        samples.extend(std::iter::repeat_n(7, 20));
        assert_eq!(first_stall(&samples), Some(2 + UI_STALL_CHECKS as usize));
    }

    #[test]
    fn a_long_sleep_is_one_missed_check_not_a_stall() {
        // The watchdog wakes after a sleep of minutes before the UI timer ticks again. The
        // decision sees one unchanged reading, and the next moved reading resets it.
        let samples = [5, 6, 6, 7, 8, 9];
        assert_eq!(first_stall(&samples), None);
    }

    #[test]
    fn a_stall_that_recovers_before_the_limit_is_not_a_stall() {
        // Nine unchanged checks, one short of the limit, then the UI ticks again.
        let mut samples = vec![1, 2];
        samples.extend(std::iter::repeat_n(2, UI_STALL_CHECKS as usize - 1));
        samples.extend([3, 4, 5]);
        assert_eq!(first_stall(&samples), None);
    }
}
