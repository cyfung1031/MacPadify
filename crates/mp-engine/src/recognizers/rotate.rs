//! Two-finger rotation, one event at `rotate_min_deg`. GESTURE_ENGINE.md §4.4.

use mp_core::Vec2;

use super::pair::{settled_pair, span, Anchor};
use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase, RotateDir};
use crate::tracker::TouchState;

/// Fingers closer than this have no reliable angle, mm.
const MIN_SPAN_MM: f32 = 10.0;
/// Fingers that went this far the same way are scrolling, mm. A long scroll with fingers of
/// unequal speed turns the pair as well.
const PAN_MM: f32 = 3.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Waiting,
    /// The pair, the angle turned so far (degrees, clockwise positive) and its last direction.
    Watching(Anchor, f32, Vec2),
    Done,
}

/// Two-finger rotate. Priority 45.
pub struct RotateRecognizer {
    state: State,
}

impl RotateRecognizer {
    /// A recognizer waiting for two fingers.
    pub fn new() -> Self {
        RotateRecognizer {
            state: State::Waiting,
        }
    }
}

impl Default for RotateRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for RotateRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Rotate
    }

    fn priority(&self) -> u8 {
        45
    }

    fn accepts_count(&self, n: u8) -> bool {
        n == 2
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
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
        let Some(pair) = settled_pair(s) else {
            self.state = State::Waiting;
            return Proposal::Possible;
        };
        let now = span(&pair);
        let (anchor, turned, last) = match self.state {
            State::Watching(a, turned, last) if a.holds(&pair) => (a, turned, last),
            _ => {
                self.state = State::Watching(Anchor::at(&pair, s.t), 0.0, now);
                return Proposal::Possible;
            }
        };
        if anchor.pan(&pair).is_some_and(|p| p.length() >= PAN_MM) {
            self.state = State::Done;
            return Proposal::Fail;
        }
        let apart = now.length() >= MIN_SPAN_MM;
        if !apart {
            return Proposal::Possible;
        }
        // The angle between two frames is small, so it never wraps. +y points down the pad:
        // a positive cross product turns clockwise.
        let step = (last.x * now.y - last.y * now.x).atan2(last.x * now.x + last.y * now.y);
        let turned = turned + step.to_degrees();
        self.state = State::Watching(anchor, turned, now);
        let enough = turned.abs() >= cfg.rotate_min_deg;
        if !enough {
            return Proposal::Possible;
        }
        self.state = State::Done;
        Proposal::Begin(EventBuf::one(GestureEvent {
            t: s.t,
            phase: Phase::Discrete,
            kind: GestureKind::Rotate {
                dir: if turned > 0.0 {
                    RotateDir::Clockwise
                } else {
                    RotateDir::CounterClockwise
                },
            },
        }))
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
            rotate: true,
            ..nothing()
        }
    }

    fn dirs(ev: &[GestureEvent]) -> Vec<RotateDir> {
        ev.iter()
            .map(|e| match e.kind {
                GestureKind::Rotate { dir } => dir,
                _ => panic!("{e:?}"),
            })
            .collect()
    }

    #[test]
    fn a_turn_fires_once_in_its_direction() {
        // The right finger goes down the pad, the left one up: clockwise.
        let cw = two()
            .hold_ms(60)
            .move_each(&[v(0.0, -10.0), v(0.0, 10.0)], 200)
            .up_all();
        assert_eq!(dirs(&play(&cfg(), cw)), [RotateDir::Clockwise]);
        let ccw = two()
            .hold_ms(60)
            .move_each(&[v(0.0, 10.0), v(0.0, -10.0)], 200)
            .up_all();
        assert_eq!(dirs(&play(&cfg(), ccw)), [RotateDir::CounterClockwise]);
    }

    #[test]
    fn a_small_turn_and_a_long_uneven_scroll_do_nothing() {
        let small = two()
            .hold_ms(60)
            .move_each(&[v(0.0, -2.0), v(0.0, 2.0)], 200)
            .up_all();
        assert!(play(&cfg(), small).is_empty());
        let scroll = two()
            .hold_ms(60)
            .move_each(&[v(0.0, 12.0), v(0.0, 28.0)], 300)
            .up_all();
        assert!(play(&cfg(), scroll).is_empty());
    }
}
