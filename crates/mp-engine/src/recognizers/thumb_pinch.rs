//! Thumb + three fingers pinch (Launchpad → Start) / spread (Show Desktop). GESTURE_ENGINE.md §4.
//! Needs ≥1 `ContactClass::Thumb` in `TouchState::contacts`. `TouchState::spread_mm` covers fingers
//! only, so the spread here must include the thumb (`TouchState::touching`), measured relative to the spread at begin.
use super::RecognizerId;
stub_recognizer!(
    ThumbPinchRecognizer,
    RecognizerId::ThumbPinch,
    70,
    4 | 5,
    "[P5]",
    "emit Discrete ThumbPinch{inward}"
);
