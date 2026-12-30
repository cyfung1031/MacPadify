//! Recognizer contract + one module per gesture. GESTURE_ENGINE.md §4.

use mp_core::Micros;

use crate::config::EngineConfig;
use crate::event::EventBuf;
use crate::tracker::TouchState;

/// Stable ids; also the arbiter's tie-break order (lower wins on equal priority).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RecognizerId {
    /// Swipe in from the right edge.
    EdgeSwipe,
    /// Tap, then drag, with drag lock.
    TapDrag,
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
    /// Something about an *earlier* touch, settled only now (a single two-finger tap, once no
    /// second one followed). Emitted as it is: it competes with nothing in the current touch and
    /// does not use it up.
    Late(EventBuf),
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
    /// Another recognizer won the touch and this one is about to be reset. Returns what it still
    /// owes about an earlier touch (see [`Proposal::Late`]).
    fn overtaken(&mut self, _now: Micros) -> EventBuf {
        EventBuf::new()
    }
    /// The next press of the pad's button is part of this gesture, so Windows must not click
    /// ([`Engine::claims_click`](crate::Engine::claims_click)). Asked of the owner only.
    fn claims_click(&self) -> bool {
        false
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
    if cfg.edge_swipe {
        v.push(Box::new(edge::EdgeSwipeRecognizer::new()));
    }
    if cfg.tap_drag_lock {
        v.push(Box::new(tap_drag::TapDragRecognizer::new()));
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
    if cfg.tap_three_finger || cfg.tap_four_finger || cfg.smart_zoom || cfg.secondary_tap {
        v.push(Box::new(tap::TapRecognizer::new()));
    }
    if cfg.pointer {
        v.push(Box::new(pointer::PointerRecognizer::new()));
    }
    v
}

pub mod click;
pub mod drag;
pub mod edge;
mod pair;
pub mod pinch;
pub mod pointer;
pub mod rotate;
pub mod scroll;
pub mod swipe;
pub mod tap;
pub mod tap_drag;
pub mod thumb_pinch;

/// Helpers for the recognizers' own tests.
#[cfg(test)]
pub(crate) mod testing {
    use mp_config::Settings;
    use mp_core::{DeviceInfo, Frame, Vec2};

    use crate::testkit::Script;
    use crate::{Engine, EngineConfig, GestureEvent, Phase};

    pub fn v(x: f32, y: f32) -> Vec2 {
        Vec2::new(x, y)
    }

    /// The default thresholds with every gesture off.
    pub fn nothing() -> EngineConfig {
        let mut s = Settings::default();
        s.scroll_zoom.smart_zoom = false;
        EngineConfig {
            pointer: false,
            tap_three_finger: false,
            tap_four_finger: false,
            secondary_tap: false,
            secondary_click_bottom_left: false,
            middle_click_three: false,
            force_click_look_up: false,
            scroll: false,
            pinch: false,
            windows_pinch: false,
            rotate: false,
            page_swipe_two: false,
            page_swipe_three: false,
            swipe_fingers: Vec::new(),
            edge_swipe: false,
            thumb_pinch: false,
            three_finger_drag: false,
            tap_drag_lock: false,
            ..EngineConfig::compile(&s, &DeviceInfo::mock())
        }
    }

    /// Two fingers 20 mm apart in the middle of the pad.
    pub fn two() -> Script {
        Script::new().down(&[v(40.0, 30.0), v(60.0, 30.0)])
    }

    /// Plays `script` through an engine, then every deadline that is left.
    pub fn play(cfg: &EngineConfig, script: Script) -> Vec<GestureEvent> {
        play_frames(cfg, &script.frames())
    }

    pub fn play_frames(cfg: &EngineConfig, frames: &[Frame]) -> Vec<GestureEvent> {
        let mut e = Engine::new(cfg.clone());
        let mut out = Vec::new();
        for f in frames {
            while let Some(d) = e.next_deadline().filter(|d| *d <= f.t) {
                e.on_tick(d, &mut out);
            }
            e.on_frame(f, &mut out);
        }
        // Momentum needs some 400 steps at most.
        for _ in 0..1_000 {
            let Some(d) = e.next_deadline() else {
                return out;
            };
            e.on_tick(d, &mut out);
        }
        panic!("deadlines never ran out");
    }

    pub fn phases(ev: &[GestureEvent]) -> Vec<Phase> {
        ev.iter().map(|e| e.phase).collect()
    }
}
