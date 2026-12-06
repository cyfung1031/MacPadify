//! Taps (3 = look up, 4 = tap_four) and two-finger double tap (smart zoom).
//! Tap = all contacts down & up within tap_max_duration, travel < tap_max_travel_mm, no button.
//! Fails as soon as travel exceeds the limit, so 3-finger drag never collides (GESTURE_ENGINE.md §4.2).
use super::RecognizerId;
stub_recognizer!(
    TapRecognizer,
    RecognizerId::Tap,
    40,
    1..=4,
    "[P1]",
    "emit Discrete Tap{n} / DoubleTap{2}; double-tap window via tick"
);
