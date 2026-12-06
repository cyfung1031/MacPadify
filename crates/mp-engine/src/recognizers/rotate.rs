//! Two-finger rotation, discrete at `rotate_min_deg`.
use super::RecognizerId;
stub_recognizer!(
    RotateRecognizer,
    RecognizerId::Rotate,
    45,
    2,
    "[P5]",
    "emit Discrete Rotate{dir}"
);
