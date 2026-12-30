//! Growing delays between attempts at something that keeps failing. Each retry is a timer of the
//! caller, never a loop.

use std::time::Duration;

/// First delay: 1 s, then 2 s, 4 s … up to [`BACKOFF_MAX`].
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
/// Longest delay.
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);

/// Delay before the next attempt at a failing operation. Grows with each failure up to
/// [`BACKOFF_MAX`]; [`Backoff::reset`] after a success.
#[derive(Debug, Default)]
pub struct Backoff {
    failures: u32,
}

impl Backoff {
    /// The operation failed: how long to wait before the next attempt.
    pub fn next_delay(&mut self) -> Duration {
        let delay = BACKOFF_FIRST.saturating_mul(1u32 << self.failures.min(6));
        self.failures = self.failures.saturating_add(1);
        delay.min(BACKOFF_MAX)
    }

    /// The operation succeeded: the next failure starts from the first delay again.
    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_double_up_to_the_cap_and_start_over_after_a_success() {
        let mut b = Backoff::default();
        let secs: Vec<u64> = (0..9).map(|_| b.next_delay().as_secs()).collect();
        assert_eq!(secs, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
        b.reset();
        assert_eq!(b.next_delay(), BACKOFF_FIRST);
    }
}
