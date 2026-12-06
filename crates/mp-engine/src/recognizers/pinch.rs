//! Two-finger pinch zoom (only when scroll_engine = macpadify; else Windows does it).
use super::RecognizerId;
stub_recognizer!(
    PinchRecognizer,
    RecognizerId::Pinch,
    55,
    2,
    "[P5]",
    "Begin when |scale-1| ≥ pinch_min_scale; Change with relative scale"
);
