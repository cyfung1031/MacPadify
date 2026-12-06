//! One-finger pointer motion when pointer_engine = macpadify (requires Suppressor).
use super::RecognizerId;
stub_recognizer!(
    PointerRecognizer,
    RecognizerId::Pointer,
    10,
    1,
    "[P5]",
    "emit PointerMove{delta} from settled contact"
);
