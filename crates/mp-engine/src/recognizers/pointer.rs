//! One-finger pointer motion, when `pointer_engine = macpadify`. GESTURE_ENGINE.md §4.5.
//!
//! - One settled finger moves the pointer, from [`START_MM`] on: a tap does not nudge it.
//! - A second contact is allowed when it only holds the pad's button down, or is a thumb at rest
//!   near the bottom edge. The finger that moves is then the pointer.
//! - The finger left over from a bigger gesture must be alone for [`ALONE`] first. Fingers rarely
//!   lift together, and the last one slides.

use mp_core::{Micros, Vec2};

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::{TouchState, TrackedContact};

/// Motion that tells pointing from a tap, mm.
const START_MM: f32 = 0.3;
/// How long the last finger of a bigger gesture must be alone.
const ALONE: Micros = Micros::from_ms(150);
/// A second contact that has stayed within this distance is resting, mm.
const REST_MM: f32 = 1.0;

/// One-finger pointer. Priority 10.
pub struct PointerRecognizer {
    moving: bool,
    /// The finger being watched and where it was when it was first seen alone.
    from: Option<(u32, Vec2)>,
    /// The touch may be the tap before a drag (`cfg.tap_drag_lock`): when it began.
    down_at: Option<Micros>,
    /// Such a tap has just ended. Until then the next touch may be the drag, so pointing starts
    /// only where that would have begun (`tap_drag`).
    tapped_until: Option<Micros>,
    /// More fingers were down, until this time or until the finger count allows pointing.
    blocked_until: Option<Micros>,
}

impl PointerRecognizer {
    /// A recognizer waiting for a finger.
    pub fn new() -> Self {
        PointerRecognizer {
            moving: false,
            from: None,
            down_at: None,
            tapped_until: None,
            blocked_until: None,
        }
    }

    /// The finger that points, if this touch is a pointing one.
    fn finger<'a>(s: &'a TouchState, cfg: &EngineConfig) -> Option<&'a TrackedContact> {
        if s.count == 1 {
            return s.fingers().next();
        }
        if s.count != 2 {
            return None;
        }
        let rests = |c: &TrackedContact| {
            (c.pos - c.start_pos).length() <= REST_MM
                && cfg.pad_size_mm.y - c.pos.y <= cfg.thumb_zone_mm
        };
        let step = |c: &TrackedContact| (c.pos - c.prev_pos).length();
        let mut fingers = s.fingers();
        let (a, b) = (fingers.next()?, fingers.next()?);
        if s.button {
            return Some(if step(b) > step(a) { b } else { a });
        }
        match (rests(a), rests(b)) {
            (true, false) => Some(b),
            (false, true) => Some(a),
            _ => None,
        }
    }

    fn event(t: Micros, phase: Phase, delta: Vec2) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::PointerMove { delta },
        }
    }
}

impl Default for PointerRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for PointerRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Pointer
    }

    fn priority(&self) -> u8 {
        10
    }

    /// `update` ends the motion itself on a count that is no pointing.
    fn accepts_count(&self, n: u8) -> bool {
        n <= 2
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let finger = Self::finger(s, cfg).filter(|c| c.settled).copied();
        if self.moving {
            let Some(c) = finger else {
                // A finger that has just landed next to the pointing one is not judged yet.
                if s.count == 2 && s.fingers().any(|c| !c.settled) {
                    return Proposal::Continue(EventBuf::new());
                }
                self.reset();
                return Proposal::End(EventBuf::one(Self::event(s.t, Phase::End, Vec2::ZERO)));
            };
            let d = c.pos - c.prev_pos;
            if d == Vec2::ZERO || !(d.x.is_finite() && d.y.is_finite()) {
                return Proposal::Continue(EventBuf::new());
            }
            return Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, d)));
        }
        if s.count == 0 {
            let tapped = cfg.tap_drag_lock
                && self
                    .down_at
                    .is_some_and(|t| s.t.saturating_sub(t) <= cfg.tap_max_duration);
            let until = if tapped {
                Some(Micros(s.t.0.saturating_add(cfg.double_tap_window.0)))
            } else {
                self.tapped_until.filter(|t| s.t < *t)
            };
            self.reset();
            self.tapped_until = until;
            return Proposal::Idle;
        }
        self.down_at.get_or_insert(s.t);
        if s.count > 1 && !s.button {
            self.blocked_until = Some(Micros(u64::MAX));
        } else if self.blocked_until == Some(Micros(u64::MAX))
            || (self.blocked_until.is_none() && self.from.is_none() && s.session_max_count > 1)
        {
            self.blocked_until = Some(Micros(s.t.0.saturating_add(ALONE.0)));
        }
        let resting_thumb = s.count == 2 && finger.is_some();
        if !resting_thumb && !s.button && self.blocked_until.is_some_and(|t| s.t < t) {
            self.from = None;
            return Proposal::Possible;
        }
        let Some(c) = finger else {
            self.from = None;
            return Proposal::Possible;
        };
        let from = match self.from {
            Some((id, from)) if id == c.id => from,
            _ => {
                self.from = Some((c.id, c.pos));
                return Proposal::Possible;
            }
        };
        let start = match self.tapped_until {
            Some(_) => cfg.tap_max_travel_mm,
            None => START_MM,
        };
        let moved = (c.pos - from).length() >= start;
        if !moved {
            return Proposal::Possible;
        }
        self.moving = true;
        let mut out = EventBuf::one(Self::event(s.t, Phase::Begin, Vec2::ZERO));
        out.push(Self::event(s.t, Phase::Change, c.pos - from));
        Proposal::Begin(out)
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::testing::*;
    use crate::testkit::Script;

    fn cfg() -> EngineConfig {
        EngineConfig {
            pointer: true,
            scroll: true,
            ..nothing()
        }
    }

    fn moved(ev: &[GestureEvent]) -> Vec2 {
        ev.iter().fold(Vec2::ZERO, |sum, e| match e.kind {
            GestureKind::PointerMove { delta } => sum + delta,
            _ => sum,
        })
    }

    fn one() -> Script {
        Script::new().down(&[v(40.0, 30.0)])
    }

    #[test]
    fn one_finger_moves_the_pointer_the_whole_distance() {
        let ev = play(
            &cfg(),
            one().hold_ms(60).move_all(v(20.0, 5.0), 200).up_all(),
        );
        assert_eq!(phases(&ev)[..2], [Phase::Begin, Phase::Change]);
        assert_eq!(ev.last().map(|e| e.phase), Some(Phase::End));
        let d = moved(&ev);
        assert!((d - v(20.0, 5.0)).length() < 0.1, "{d:?}");
    }

    #[test]
    fn a_tap_does_not_nudge_the_pointer() {
        let ev = play(&cfg(), one().hold_ms(60).move_all(v(0.2, 0.0), 40).up_all());
        assert!(ev.is_empty());
    }

    #[test]
    fn the_finger_left_from_a_scroll_moves_nothing_at_first() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 10.0), 100)
            .up(1)
            .move_all(v(0.0, 5.0), 80)
            .up_all();
        assert_eq!(moved(&play(&cfg(), script)), Vec2::ZERO);
    }

    #[test]
    fn a_thumb_at_rest_does_not_stop_the_pointer() {
        let script = Script::new()
            .down(&[v(50.0, 60.0)])
            .hold_ms(60)
            .down(&[v(40.0, 25.0)])
            .hold_ms(60)
            .move_one(1, v(15.0, 0.0), 160)
            .up_all();
        let d = moved(&play(&cfg(), script));
        assert!(d.x > 13.0, "{d:?}");
    }

    #[test]
    fn a_second_finger_drags_while_the_first_holds_the_button() {
        let script = one()
            .hold_ms(60)
            .press(true)
            .down(&[v(60.0, 30.0)])
            .hold_ms(60)
            .move_one(1, v(15.0, 0.0), 160)
            .press(false)
            .up_all();
        let ev = play(&cfg(), script);
        assert!(moved(&ev).x > 13.0);
        assert!(ev
            .iter()
            .all(|e| matches!(e.kind, GestureKind::PointerMove { .. })));
    }
}
