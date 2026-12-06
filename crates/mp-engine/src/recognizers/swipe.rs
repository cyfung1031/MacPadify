//! Discrete 3/4-finger swipes (desktops, Mission Control, App Exposé, page swipe with three).
//! Direction wins when |major| ≥ ratio × |minor| and |major| ≥ swipe_min_distance_mm.
//! Respects `cfg.swipe_fingers` and the arbiter cooldown. GESTURE_ENGINE.md §4.2.
use super::RecognizerId;
stub_recognizer!(
    SwipeRecognizer,
    RecognizerId::Swipe,
    60,
    3 | 4,
    "[P1]",
    "emit Discrete Swipe{fingers, dir}"
);
