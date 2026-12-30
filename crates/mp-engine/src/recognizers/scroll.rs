//! Two-finger scrolling with momentum, and the two-finger page swipe, when
//! `scroll_engine = macpadify`. GESTURE_ENGINE.md §4.3.
//!
//! - Begins once both settled fingers have gone the same way for `START_MM`. The motion until
//!   then is delivered with the first event, so nothing is lost.
//! - The page swipe is a quick sideways flick: `swipe_min_distance_mm` within `FLICK_MAX`.
//!   Sideways motion therefore waits that long, at most, before it scrolls.
//! - The gesture belongs to the two fingers it began with. A palm that lands later is ignored.
//! - When both fingers have lifted, momentum continues from the speed of the last
//!   `SPEED_WINDOW`. It decays with `cfg.momentum_tau` and stops at a new touch, a key press
//!   (`end_release_delay`), or below `STOP_SPEED`.

use arrayvec::ArrayVec;
use mp_core::geom::Direction;
use mp_core::{Micros, Vec2};

use super::edge::from_right_edge;
use super::pair::{settled_pair, Anchor};
use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// Common motion of the pair that starts a scroll, mm.
const START_MM: f32 = 1.0;
/// Longest time from the first motion to a page swipe's full distance.
const FLICK_MAX: Micros = Micros::from_ms(150);
/// One axis must lead by this factor at the start for the scroll to keep to it.
const AXIS_LOCK_RATIO: f32 = 2.0;
/// Motion across the locked axis, mm, before a change of direction frees the scroll.
const AXIS_FREE_MM: f32 = 4.0;
/// The release speed is measured over the last this long.
const SPEED_WINDOW: Micros = Micros::from_ms(50);
/// Motion samples closer together than this are joined, so a fast pad fits the buffer.
const SAMPLE_STEP: Micros = Micros::from_ms(4);
/// Fingers rarely lift on the same report: the second may follow this much later.
const LIFT_GAP: Micros = Micros::from_ms(60);
/// A lift reported within this of the last motion follows it directly: the fingers did not stop.
const LIFT_REPORT: Micros = Micros::from_ms(16);
/// Slowest release that coasts, mm/ms. Slower is a finger that had come to rest.
const COAST_MIN_SPEED: f32 = 0.05;
/// Fastest coasting speed, mm/ms. No hand is faster; a bad sample may be.
const COAST_MAX_SPEED: f32 = 5.0;
/// Momentum ends below this speed, mm/ms.
const STOP_SPEED: f32 = 0.02;
/// Time between momentum events.
const COAST_STEP: Micros = Micros::from_ms(8);

/// Samples in one [`SPEED_WINDOW`], with room for the one that straddles its start.
const SAMPLES: usize = (SPEED_WINDOW.0 / SAMPLE_STEP.0) as usize + 2;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Axis {
    Free,
    Horizontal,
    Vertical,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum State {
    /// No settled pair yet.
    Waiting,
    /// A settled pair that has not moved as one yet.
    Watching(Anchor),
    /// Scrolling with these two fingers.
    Scrolling([u32; 2]),
    /// One of the two has lifted; the other is expected to follow by `until`.
    Lifting { until: Micros },
    /// Both have lifted: momentum at velocity `v` (mm/ms), last delivered at `at`.
    Coasting { v: Vec2, at: Micros },
    /// Not a scroll. Ignored until every finger lifts.
    Done,
}

/// Two-finger scroll, momentum and page swipe. Priority 50.
pub struct ScrollRecognizer {
    state: State,
    axis: Axis,
    /// Motion across the locked axis since the scroll began, mm.
    across: f32,
    /// When the pair last moved.
    moved_at: Micros,
    /// Recent motion of the pair: when a sample began, and how far it went.
    recent: ArrayVec<(Micros, Vec2), SAMPLES>,
    /// Release velocity, measured when the first finger lifted.
    release: Vec2,
}

impl ScrollRecognizer {
    /// A recognizer waiting for two fingers.
    pub fn new() -> Self {
        ScrollRecognizer {
            state: State::Waiting,
            axis: Axis::Free,
            across: 0.0,
            moved_at: Micros::ZERO,
            recent: ArrayVec::new(),
            release: Vec2::ZERO,
        }
    }

    fn event(t: Micros, phase: Phase, delta: Vec2, momentum: bool) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::Scroll { delta, momentum },
        }
    }

    fn end(&mut self, t: Micros) -> Proposal {
        let momentum = matches!(self.state, State::Coasting { .. });
        self.reset();
        Proposal::End(EventBuf::one(Self::event(
            t,
            Phase::End,
            Vec2::ZERO,
            momentum,
        )))
    }

    /// `Waiting`/`Watching`: not the owner yet.
    fn watch(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        if s.button || s.count > 2 || s.session_max_count > 2 {
            self.state = State::Done;
            return Proposal::Fail;
        }
        let Some(pair) = settled_pair(s) else {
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
        if cfg.windows_pinch && anchor.pinched(&pair, cfg.pinch_min_scale) {
            // Windows zooms with this touch, also when the hand drifts later.
            self.state = State::Done;
            return Proposal::Fail;
        }
        let Some(pan) = anchor.pan(&pair).filter(|p| p.length() >= START_MM) else {
            // The flick is timed from the first motion, not from when the fingers came to rest.
            if anchor
                .pan(&pair)
                .is_none_or(|p| p.length() < 0.5 * START_MM)
            {
                if let State::Watching(a) = &mut self.state {
                    a.t = s.t;
                }
            }
            return Proposal::Possible;
        };
        let sideways = pan.x.abs() >= cfg.swipe_direction_ratio * pan.y.abs();
        if sideways && cfg.page_swipe_two {
            if pan.x.abs() >= cfg.swipe_min_distance_mm {
                if s.t.saturating_sub(anchor.t) <= FLICK_MAX {
                    self.state = State::Done;
                    return Proposal::Begin(EventBuf::one(GestureEvent {
                        t: s.t,
                        phase: Phase::Discrete,
                        kind: GestureKind::PageSwipe {
                            dir: if pan.x < 0.0 {
                                Direction::Left
                            } else {
                                Direction::Right
                            },
                            fingers: 2,
                        },
                    }));
                }
            } else if s.t.saturating_sub(anchor.t) < FLICK_MAX {
                return Proposal::Possible;
            }
        }
        // A pull in from the right edge belongs to `EdgeSwipe` while it still can become one.
        if cfg.edge_swipe
            && sideways
            && pan.x < 0.0
            && pan.x.abs() < cfg.swipe_min_distance_mm
            && pair.iter().all(|c| from_right_edge(c.start_pos, cfg))
        {
            return Proposal::Possible;
        }
        if !cfg.scroll {
            return Proposal::Possible;
        }
        self.axis = if pan.x.abs() >= AXIS_LOCK_RATIO * pan.y.abs() {
            Axis::Horizontal
        } else if pan.y.abs() >= AXIS_LOCK_RATIO * pan.x.abs() {
            Axis::Vertical
        } else {
            Axis::Free
        };
        self.across = 0.0;
        self.recent.clear();
        self.state = State::Scrolling(anchor.ids);
        self.note(s, s.centroid_delta);
        let mut out = EventBuf::one(Self::event(s.t, Phase::Begin, Vec2::ZERO, false));
        out.push(Self::event(s.t, Phase::Change, self.on_axis(pan), false));
        Proposal::Begin(out)
    }

    /// Records `d`, travelled since the previous frame.
    fn note(&mut self, s: &TouchState, d: Vec2) {
        self.moved_at = s.t;
        let from = s.t.saturating_sub(s.dt);
        match self.recent.last_mut() {
            Some((t, sum)) if from.0 < t.0.saturating_add(SAMPLE_STEP.0) => *sum += d,
            _ => {
                if self.recent.is_full() {
                    self.recent.remove(0);
                }
                self.recent.push((from, d));
            }
        }
    }

    /// The pair's velocity over the last [`SPEED_WINDOW`] before `now`, mm/ms.
    fn velocity(&self, now: Micros) -> Vec2 {
        let since = now.saturating_sub(SPEED_WINDOW);
        let mut sum = Vec2::ZERO;
        let mut first = None;
        for (t, d) in self.recent.iter().filter(|(t, _)| *t >= since) {
            first.get_or_insert(*t);
            sum += *d;
        }
        let Some(first) = first else {
            return Vec2::ZERO;
        };
        // The report that says a finger lifted carries no motion of its own.
        let end = if now.saturating_sub(self.moved_at) <= LIFT_REPORT {
            self.moved_at
        } else {
            now
        };
        let ms = end.saturating_sub(first).as_ms_f32().max(8.0);
        let v = self.on_axis(sum.scale(1.0 / ms));
        let speed = v.length();
        if !speed.is_finite() {
            Vec2::ZERO
        } else if speed > COAST_MAX_SPEED {
            v.scale(COAST_MAX_SPEED / speed)
        } else {
            v
        }
    }

    /// `d` without the part across the locked axis.
    fn on_axis(&self, d: Vec2) -> Vec2 {
        match self.axis {
            Axis::Free => d,
            Axis::Horizontal => Vec2::new(d.x, 0.0),
            Axis::Vertical => Vec2::new(0.0, d.y),
        }
    }

    /// Frees the scroll from its axis when the fingers have turned the other way.
    fn turn(&mut self, d: Vec2) {
        let split = |v: Vec2, axis| match axis {
            Axis::Horizontal => (v.x, v.y),
            _ => (v.y, v.x),
        };
        if self.axis == Axis::Free {
            return;
        }
        self.across += split(d, self.axis).1;
        let recent = self.recent.iter().fold(Vec2::ZERO, |a, (_, d)| a + *d);
        let (along, across) = split(recent, self.axis);
        if self.across.abs() >= AXIS_FREE_MM && across.abs() >= along.abs() {
            self.axis = Axis::Free;
        }
    }

    fn scroll(&mut self, s: &TouchState, ids: [u32; 2]) -> Proposal {
        if s.button {
            return self.end(s.t);
        }
        let mut both = s.fingers().filter(|c| ids.contains(&c.id));
        let (Some(a), Some(b)) = (both.next(), both.next()) else {
            self.release = self.velocity(s.t);
            self.state = State::Lifting {
                until: Micros(s.t.0.saturating_add(LIFT_GAP.0)),
            };
            return self.lift(s, None);
        };
        let d = ((a.pos - a.prev_pos) + (b.pos - b.prev_pos)).scale(0.5);
        if !(d.x.is_finite() && d.y.is_finite()) || d == Vec2::ZERO {
            return Proposal::Continue(EventBuf::new());
        }
        self.note(s, d);
        self.turn(d);
        let d = self.on_axis(d);
        if d == Vec2::ZERO {
            return Proposal::Continue(EventBuf::new());
        }
        Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, d, false)))
    }

    /// One or both fingers are up. `tau` is `None` on the frame the first one lifted.
    fn lift(&mut self, s: &TouchState, until: Option<Micros>) -> Proposal {
        if s.count > 0 {
            return if until.is_some_and(|u| s.t >= u) {
                self.end(s.t)
            } else {
                Proposal::Continue(EventBuf::new())
            };
        }
        if self.release.length() < COAST_MIN_SPEED {
            return self.end(s.t);
        }
        self.state = State::Coasting {
            v: self.release,
            at: s.t,
        };
        Proposal::Continue(EventBuf::new())
    }

    /// Delivers momentum up to `now`.
    fn coast(&mut self, now: Micros, v: Vec2, at: Micros, tau: Option<Micros>) -> Proposal {
        let Some(tau) = tau.map(Micros::as_ms_f32).filter(|t| *t > 0.0) else {
            return self.end(now);
        };
        let left = (-now.saturating_sub(at).as_ms_f32() / tau).exp();
        let next = v.scale(left);
        let d = v.scale(tau * (1.0 - left));
        if next.length() < STOP_SPEED {
            return self.end(now);
        }
        self.state = State::Coasting { v: next, at: now };
        Proposal::Continue(EventBuf::one(Self::event(now, Phase::Change, d, true)))
    }
}

impl Default for ScrollRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for ScrollRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Scroll
    }

    fn priority(&self) -> u8 {
        50
    }

    /// The scroll follows its two fingers whatever else lands, and coasts with none.
    fn accepts_count(&self, _n: u8) -> bool {
        true
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        match self.state {
            State::Coasting { .. } if s.count > 0 => self.end(s.t),
            State::Coasting { v, at } => {
                if s.t >= Micros(at.0.saturating_add(COAST_STEP.0)) {
                    self.coast(s.t, v, at, cfg.momentum_tau)
                } else {
                    Proposal::Continue(EventBuf::new())
                }
            }
            State::Scrolling(ids) => self.scroll(s, ids),
            State::Lifting { until } => self.lift(s, Some(until)),
            _ if s.count == 0 => {
                self.state = State::Waiting;
                Proposal::Idle
            }
            State::Done => Proposal::Fail,
            State::Waiting | State::Watching(_) => self.watch(s, cfg),
        }
    }

    fn tick(&mut self, now: Micros, cfg: &EngineConfig) -> Proposal {
        match self.state {
            State::Coasting { v, at } => self.coast(now, v, at, cfg.momentum_tau),
            State::Lifting { until } if now >= until => self.end(until),
            _ => Proposal::Idle,
        }
    }

    fn next_deadline(&self) -> Option<Micros> {
        match self.state {
            State::Coasting { at, .. } => Some(Micros(at.0.saturating_add(COAST_STEP.0))),
            State::Lifting { until } => Some(until),
            _ => None,
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }

    /// A key press stops the momentum: Ctrl with a turning wheel would zoom.
    fn in_release_delay(&self) -> bool {
        matches!(self.state, State::Coasting { .. })
    }

    fn end_release_delay(&mut self, now: Micros) -> EventBuf {
        if !self.in_release_delay() {
            return EventBuf::new();
        }
        self.reset();
        EventBuf::one(Self::event(now, Phase::End, Vec2::ZERO, true))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::testing::*;

    fn cfg() -> EngineConfig {
        EngineConfig {
            scroll: true,
            momentum_tau: Some(Micros::from_ms(325)),
            ..nothing()
        }
    }

    fn total(ev: &[GestureEvent], momentum: bool) -> Vec2 {
        ev.iter().fold(Vec2::ZERO, |sum, e| match e.kind {
            GestureKind::Scroll { delta, momentum: m } if m == momentum => sum + delta,
            _ => sum,
        })
    }

    #[test]
    fn two_fingers_scroll_the_whole_distance_then_coast() {
        let ev = play(
            &cfg(),
            two().hold_ms(60).move_all(v(0.0, 20.0), 160).up_all(),
        );
        assert_eq!(phases(&ev)[..2], [Phase::Begin, Phase::Change]);
        assert_eq!(ev.last().map(|e| e.phase), Some(Phase::End));
        assert_eq!(ev.iter().filter(|e| e.phase == Phase::Begin).count(), 1);
        let scrolled = total(&ev, false);
        assert!((scrolled.y - 20.0).abs() < 0.3, "{scrolled:?}");
        assert_eq!(scrolled.x, 0.0);
        // v·τ = 0.125 mm/ms × 325 ms ≈ 40 mm, less the part below the stop speed.
        let coasted = total(&ev, true);
        assert!((30.0..42.0).contains(&coasted.y), "{coasted:?}");
    }

    /// Where Windows does the pinch zoom, a pinch does not turn into a scroll when the hand drifts, and
    /// the next touch scrolls again.
    #[test]
    fn a_pinch_of_windows_never_scrolls() {
        let pinch = || {
            two()
                .hold_ms(60)
                .spread(15.0, 120)
                .move_all(v(0.0, 15.0), 150)
                .up_all()
        };
        let windows = EngineConfig {
            windows_pinch: true,
            ..cfg()
        };
        assert!(play(&windows, pinch()).is_empty());
        assert!(
            !play(&cfg(), pinch()).is_empty(),
            "nobody zooms: it is a scroll"
        );
        let ev = play(
            &windows,
            pinch()
                .hold_ms(300)
                .down(&[v(40.0, 20.0), v(60.0, 20.0)])
                .hold_ms(60)
                .move_all(v(0.0, 15.0), 150)
                .up_all(),
        );
        assert!((total(&ev, false).y - 15.0).abs() < 0.3);
    }

    #[test]
    fn momentum_never_grows_and_ends() {
        let ev = play(
            &cfg(),
            two().hold_ms(60).move_all(v(0.0, 40.0), 160).up_all(),
        );
        let steps: Vec<f32> = ev
            .iter()
            .filter_map(|e| match e.kind {
                GestureKind::Scroll {
                    delta,
                    momentum: true,
                } if e.phase == Phase::Change => Some(delta.y),
                _ => None,
            })
            .collect();
        assert!(steps.len() > 20);
        assert!(steps.windows(2).all(|w| w[1] <= w[0] * 1.01), "{steps:?}");
    }

    #[test]
    fn fingers_that_rest_before_lifting_do_not_coast() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 20.0), 160)
            .hold_ms(80)
            .up_all();
        let ev = play(&cfg(), script);
        assert_eq!(total(&ev, true), Vec2::ZERO);
        assert_eq!(ev.last().map(|e| e.phase), Some(Phase::End));
    }

    #[test]
    fn momentum_off_ends_at_the_lift() {
        let c = EngineConfig {
            momentum_tau: None,
            ..cfg()
        };
        let ev = play(&c, two().hold_ms(60).move_all(v(0.0, 20.0), 160).up_all());
        assert_eq!(total(&ev, true), Vec2::ZERO);
        assert_eq!(ev.last().map(|e| e.phase), Some(Phase::End));
    }

    #[test]
    fn fingers_lifting_one_after_the_other_still_coast() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 20.0), 160)
            .up(1)
            .hold_ms(16)
            .up_all();
        assert!(total(&play(&cfg(), script), true).y > 20.0);
    }

    #[test]
    fn a_finger_that_stays_ends_the_scroll_without_momentum() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 20.0), 160)
            .up(1)
            .hold_ms(200)
            .up_all();
        let ev = play(&cfg(), script);
        assert_eq!(total(&ev, true), Vec2::ZERO);
        assert_eq!(ev.iter().filter(|e| e.phase == Phase::End).count(), 1);
    }

    #[test]
    fn a_new_touch_stops_the_momentum() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 20.0), 160)
            .up_all()
            .hold_ms(48)
            .down(&[v(50.0, 30.0)])
            .hold_ms(100);
        let frames = script.frames();
        let landed = frames.iter().rfind(|f| f.contacts.is_empty()).unwrap().t;
        let ev = play_frames(&cfg(), &frames);
        let end = ev.last().unwrap();
        assert_eq!(end.phase, Phase::End);
        assert!(end.t.saturating_sub(landed) <= Micros::from_ms(8));
    }

    #[test]
    fn a_nearly_straight_scroll_keeps_to_its_axis_until_the_fingers_turn() {
        let c = EngineConfig {
            momentum_tau: None,
            ..cfg()
        };
        let straight = two().hold_ms(60).move_all(v(4.0, 20.0), 160).up_all();
        assert_eq!(total(&play(&c, straight), false).x, 0.0);
        let turned = two()
            .hold_ms(60)
            .move_all(v(0.0, 15.0), 160)
            .move_all(v(20.0, 0.0), 160)
            .up_all();
        assert!(total(&play(&c, turned), false).x > 10.0);
    }

    #[test]
    fn a_quick_sideways_flick_is_a_page_swipe_and_a_slow_one_scrolls() {
        let c = EngineConfig {
            page_swipe_two: true,
            momentum_tau: None,
            ..cfg()
        };
        let flick = play(&c, two().hold_ms(60).move_all(v(-20.0, 1.0), 120).up_all());
        assert_eq!(flick.len(), 1, "{flick:?}");
        assert_eq!(
            flick[0].kind,
            GestureKind::PageSwipe {
                dir: Direction::Left,
                fingers: 2
            }
        );
        let slow = play(&c, two().hold_ms(60).move_all(v(-20.0, 1.0), 600).up_all());
        assert!((total(&slow, false).x + 20.0).abs() < 0.3, "{slow:?}");
    }

    #[test]
    fn a_palm_landing_mid_scroll_changes_nothing() {
        let script = two()
            .hold_ms(60)
            .move_all(v(0.0, 10.0), 80)
            .down(&[v(10.0, 10.0)])
            .move_all(v(0.0, 10.0), 80)
            .up_all();
        let ev = play(&cfg(), script);
        assert!((total(&ev, false).y - 20.0).abs() < 0.4);
    }

    #[test]
    fn one_finger_moving_next_to_a_resting_one_does_not_scroll() {
        let script = two().hold_ms(60).move_one(0, v(0.0, 15.0), 160).up_all();
        assert!(play(&cfg(), script).is_empty());
    }

    #[test]
    fn the_last_two_fingers_of_a_bigger_touch_do_not_scroll() {
        let script = two()
            .down(&[v(70.0, 25.0)])
            .hold_ms(60)
            .up(1)
            .hold_ms(60)
            .move_all(v(0.0, 15.0), 160)
            .up_all();
        assert!(play(&cfg(), script).is_empty());
    }

    #[test]
    fn a_pull_from_the_right_edge_is_the_edge_swipe() {
        let c = EngineConfig {
            edge_swipe: true,
            ..cfg()
        };
        let edge = crate::testkit::Script::new().down(&[v(97.0, 20.0), v(97.0, 35.0)]);
        let ev = play(&c, edge.hold_ms(60).move_all(v(-20.0, 0.0), 160).up_all());
        assert_eq!(ev[0].kind, GestureKind::EdgeSwipeFromRight);
        assert_eq!(ev.len(), 1, "the rest of the pull scrolls nothing: {ev:?}");
    }
}
