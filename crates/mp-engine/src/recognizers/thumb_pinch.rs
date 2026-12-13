//! Thumb + three fingers pinch (Launchpad → Start) / spread (Show Desktop). GESTURE_ENGINE.md §4.
//! Needs ≥1 `ContactClass::Thumb` in `TouchState::contacts`. `TouchState::spread_mm` covers fingers
//! only, so the spread here must include the thumb (`TouchState::touching`), measured relative to the spread at begin.
use super::RecognizerId;
stub_recognizer!(
    ThumbPinchRecognizer,
    RecognizerId::ThumbPinch,
    70,
    3,
    "[P5]",
    "emit Discrete ThumbPinch{inward}"
);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::Recognizer;

    /// `TouchState::count` leaves the thumb out, so a thumb + three fingers gesture is three
    /// fingers. A four-finger touch is a different gesture, not this one.
    #[test]
    fn accepts_only_the_three_finger_count_it_is_performed_with() {
        let r = ThumbPinchRecognizer::new();
        assert!(r.accepts_count(3));
        for n in [0, 1, 2, 4, 5] {
            assert!(!r.accepts_count(n), "finger count {n}");
        }
    }
}
