//! Two-finger pinch zoom, when `scroll_engine = macpadify`. GESTURE_ENGINE.md §4.4.
//!
//! Begins once the distance between two settled fingers has changed by `pinch_min_scale`. Each
//! `Change` carries the scale since the previous event, so their product is the whole zoom.

use mp_core::Micros;

use super::pair::{settled_pair, span, Anchor};
use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// Fingers closer than this, mm, are measured as this far apart: at a few millimetres the noise of
/// the sensor is a large part of the distance.
const MIN_SPAN_MM: f32 = 8.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Waiting,
    Watching(Anchor),
    /// Zooming; the distance at the last event, mm.
    Zooming(Anchor, f32),
    Done,
}

/// Two-finger pinch. Priority 55, accepts exactly 2 fingers.
pub struct PinchRecognizer {
    state: State,
}

impl PinchRecognizer {
    /// A recognizer waiting for two fingers.
    pub fn new() -> Self {
        PinchRecognizer {
            state: State::Waiting,
        }
    }

    fn event(t: Micros, phase: Phase, scale: f32) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::Pinch { scale },
        }
    }
}

impl Default for PinchRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for PinchRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Pinch
    }

    fn priority(&self) -> u8 {
        55
    }

    fn accepts_count(&self, n: u8) -> bool {
        n == 2
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let pair = settled_pair(s).filter(|_| !s.button);
        if let State::Zooming(a, last) = self.state {
            let Some(pair) = pair.filter(|p| a.holds(p)) else {
                self.state = State::Done;
                return Proposal::End(EventBuf::one(Self::event(s.t, Phase::End, 1.0)));
            };
            let now = span(&pair).length().max(MIN_SPAN_MM);
            if !now.is_finite() || now == last {
                return Proposal::Continue(EventBuf::new());
            }
            self.state = State::Zooming(a, now);
            return Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, now / last)));
        }
        if s.count == 0 {
            self.state = State::Waiting;
            return Proposal::Idle;
        }
        if s.button || s.session_max_count > 2 {
            self.state = State::Done;
        }
        if self.state == State::Done {
            return Proposal::Fail;
        }
        let Some(pair) = pair else {
            self.state = State::Waiting;
            return Proposal::Possible;
        };
        let anchor = match self.state {
            State::Watching(a) if a.holds(&pair) => a,
            _ => {
                self.state = State::Watching(Anchor::at(&pair, s.t));
                return Proposal::Possible;
            }
        };
        let from = anchor.span().length().max(MIN_SPAN_MM);
        let now = span(&pair).length().max(MIN_SPAN_MM);
        // Fingers that go the same way at different speeds are a scroll.
        let scrolls = anchor.pan(&pair).is_some();
        // False for a scale that is not a number.
        let pinched = (now / from - 1.0).abs() >= cfg.pinch_min_scale;
        if scrolls || !pinched {
            return Proposal::Possible;
        }
        // The change up to here was needed to tell; zooming starts from this distance.
        self.state = State::Zooming(anchor, now);
        Proposal::Begin(EventBuf::one(Self::event(s.t, Phase::Begin, 1.0)))
    }

    fn reset(&mut self) {
        self.state = State::Waiting;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::testing::*;

    fn cfg() -> EngineConfig {
        EngineConfig {
            pinch: true,
            scroll: true,
            rotate: true,
            ..nothing()
        }
    }

    fn zoom(ev: &[GestureEvent]) -> f32 {
        ev.iter()
            .map(|e| match e.kind {
                GestureKind::Pinch { scale } => scale,
                _ => panic!("only a pinch was made: {e:?}"),
            })
            .product()
    }

    #[test]
    fn spreading_zooms_in_and_closing_zooms_out() {
        // 20 mm apart → 40 mm. 12 % decides that it is a pinch, the rest is delivered.
        let open = two().hold_ms(60).spread(10.0, 200).up_all();
        let ev = play(&cfg(), open);
        assert_eq!(ev[0].phase, Phase::Begin);
        assert_eq!(ev.last().map(|e| e.phase), Some(Phase::End));
        assert!((1.6..1.8).contains(&zoom(&ev)), "{}", zoom(&ev));

        let close = crate::testkit::Script::new()
            .down(&[v(30.0, 30.0), v(70.0, 30.0)])
            .hold_ms(60)
            .spread(-10.0, 200)
            .up_all();
        let out = zoom(&play(&cfg(), close));
        assert!((0.5..0.62).contains(&out), "{out}");
    }

    #[test]
    fn one_finger_may_stay_put() {
        let script = two().hold_ms(60).move_one(1, v(20.0, 0.0), 200).up_all();
        assert!(zoom(&play(&cfg(), script)) > 1.5);
    }

    #[test]
    fn an_uneven_scroll_is_no_pinch() {
        let c = EngineConfig {
            scroll: false,
            rotate: false,
            ..cfg()
        };
        let script = two()
            .hold_ms(60)
            .move_each(&[v(5.0, 0.0), v(15.0, 0.0)], 200)
            .up_all();
        assert!(play(&c, script).is_empty());
    }

    #[test]
    fn a_third_finger_ends_the_zoom() {
        let script = two()
            .hold_ms(60)
            .spread(10.0, 200)
            .down(&[v(50.0, 50.0)])
            .hold_ms(60)
            .up_all();
        let ev = play(&cfg(), script);
        assert_eq!(ev.iter().filter(|e| e.phase == Phase::End).count(), 1);
    }
}
