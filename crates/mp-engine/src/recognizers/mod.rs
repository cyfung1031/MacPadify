//! Recognizer contract + one module per gesture. GESTURE_ENGINE.md §4.

use mp_core::Micros;

use crate::config::EngineConfig;
use crate::event::GestureEvent;
use crate::tracker::TouchState;

/// Stable ids; also the arbiter's tie-break order (lower wins on equal priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecognizerId {
    Click,
    EdgeSwipe,
    ThreeFingerDrag,
    ThumbPinch,
    Swipe,
    Pinch,
    Scroll,
    Rotate,
    Tap,
    Pointer,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Proposal {
    /// Not interested in the current touch.
    Idle,
    /// Could still recognize; keep feeding me.
    Possible,
    /// Wants ownership now; events to emit if granted.
    Begin(Vec<GestureEvent>),
    /// Owner only: more events.
    Continue(Vec<GestureEvent>),
    /// Owner only: finished; final events.
    End(Vec<GestureEvent>),
    /// Definitely not this gesture until all fingers lift.
    Fail,
}

pub trait Recognizer: Send {
    fn id(&self) -> RecognizerId;
    /// Higher wins when several propose `Begin` on the same frame.
    fn priority(&self) -> u8;
    /// Finger counts this recognizer can keep handling once it owns the touch.
    fn accepts_count(&self, n: u8) -> bool;
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal;
    /// Called when a deadline from `next_deadline` passes (release delay, tap timeout, momentum).
    fn tick(&mut self, _now: Micros, _cfg: &EngineConfig) -> Proposal {
        Proposal::Idle
    }
    fn next_deadline(&self) -> Option<Micros> {
        None
    }
    /// Lost arbitration or engine reset. Owners that hold a button must have emitted
    /// `Phase::Cancel` via `cancel` first.
    fn reset(&mut self);
    /// Forced end while owning (device lost, engine disabled). Default: nothing to release.
    fn cancel(&mut self, _now: Micros) -> Vec<GestureEvent> {
        Vec::new()
    }
}

/// Construct only the recognizers `cfg` enables, in `RecognizerId` order.
pub fn build(cfg: &EngineConfig) -> Vec<Box<dyn Recognizer>> {
    let mut v: Vec<Box<dyn Recognizer>> = Vec::new();
    v.push(Box::new(click::ClickRecognizer::new()));
    if cfg.edge_swipe {
        v.push(Box::new(edge::EdgeSwipeRecognizer::new()));
    }
    if cfg.three_finger_drag {
        v.push(Box::new(drag::ThreeFingerDragRecognizer::new()));
    }
    if cfg.thumb_pinch {
        v.push(Box::new(thumb_pinch::ThumbPinchRecognizer::new()));
    }
    if !cfg.swipe_fingers.is_empty() {
        v.push(Box::new(swipe::SwipeRecognizer::new()));
    }
    if cfg.pinch {
        v.push(Box::new(pinch::PinchRecognizer::new()));
    }
    if cfg.scroll || cfg.page_swipe_two {
        v.push(Box::new(scroll::ScrollRecognizer::new()));
    }
    if cfg.rotate {
        v.push(Box::new(rotate::RotateRecognizer::new()));
    }
    if cfg.tap_three_finger || cfg.tap_four_finger || cfg.smart_zoom {
        v.push(Box::new(tap::TapRecognizer::new()));
    }
    if cfg.pointer {
        v.push(Box::new(pointer::PointerRecognizer::new()));
    }
    v
}

/// Boilerplate for recognizers whose logic is still a P1/P5 puzzle piece.
macro_rules! stub_recognizer {
    ($ty:ident, $id:expr, $prio:expr, $counts:pat, $phase:literal, $spec:literal) => {
        #[derive(Default)]
        pub struct $ty {
            _private: (),
        }

        impl $ty {
            pub fn new() -> Self {
                Self::default()
            }
        }

        impl $crate::recognizers::Recognizer for $ty {
            fn id(&self) -> $crate::recognizers::RecognizerId {
                $id
            }
            fn priority(&self) -> u8 {
                $prio
            }
            fn accepts_count(&self, n: u8) -> bool {
                matches!(n, $counts)
            }
            fn update(
                &mut self,
                s: &$crate::tracker::TouchState,
                cfg: &$crate::config::EngineConfig,
            ) -> $crate::recognizers::Proposal {
                let _ = (s, cfg);
                todo!(
                    "{}",
                    concat!($phase, " ", stringify!($ty), "::update — ", $spec)
                )
            }
            fn reset(&mut self) {}
        }
    };
}

// Declared after the macro so `stub_recognizer!` is in textual scope.
pub mod click;
pub mod drag;
pub mod edge;
pub mod pinch;
pub mod pointer;
pub mod rotate;
pub mod scroll;
pub mod swipe;
pub mod tap;
pub mod thumb_pinch;
