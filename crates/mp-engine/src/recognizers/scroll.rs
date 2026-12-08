//! Two-finger pan + momentum + two-finger page swipe. GESTURE_ENGINE.md §6 (scroll).
//! Momentum frames come from `tick` using `cfg.momentum_tau`; any new touch stops momentum.
use super::RecognizerId;
stub_recognizer!(
    ScrollRecognizer,
    RecognizerId::Scroll,
    50,
    1 | 2,
    "[P5]",
    "Scroll Begin/Change/End, momentum via tick, PageSwipe when horizontal and page_swipe_two"
);
