//! Recognizer contract + one module per gesture. GESTURE_ENGINE.md §4.

use mp_core::Micros;

use crate::config::EngineConfig;
use crate::event::EventBuf;
use crate::tracker::TouchState;

/// Stable ids; also the arbiter's tie-break order (lower wins on equal priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecognizerId {
    /// Physical clicks.
    Click,
    /// Swipe in from the right edge.
    EdgeSwipe,
    /// Three-finger drag.
    ThreeFingerDrag,
    /// Thumb plus three fingers pinch or spread.
    ThumbPinch,
    /// Three- and four-finger swipes.
    Swipe,
    /// Two-finger pinch zoom.
    Pinch,
    /// Two-finger scroll and page swipe.
    Scroll,
    /// Two-finger rotate.
    Rotate,
    /// Taps and double taps.
    Tap,
    /// One-finger pointer motion.
    Pointer,
}

#[derive(Debug, Clone, PartialEq)]
/// A recognizer's answer to one frame or tick.
pub enum Proposal {
    /// Not interested in the current touch.
    Idle,
    /// Could still recognize; keep feeding me.
    Possible,
    /// Wants ownership now; events to emit if granted.
    Begin(EventBuf),
    /// Owner only: more events.
    Continue(EventBuf),
    /// Owner only: finished; final events.
    End(EventBuf),
    /// Definitely not this gesture until all fingers lift.
    Fail,
}

/// One gesture's recognizer. The arbiter feeds it frames and ticks and decides ownership.
pub trait Recognizer: Send {
    /// Which recognizer this is.
    fn id(&self) -> RecognizerId;
    /// Higher wins when several propose `Begin` on the same frame.
    fn priority(&self) -> u8;
    /// Finger counts this recognizer can keep handling once it owns the touch.
    fn accepts_count(&self, n: u8) -> bool;
    /// Judges one touch snapshot.
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal;
    /// Called when a deadline from `next_deadline` passes (release delay, tap timeout, momentum).
    fn tick(&mut self, _now: Micros, _cfg: &EngineConfig) -> Proposal {
        Proposal::Idle
    }
    /// When `tick` must next be called, if ever.
    fn next_deadline(&self) -> Option<Micros> {
        None
    }
    /// Lost arbitration or engine reset. Owners that hold a button must have emitted
    /// `Phase::Cancel` via `cancel` first.
    fn reset(&mut self);
    /// Forced cancel while owning (device lost, engine disabled). Default: nothing to release.
    fn cancel(&mut self, _now: Micros) -> EventBuf {
        EventBuf::new()
    }
    /// The gesture is over for the user, but its button is still held in case the fingers return.
    fn in_release_delay(&self) -> bool {
        false
    }
    /// Ends that delay now. Emits the gesture's `End`, or nothing outside a release delay.
    fn end_release_delay(&mut self, _now: Micros) -> EventBuf {
        EventBuf::new()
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
///
/// A stub is inert: `update` proposes nothing and never panics. The arbiter feeds every built
/// recognizer on every frame, and the default configuration builds some of them (for example
/// `Click` through the default middle-click binding), so a `todo!` here would abort the engine on
/// the first touch.
macro_rules! stub_recognizer {
    ($ty:ident, $id:expr, $prio:expr, $counts:pat, $phase:literal, $spec:literal) => {
        #[doc = concat!("Inert until `", $phase, "`: ", $spec, ".")]
        #[derive(Default)]
        pub struct $ty {
            _private: (),
        }

        impl $ty {
            /// An inert recognizer.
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
                $crate::recognizers::Proposal::Idle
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

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::Settings;
    use mp_core::DeviceInfo;

    /// The stubs are built by the default configuration (`Click` through the default middle-click
    /// binding, `ThumbPinch` through launchpad) and fed every frame. They must propose nothing,
    /// and must not panic, for any touch state or tick.
    #[test]
    fn stub_recognizers_stay_idle_and_never_panic() {
        let cfg = EngineConfig::compile(&Settings::default(), &DeviceInfo::mock());
        let state = TouchState::default();
        let mut recognizers: Vec<Box<dyn Recognizer>> = vec![
            Box::new(click::ClickRecognizer::new()),
            Box::new(pinch::PinchRecognizer::new()),
            Box::new(pointer::PointerRecognizer::new()),
            Box::new(rotate::RotateRecognizer::new()),
            Box::new(scroll::ScrollRecognizer::new()),
            Box::new(thumb_pinch::ThumbPinchRecognizer::new()),
        ];
        for r in &mut recognizers {
            assert!(
                matches!(r.update(&state, &cfg), Proposal::Idle),
                "{:?} must propose nothing",
                r.id()
            );
            assert!(matches!(
                r.tick(Micros::from_ms(1_000), &cfg),
                Proposal::Idle
            ));
            assert_eq!(r.next_deadline(), None);
        }
    }
}
