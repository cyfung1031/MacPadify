use serde::{Deserialize, Serialize};

/// Monotonic host timestamp in microseconds. The platform layer stamps reports
/// (QueryPerformanceCounter on Windows); the engine never reads a clock itself.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Micros(pub u64);

impl Micros {
    /// Time zero.
    pub const ZERO: Micros = Micros(0);

    /// `ms` milliseconds.
    pub const fn from_ms(ms: u64) -> Self {
        Micros(ms * 1000)
    }

    /// This time in milliseconds, as a float.
    pub fn as_ms_f32(self) -> f32 {
        self.0 as f32 / 1000.0
    }

    /// `self - other`, or zero when `other` is later.
    pub fn saturating_sub(self, other: Micros) -> Micros {
        Micros(self.0.saturating_sub(other.0))
    }
}

/// Saturates at `u64::MAX`, like [`Micros::saturating_sub`] at zero: a deadline sum near the
/// end of the range must not panic in debug builds or wrap to an early time in release builds.
impl std::ops::Add for Micros {
    type Output = Micros;
    fn add(self, rhs: Micros) -> Micros {
        Micros(self.0.saturating_add(rhs.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn add_saturates_at_the_top_of_the_range() {
        assert_eq!(Micros(u64::MAX) + Micros(1), Micros(u64::MAX));
        assert_eq!(Micros(u64::MAX - 5) + Micros(9), Micros(u64::MAX));
        assert_eq!(Micros(1) + Micros(2), Micros(3));
    }

    #[test]
    fn saturating_sub_clamps_at_zero() {
        assert_eq!(Micros(1).saturating_sub(Micros(2)), Micros::ZERO);
    }
}
