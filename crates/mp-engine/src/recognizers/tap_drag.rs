//! Tap, then touch again and drag, with drag lock (`dragging.style = double_tap_lock`).
//! GESTURE_ENGINE.md §4.8.
//!
//! The button goes down once the second touch has moved further than a tap may: Windows then no
//! longer takes the two touches for a double click. Lifting keeps the button down, so the item
//! can be carried over several strokes. A tap or a press of the pad drops it. The click Windows
//! makes of that tap or press is claimed ([`Recognizer::claims_click`]).
//!
//! Windows' own tap-and-drag is off meanwhile (`mp-config` `system_plan`). Under the Windows
//! pointer engine Windows moves the pointer, and this recognizer only holds the button.

use mp_core::{Micros, Vec2};

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    /// One finger down since then: perhaps the tap.
    First(Micros),
    /// The tap is done; a second touch until then may become the drag.
    Tapped(Micros),
    /// The second touch is down and has not moved yet.
    Second,
    /// The button is down and a finger carries the item.
    Dragging,
    /// The button is down and no finger is.
    Locked,
    /// The button is down; a touch began then that may be the tap that drops the item.
    Touched(Micros),
    /// Not this gesture. Ignored until every finger lifts.
    Failed,
}

/// Tap-and-drag with drag lock. Priority 78.
pub struct TapDragRecognizer {
    state: State,
}

impl TapDragRecognizer {
    /// An idle recognizer.
    pub fn new() -> Self {
        TapDragRecognizer { state: State::Idle }
    }

    fn event(t: Micros, phase: Phase, delta: Vec2) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::Drag { delta },
        }
    }

    fn holding(&self) -> bool {
        matches!(
            self.state,
            State::Dragging | State::Locked | State::Touched(_)
        )
    }

    /// The motion to pass on: one settled finger's, when no one else moves the pointer.
    fn carry(s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let d = s.longest_settled_delta();
        let still = d == Vec2::ZERO || !(d.x.is_finite() && d.y.is_finite());
        if !cfg.pointer || s.count != 1 || s.ids_changed || still {
            return Proposal::Continue(EventBuf::new());
        }
        Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, d)))
    }

    /// The button is down.
    fn hold(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        if s.button {
            self.state = State::Idle;
            return Proposal::End(EventBuf::one(Self::event(s.t, Phase::End, Vec2::ZERO)));
        }
        if let State::Touched(since) = self.state {
            if s.count == 0 {
                if is_tap(s, since, cfg) {
                    self.state = State::Idle;
                    return Proposal::End(EventBuf::one(Self::event(s.t, Phase::End, Vec2::ZERO)));
                }
            } else if s.count > 1 || !is_tap(s, since, cfg) {
                self.state = State::Dragging;
            }
        }
        if s.count == 0 {
            self.state = State::Locked;
            return Proposal::Continue(EventBuf::new());
        }
        if self.state == State::Locked {
            self.state = State::Touched(s.t);
        }
        Self::carry(s, cfg)
    }
}

/// The touch that began at `since` is still short and still enough for a tap. The finger that
/// lifts on this frame counts as well.
fn is_tap(s: &TouchState, since: Micros, cfg: &EngineConfig) -> bool {
    s.t.saturating_sub(since) <= cfg.tap_max_duration
        && s.contacts
            .iter()
            .all(|c| c.total_travel_mm < cfg.tap_max_travel_mm)
}

impl Default for TapDragRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for TapDragRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::TapDrag
    }

    fn priority(&self) -> u8 {
        78
    }

    /// The button stays down whatever the fingers do, until the tap or press that drops the item.
    fn accepts_count(&self, _n: u8) -> bool {
        true
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        if self.holding() {
            return self.hold(s, cfg);
        }
        if s.button || s.count > 1 {
            self.state = State::Failed;
        }
        if matches!(self.state, State::Tapped(until) if s.t >= until) {
            self.state = State::Idle;
        }
        match self.state {
            State::Idle if s.count == 1 => {
                self.state = State::First(s.t);
                Proposal::Possible
            }
            State::First(since) if !is_tap(s, since, cfg) => {
                self.state = if s.count == 0 {
                    State::Idle
                } else {
                    State::Failed
                };
                Proposal::Fail
            }
            State::First(_) if s.count == 0 => {
                let until = Micros(s.t.0.saturating_add(cfg.double_tap_window.0));
                self.state = State::Tapped(until);
                Proposal::Possible
            }
            State::Tapped(_) if s.count == 1 => {
                self.state = State::Second;
                Proposal::Possible
            }
            State::Second => {
                let Some(c) = s.fingers().next() else {
                    self.state = State::Idle;
                    return Proposal::Idle;
                };
                let d = c.pos - c.start_pos;
                if !(c.settled && d.length() >= cfg.tap_max_travel_mm) {
                    return Proposal::Possible;
                }
                self.state = State::Dragging;
                // The button goes down where the pointer is now, not where the touch began.
                Proposal::Begin(EventBuf::one(Self::event(s.t, Phase::Begin, Vec2::ZERO)))
            }
            State::Failed => {
                if s.count == 0 {
                    self.state = State::Idle;
                }
                Proposal::Fail
            }
            _ => Proposal::Possible,
        }
    }

    fn reset(&mut self) {
        self.state = State::Idle;
    }

    fn cancel(&mut self, now: Micros) -> EventBuf {
        let holding = self.holding();
        self.reset();
        if holding {
            EventBuf::one(Self::event(now, Phase::Cancel, Vec2::ZERO))
        } else {
            EventBuf::new()
        }
    }

    fn claims_click(&self) -> bool {
        self.holding()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::testing::*;
    use crate::testkit::Script;

    fn cfg() -> EngineConfig {
        EngineConfig {
            tap_drag_lock: true,
            pointer: true,
            ..nothing()
        }
    }

    const AT: [Vec2; 1] = [Vec2 { x: 40.0, y: 30.0 }];

    /// Tap, touch again, move 15 mm, lift.
    fn drag() -> Script {
        Script::new()
            .down(&AT)
            .hold_ms(56)
            .up_all()
            .hold_ms(80)
            .down(&AT)
            .hold_ms(56)
            .move_all(v(15.0, 0.0), 150)
            .up_all()
    }

    fn drags(ev: &[GestureEvent]) -> Vec<Phase> {
        ev.iter()
            .filter(|e| matches!(e.kind, GestureKind::Drag { .. }) && e.phase != Phase::Change)
            .map(|e| e.phase)
            .collect()
    }

    #[test]
    fn the_item_stays_held_over_strokes_until_a_tap_drops_it() {
        let stroke = drag().hold_ms(2_000);
        assert_eq!(drags(&play(&cfg(), drag().hold_ms(2_000))), [Phase::Begin]);
        let carried = stroke
            .down(&AT)
            .hold_ms(56)
            .move_all(v(15.0, 0.0), 150)
            .up_all()
            .hold_ms(500);
        let ev = play(&cfg(), carried);
        assert_eq!(drags(&ev), [Phase::Begin]);
        let moved = ev.iter().fold(0.0, |x, e| match e.kind {
            GestureKind::Drag { delta } => x + delta.x,
            _ => x,
        });
        assert!((26.0..31.0).contains(&moved), "{moved}");
        let dropped = drag().hold_ms(500).down(&AT).hold_ms(56).up_all();
        assert_eq!(drags(&play(&cfg(), dropped)), [Phase::Begin, Phase::End]);
    }

    #[test]
    fn a_press_drops_the_item_and_its_click_is_claimed() {
        let frames = drag()
            .hold_ms(500)
            .down(&AT)
            .hold_ms(300)
            .press(true)
            .press(false)
            .frames();
        let mut e = crate::Engine::new(cfg());
        let mut out = Vec::new();
        for f in &frames {
            let claimed = e.claims_click();
            e.on_frame(f, &mut out);
            if f.button {
                assert!(claimed, "the hook must swallow this press");
            }
        }
        assert_eq!(drags(&out), [Phase::Begin, Phase::End]);
    }

    #[test]
    fn the_tap_that_drops_the_item_is_claimed_until_windows_has_made_its_click() {
        let mut e = crate::Engine::new(cfg());
        let mut out = Vec::new();
        let frames = drag().hold_ms(500).down(&AT).hold_ms(56).up_all().frames();
        for f in &frames {
            e.on_frame(f, &mut out);
        }
        let lifted = frames.last().unwrap().t;
        assert_eq!(drags(&out), [Phase::Begin, Phase::End]);
        assert!(e.claims_click());
        let until = e.next_deadline().expect("the claim runs out");
        assert!(until > lifted);
        e.on_tick(until, &mut out);
        assert!(!e.claims_click());
    }

    #[test]
    fn a_slow_first_touch_or_a_late_second_one_is_no_drag() {
        let slow = Script::new()
            .down(&AT)
            .hold_ms(400)
            .up_all()
            .hold_ms(80)
            .down(&AT)
            .hold_ms(56)
            .move_all(v(15.0, 0.0), 150)
            .up_all();
        assert!(drags(&play(&cfg(), slow)).is_empty());
        let late = Script::new()
            .down(&AT)
            .hold_ms(56)
            .up_all()
            .hold_ms(500)
            .down(&AT)
            .hold_ms(56)
            .move_all(v(15.0, 0.0), 150)
            .up_all();
        assert!(drags(&play(&cfg(), late)).is_empty());
    }

    #[test]
    fn a_reset_releases_the_button() {
        let mut e = crate::Engine::new(cfg());
        let mut out = Vec::new();
        for f in &drag().frames() {
            e.on_frame(f, &mut out);
        }
        e.reset(Micros::from_ms(5_000), &mut out);
        assert_eq!(drags(&out), [Phase::Begin, Phase::Cancel]);
    }

    #[test]
    fn under_the_windows_pointer_the_drag_moves_nothing_itself() {
        let c = EngineConfig {
            pointer: false,
            ..cfg()
        };
        let ev = play(&c, drag().hold_ms(500).down(&AT).hold_ms(56).up_all());
        assert_eq!(phases(&ev), [Phase::Begin, Phase::End]);
    }
}
