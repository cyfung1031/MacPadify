//! Thumb + three fingers pinch (Launchpad → Start) / spread (Show Desktop). GESTURE_ENGINE.md §4.
//! Uses `TouchState::spread_mm` relative to the spread at begin; needs ≥1 `ContactClass::Thumb`.
use super::RecognizerId;
stub_recognizer!(
    ThumbPinchRecognizer,
    RecognizerId::ThumbPinch,
    70,
    4 | 5,
    "[P5]",
    "emit Discrete ThumbPinch{inward}"
);
