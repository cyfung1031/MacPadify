//! What the two-finger gestures share: the pair of fingers, and whether it moves as one.

use mp_core::{Micros, Vec2};

use crate::tracker::{TouchState, TrackedContact};

/// Each finger of a pan goes along at least this fraction of the pair's mean motion. A finger that
/// stays put is the pivot of a pinch or a rotation, or a thumb at rest.
const PAN_MIN_SHARE: f32 = 0.4;

/// Fingers closer than this, mm, are measured as this far apart: at a few millimetres the noise of
/// the sensor is a large part of the distance.
pub(super) const MIN_SPAN_MM: f32 = 8.0;

/// The two fingers of a touch that never had more than two, once both have settled. A hand that
/// did something with three fingers does not scroll with the two that lift last.
pub(super) fn settled_pair(s: &TouchState) -> Option<[TrackedContact; 2]> {
    if s.count != 2 || s.session_max_count != 2 {
        return None;
    }
    let mut fingers = s.fingers();
    let pair = [*fingers.next()?, *fingers.next()?];
    pair.iter().all(|c| c.settled).then_some(pair)
}

/// Where the two fingers were when a recognizer started to watch them.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Anchor {
    pub ids: [u32; 2],
    pub pos: [Vec2; 2],
    pub t: Micros,
}

impl Anchor {
    pub fn at(pair: &[TrackedContact; 2], t: Micros) -> Self {
        Anchor {
            ids: [pair[0].id, pair[1].id],
            pos: [pair[0].pos, pair[1].pos],
            t,
        }
    }

    /// Whether `pair` is still the fingers the anchor was taken for.
    pub fn holds(&self, pair: &[TrackedContact; 2]) -> bool {
        self.ids == [pair[0].id, pair[1].id]
    }

    /// The mean motion since the anchor when both fingers go the same way, else `None`.
    pub fn pan(&self, pair: &[TrackedContact; 2]) -> Option<Vec2> {
        let d = [pair[0].pos - self.pos[0], pair[1].pos - self.pos[1]];
        let mean = (d[0] + d[1]).scale(0.5);
        let len = mean.length();
        let along = |v: Vec2| (v.x * mean.x + v.y * mean.y) / len;
        // Positive form: a zero or non-finite length is no pan.
        (len > 0.0 && len.is_finite() && d.iter().all(|v| along(*v) >= PAN_MIN_SHARE * len))
            .then_some(mean)
    }

    /// Whether the fingers have moved apart or together by `min_scale` since the anchor, and not as
    /// one: fingers that go the same way at different speeds are a scroll.
    pub fn pinched(&self, pair: &[TrackedContact; 2], min_scale: f32) -> bool {
        let from = self.span().length().max(MIN_SPAN_MM);
        let now = span(pair).length().max(MIN_SPAN_MM);
        // False for a scale that is not a number.
        (now / from - 1.0).abs() >= min_scale && self.pan(pair).is_none()
    }

    /// The vector from the first finger to the second at the anchor.
    pub fn span(&self) -> Vec2 {
        self.pos[1] - self.pos[0]
    }
}

/// The vector from the first finger to the second now.
pub(super) fn span(pair: &[TrackedContact; 2]) -> Vec2 {
    pair[1].pos - pair[0].pos
}
