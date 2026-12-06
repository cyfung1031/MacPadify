//! Two fingers entering from the right edge → Notification Center. GESTURE_ENGINE.md §4.
//! Begins when both contacts start inside `edge_zone_mm` of the right edge and the centroid
//! moves left by `swipe_min_distance_mm`.
use super::RecognizerId;
stub_recognizer!(
    EdgeSwipeRecognizer,
    RecognizerId::EdgeSwipe,
    80,
    2,
    "[P1]",
    "emit Discrete EdgeSwipeFromRight"
);
