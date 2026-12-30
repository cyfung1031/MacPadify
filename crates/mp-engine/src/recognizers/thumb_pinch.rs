//! Thumb and three fingers closing (Launchpad) or spreading (Show Desktop). GESTURE_ENGINE.md §4.7.
//!
//! The hand is every touching contact, thumb or not: whether the tracker tells the thumb apart
//! depends on where it landed. What makes the gesture is that the contacts move against each
//! other. `hand_opposes` tells it from a swipe or a drag, which also ask it before they begin.

use mp_core::{Micros, Vec2};

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// The hand closes or opens by this part of its size.
const MIN_CHANGE: f32 = 0.25;
/// One contact has gone at least this far against the others, mm…
const OPPOSE_MM: f32 = 0.4;
/// …and at least this part of how far they went.
const OPPOSE_SHARE: f32 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    Waiting,
    /// This many contacts, whose mean distance to their centre was this, mm.
    Watching(usize, f32),
    Done,
}

/// Thumb-and-fingers pinch. Priority 70.
pub struct ThumbPinchRecognizer {
    state: State,
    /// The size of this hand when it was first watched: how many contacts, and when the last of them
    /// came down. A followed swipe may own the touch until the hand turns out to close.
    first: Option<(usize, Micros, f32)>,
}

impl ThumbPinchRecognizer {
    /// A recognizer waiting for a hand.
    pub fn new() -> Self {
        ThumbPinchRecognizer {
            state: State::Waiting,
            first: None,
        }
    }
}

impl Default for ThumbPinchRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

/// Whether this can be a thumb with three (or all four) fingers.
fn is_hand(n: usize) -> bool {
    (4..=5).contains(&n)
}

/// Mean distance of the touching contacts to their centre, mm.
fn hand_size(s: &TouchState) -> f32 {
    let n = s.touching().count().max(1) as f32;
    let sum = s.touching().fold(Vec2::ZERO, |a, c| a + c.pos);
    let centre = sum.scale(1.0 / n);
    s.touching().map(|c| c.pos.dist(centre)).sum::<f32>() / n
}

/// Whether one contact of a four- or five-contact hand moves against the rest: the hand closes or
/// opens. False for a hand that moves as one, whether or not its thumb rests.
pub(crate) fn hand_opposes(s: &TouchState) -> bool {
    let n = s.touching().count();
    if !is_hand(n) {
        return false;
    }
    let sum = s
        .touching()
        .fold(Vec2::ZERO, |a, c| a + (c.pos - c.start_pos));
    s.touching().any(|c| {
        let own = c.pos - c.start_pos;
        let rest = (sum - own).scale(1.0 / (n - 1) as f32);
        let len = rest.length();
        let along = (own.x * rest.x + own.y * rest.y) / len;
        len >= OPPOSE_MM && along <= -OPPOSE_MM.max(OPPOSE_SHARE * len)
    })
}

impl Recognizer for ThumbPinchRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::ThumbPinch
    }

    fn priority(&self) -> u8 {
        70
    }

    /// One-shot: it never owns a touch.
    fn accepts_count(&self, n: u8) -> bool {
        (3..=5).contains(&n)
    }

    fn update(&mut self, s: &TouchState, _cfg: &EngineConfig) -> Proposal {
        let n = s.touching().count();
        if s.count == 0 {
            self.state = State::Waiting;
            return Proposal::Idle;
        }
        if s.button || n > 5 {
            self.state = State::Done;
        }
        let from = match self.state {
            State::Done => return Proposal::Fail,
            State::Watching(m, from) if m == n => from,
            State::Watching(m, _) if m > n => {
                self.state = State::Done;
                return Proposal::Fail;
            }
            _ => {
                self.state = State::Waiting;
                if is_hand(n) && s.touching().all(|c| c.settled) {
                    let since = s.touching().map(|c| c.down_at).max().unwrap_or(s.t);
                    let size = match self.first {
                        Some((m, t, size)) if (m, t) == (n, since) => size,
                        _ => hand_size(s),
                    };
                    self.first = Some((n, since, size));
                    self.state = State::Watching(n, size);
                }
                return Proposal::Possible;
            }
        };
        let ratio = hand_size(s) / from;
        let inward = ratio <= 1.0 - MIN_CHANGE;
        // Positive form: a zero size gives no finite ratio and never fires.
        if !(ratio.is_finite() && (inward || ratio >= 1.0 + MIN_CHANGE) && hand_opposes(s)) {
            return Proposal::Possible;
        }
        self.state = State::Done;
        Proposal::Begin(EventBuf::one(GestureEvent {
            t: s.t,
            phase: Phase::Discrete,
            kind: GestureKind::ThumbPinch { inward },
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
    use crate::testkit::Script;

    /// Everything that could mistake a closing hand for its own gesture.
    fn cfg() -> EngineConfig {
        EngineConfig {
            thumb_pinch: true,
            three_finger_drag: true,
            swipe_fingers: vec![4],
            ..nothing()
        }
    }

    fn hand(thumb_y: f32) -> Script {
        Script::new().down(&[
            v(32.0, 20.0),
            v(48.0, 16.0),
            v(64.0, 20.0),
            v(40.0, thumb_y),
        ])
    }

    #[test]
    fn closing_and_opening_fire_once_with_the_thumb_in_its_zone_or_above_it() {
        for thumb_y in [44.0, 60.0] {
            let close = hand(thumb_y).hold_ms(60).spread(-12.0, 250).up_all();
            let ev = play(&cfg(), close);
            assert_eq!(ev.len(), 1, "thumb at {thumb_y}: {ev:?}");
            assert_eq!(ev[0].kind, GestureKind::ThumbPinch { inward: true });
        }
        let open =
            Script::new().down(&[v(42.0, 30.0), v(50.0, 28.0), v(58.0, 30.0), v(46.0, 42.0)]);
        let ev = play(&cfg(), open.hold_ms(60).spread(10.0, 250).up_all());
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(ev[0].kind, GestureKind::ThumbPinch { inward: false });
    }

    #[test]
    fn a_swipe_or_drag_of_the_whole_hand_is_not_a_pinch() {
        let ev = play(
            &cfg(),
            hand(40.0).hold_ms(60).move_all(v(0.0, -14.0), 200).up_all(),
        );
        let follows = |e: &GestureEvent| matches!(e.kind, GestureKind::Follow { fingers: 4, .. });
        assert!(ev.iter().all(follows), "{ev:?}");
        assert_eq!(ev.last().unwrap().phase, Phase::End);
        // A resting thumb that stays put: the drag begins as it does without the pinch.
        let drag = hand(60.0)
            .hold_ms(60)
            .move_each(
                &[v(20.0, 0.0), v(20.0, 0.0), v(20.0, 0.0), v(0.0, 0.0)],
                200,
            )
            .up_all();
        let ev = play(&cfg(), drag);
        assert!(matches!(ev[0].kind, GestureKind::Drag { .. }), "{ev:?}");
    }

    #[test]
    fn a_hand_that_barely_closes_does_nothing() {
        let ev = play(&cfg(), hand(44.0).hold_ms(60).spread(-2.0, 250).up_all());
        assert!(ev.is_empty(), "{ev:?}");
    }
}
