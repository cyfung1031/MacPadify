//! Physical-button clicks that need finger context: 3-finger click → middle, bottom-left
//! corner → secondary (ENG+SUP), deep press → force click. GESTURE_ENGINE.md §4.
use super::RecognizerId;
stub_recognizer!(
    ClickRecognizer,
    RecognizerId::Click,
    90,
    _,
    "[P5]",
    "emit Click{kind} on button-down edge; zone/finger rules in SETTINGS_SPEC.md §2, §9.6"
);
