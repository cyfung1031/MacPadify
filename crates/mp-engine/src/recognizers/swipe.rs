//! Discrete 3/4-finger swipes (desktops, Mission Control, App Exposé, page swipe with three).
//! Direction wins when |major| ≥ ratio × |minor| and |major| ≥ swipe_min_distance_mm.
//! Respects `cfg.swipe_fingers` and the arbiter cooldown. GESTURE_ENGINE.md §4.2.
//!
//! Decisions (the spec leaves these open):
//! - Anchor: the gesture starts when the touching set has a finger count listed in
//!   `cfg.swipe_fingers` and all fingers settled. Motion is measured from the anchor
//!   centroid, so landing motion is never counted.
//! - Direction lock: the first frame whose displacement from the anchor satisfies both rules fixes
//!   the direction. The swipe emits once, at that frame, and the attempt is then spent.
//! - Fails (until all contacts lift) on a change in finger count, a changed id set, a button press,
//!   more than four contacts, or a non-finite centroid. A finger landing or lifting after the
//!   anchor therefore cancels it instead of re-anchoring, even before the fingers move. This is
//!   the GESTURE_ENGINE.md §4.2 rule. One exception: a resting thumb promoted to a
//!   finger mid-swipe (one more finger, all settled) re-anchors at the new count, because the
//!   tracker only promotes a thumb that moves with the other fingers.
//! - A followed swipe (`cfg.follow_sideways`, `cfg.follow_up`) begins at `FOLLOW_START_MM` under
//!   the same direction rule and owns the touch until a finger lifts. Speed decides then, and
//!   without any the distance does: `swipe_min_distance_mm`, as for the others.
//! - Ties (|dx| == |dy|) resolve to the vertical axis.
//! - No velocity threshold: `EngineConfig` has none (distance and direction ratio only).

use mp_core::geom::Direction;
use mp_core::{Micros, Vec2};

use super::thumb_pinch::hand_opposes;
use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// Travel at which a followed swipe begins, mm. Windows' own begins there too (measured on
/// Windows 11 25H2). At most `swipe_min_distance_mm`.
const FOLLOW_START_MM: f32 = 5.0;
/// Fingers that lift at this speed mean the direction they go in, mm/ms.
const FLICK: f32 = 0.08;

/// Fingers not heard of for longer than this did not move.
const AT_REST: Micros = Micros::from_ms(50);

/// Most contacts a swipe may use; a fifth contact is never a swipe.
const MAX_SWIPE_FINGERS: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq)]
enum SwipeState {
    /// No listened count has settled yet.
    Waiting,
    /// `fingers` settled contacts; motion is measured from `anchor`.
    Tracking { fingers: u8, anchor: Vec2 },
    /// A followed swipe; it owns the touch.
    Following {
        fingers: u8,
        anchor: Vec2,
        dir: Direction,
        mm: f32,
    },
    /// Emitted or disqualified; ignored until every contact lifts.
    Done,
}

/// How far `d` goes in the direction `dir`.
fn along(d: Vec2, dir: Direction) -> f32 {
    match dir {
        Direction::Left => -d.x,
        Direction::Right => d.x,
        Direction::Up => -d.y,
        Direction::Down => d.y,
    }
}

/// The direction of `d`, and how far it goes in it and across it.
fn direction(d: Vec2) -> (Direction, f32, f32) {
    let (ax, ay) = (d.x.abs(), d.y.abs());
    if ax > ay {
        let dir = if d.x < 0.0 {
            Direction::Left
        } else {
            Direction::Right
        };
        (dir, ax, ay)
    } else {
        let dir = if d.y < 0.0 {
            Direction::Up
        } else {
            Direction::Down
        };
        (dir, ay, ax)
    }
}

/// Discrete directional swipe recognizer. Priority 60, accepts 3 and 4 fingers.
pub struct SwipeRecognizer {
    state: SwipeState,
    /// Finger count on the previous frame. Tells a promoted thumb (count up) from a lift.
    last_count: u8,
    /// Where the fingers were on the previous frame, and when.
    last: Option<(Micros, Vec2)>,
    /// Their speed, averaged a little, mm/ms.
    speed: Vec2,
}

impl SwipeRecognizer {
    /// Waiting recognizer: no listened count has settled yet.
    pub fn new() -> Self {
        SwipeRecognizer {
            state: SwipeState::Waiting,
            last_count: 0,
            last: None,
            speed: Vec2::ZERO,
        }
    }

    /// Keeps the speed of the fingers. Another set of fingers has another centre, so that starts anew.
    fn measure(&mut self, s: &TouchState) {
        if s.ids_changed || s.count == 0 {
            // The speed stays: this is the frame on which a finger lifts. A pad that was silent until
            // now had nothing to report: the fingers were at rest.
            if let Some((t, _)) = self.last.take() {
                if s.t.saturating_sub(t) > AT_REST {
                    self.speed = Vec2::ZERO;
                }
            }
            return;
        }
        if let Some((t, at)) = self.last {
            let ms = s.t.saturating_sub(t).as_ms_f32();
            let now = (s.centroid - at).scale(1.0 / ms);
            if ms > 0.0 && now.x.is_finite() && now.y.is_finite() {
                self.speed = (self.speed + now).scale(0.5);
            }
        } else {
            self.speed = Vec2::ZERO;
        }
        self.last = Some((s.t, s.centroid));
    }

    /// The next frame of a followed swipe.
    fn follow(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let SwipeState::Following {
            fingers,
            anchor,
            dir,
            mm,
        } = self.state
        else {
            return Proposal::Idle;
        };
        let event = |phase, mm| {
            EventBuf::one(GestureEvent {
                t: s.t,
                phase,
                kind: GestureKind::Follow { fingers, dir, mm },
            })
        };
        if s.count == fingers && !s.ids_changed && !s.button {
            let now = along(s.centroid - anchor, dir);
            // A pinch with the thumb shows itself only after a few millimetres.
            let pinches = cfg.thumb_pinch && now < cfg.swipe_min_distance_mm && hand_opposes(s);
            if now.is_finite() && !pinches {
                self.state = SwipeState::Following {
                    fingers,
                    anchor,
                    dir,
                    mm: now,
                };
                return Proposal::Continue(event(Phase::Change, now));
            }
        }
        self.state = SwipeState::Done;
        let speed = along(self.speed, dir);
        let far = mm >= cfg.swipe_min_distance_mm;
        let lifted = s.count < fingers && !s.button;
        let counts = lifted && mm > 0.0 && (speed >= FLICK || (far && speed > -FLICK));
        let phase = if counts { Phase::End } else { Phase::Cancel };
        Proposal::End(event(phase, mm))
    }

    fn fail(&mut self) -> Proposal {
        self.state = SwipeState::Done;
        Proposal::Fail
    }

    /// Evaluate the anchored attempt for this frame.
    fn track(&mut self, s: &TouchState, cfg: &EngineConfig, fingers: u8, anchor: Vec2) -> Proposal {
        if s.button {
            return self.fail();
        }
        if s.ids_changed {
            // A resting thumb promoted to a finger (the tracker says so, review SEM-04): exactly
            // one more finger. Any other change of the finger set, a landing finger or a palm
            // turning into a finger, cancels. Re-anchor on the larger count (the thumb moved
            // with the others, so the gesture is that many).
            let promoted = s.thumb_promoted && s.count == fingers.saturating_add(1);
            if promoted && cfg.swipe_fingers.contains(&s.count) && s.count <= MAX_SWIPE_FINGERS {
                self.state = SwipeState::Tracking {
                    fingers: s.count,
                    anchor: s.centroid,
                };
                return Proposal::Possible;
            }
            return self.fail();
        }
        if s.count != fingers {
            return self.fail();
        }
        let d = s.centroid - anchor;
        if !(d.x.is_finite() && d.y.is_finite()) {
            return self.fail();
        }

        let (dir, major, minor) = direction(d);
        let follows = Some(fingers)
            == match dir {
                Direction::Left | Direction::Right => cfg.follow_sideways,
                Direction::Up => cfg.follow_up,
                Direction::Down => None,
            };
        let start = if follows && cfg.swipe_min_distance_mm > FOLLOW_START_MM {
            FOLLOW_START_MM
        } else {
            cfg.swipe_min_distance_mm
        };
        // Positive form: a NaN threshold fails every comparison and never emits.
        if !(major > 0.0 && major >= start && major >= cfg.swipe_direction_ratio * minor)
            || (cfg.thumb_pinch && hand_opposes(s))
        {
            return Proposal::Possible;
        }

        if follows {
            self.state = SwipeState::Following {
                fingers,
                anchor,
                dir,
                mm: major,
            };
            return Proposal::Begin(EventBuf::one(GestureEvent {
                t: s.t,
                phase: Phase::Begin,
                kind: GestureKind::Follow {
                    fingers,
                    dir,
                    mm: major,
                },
            }));
        }
        self.state = SwipeState::Done;
        Proposal::Begin(EventBuf::one(GestureEvent {
            t: s.t,
            phase: Phase::Discrete,
            kind: GestureKind::Swipe { fingers, dir },
        }))
    }
}

impl Default for SwipeRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for SwipeRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Swipe
    }

    fn priority(&self) -> u8 {
        60
    }

    fn accepts_count(&self, n: u8) -> bool {
        matches!(n, 3 | 4)
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let rose = s.count > self.last_count;
        self.last_count = s.count;
        self.measure(s);
        if matches!(self.state, SwipeState::Following { .. }) {
            return self.follow(s, cfg);
        }
        if s.count == 0 {
            self.state = SwipeState::Waiting;
            return Proposal::Idle;
        }
        match self.state {
            SwipeState::Done | SwipeState::Following { .. } => Proposal::Idle,
            SwipeState::Tracking { fingers, anchor } => self.track(s, cfg, fingers, anchor),
            SwipeState::Waiting => {
                if s.button || s.count > MAX_SWIPE_FINGERS {
                    return self.fail();
                }
                let listened = cfg.swipe_fingers.contains(&s.count);
                if listened && s.fingers().all(|c| c.settled) {
                    if s.ids_changed && rose && s.thumb_promoted {
                        // A resting thumb was promoted to a finger. Anchor on the next frame,
                        // once the set has held still for one report.
                        return Proposal::Possible;
                    }
                    let anchor = s.centroid;
                    self.state = SwipeState::Tracking {
                        fingers: s.count,
                        anchor,
                    };
                    self.track(s, cfg, s.count, anchor)
                } else {
                    Proposal::Possible
                }
            }
        }
    }

    fn reset(&mut self) {
        self.state = SwipeState::Waiting;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::{ContactClass, TrackedContact};
    use mp_config::Settings;
    use mp_core::DeviceInfo;

    fn cfg() -> EngineConfig {
        let mut c = EngineConfig::compile(&Settings::default(), &DeviceInfo::mock());
        c.swipe_fingers = vec![3, 4];
        c.swipe_min_distance_mm = 12.0;
        c.swipe_direction_ratio = 1.6;
        // The followed ones have their own tests below.
        c.follow_sideways = None;
        c.follow_up = None;
        c
    }

    fn base(i: u32) -> Vec2 {
        Vec2::new(20.0 + 10.0 * i as f32, 30.0)
    }

    fn contact(id: u32, pos: Vec2, settled: bool) -> TrackedContact {
        TrackedContact {
            id,
            down_at: Micros::ZERO,
            start_pos: base(id),
            pos,
            prev_pos: pos,
            velocity: Vec2::ZERO,
            total_travel_mm: 0.0,
            class: ContactClass::Finger,
            settled,
            lifted: false,
            pressure: None,
        }
    }

    fn centroid_of(cs: &[TrackedContact]) -> Vec2 {
        if cs.is_empty() {
            return Vec2::ZERO;
        }
        cs.iter()
            .fold(Vec2::ZERO, |acc, c| acc + c.pos)
            .scale(1.0 / cs.len() as f32)
    }

    /// Frame at `ms` with `n` contacts displaced by `delta` from their base positions.
    fn at(ms: u64, n: u32, delta: Vec2, settled: bool) -> TouchState {
        let contacts: Vec<TrackedContact> = (0..n)
            .map(|i| contact(i, base(i) + delta, settled))
            .collect();
        let count = contacts.len() as u8;
        TouchState {
            t: Micros::from_ms(ms),
            dt: Micros::from_ms(8),
            centroid: centroid_of(&contacts),
            contacts,
            count,
            ids_changed: false,
            session_max_count: count,
            centroid_delta: Vec2::ZERO,
            spread_mm: 0.0,
            button: false,
            ..TouchState::default()
        }
    }

    /// Frame at `ms` with no contacts touching (all lifted).
    fn none(ms: u64) -> TouchState {
        TouchState {
            t: Micros::from_ms(ms),
            dt: Micros::from_ms(8),
            ..TouchState::default()
        }
    }

    /// Settle `n` fingers at rest, then move them along `path` (one frame per point, 8 ms apart).
    fn run(r: &mut SwipeRecognizer, c: &EngineConfig, n: u32, path: &[Vec2]) -> Vec<Proposal> {
        let mut out = vec![r.update(&at(0, n, Vec2::ZERO, true), c)];
        for (i, d) in path.iter().enumerate() {
            out.push(r.update(&at(8 * (i as u64 + 1), n, *d, true), c));
        }
        out
    }

    fn swipes(out: &[Proposal]) -> Vec<GestureKind> {
        out.iter()
            .filter_map(|p| match p {
                Proposal::Begin(ev) => {
                    assert_eq!(ev.len(), 1);
                    assert_eq!(ev[0].phase, Phase::Discrete);
                    Some(ev[0].kind)
                }
                _ => None,
            })
            .collect()
    }

    fn base_centroid() -> Vec2 {
        centroid_of(
            &(0..4)
                .map(|i| contact(i, base(i), true))
                .collect::<Vec<_>>(),
        )
    }

    /// Straight-line path of `steps` frames ending at `end`.
    fn line(end: Vec2, steps: u32) -> Vec<Vec2> {
        (1..=steps)
            .map(|i| end.scale(i as f32 / steps as f32))
            .collect()
    }

    #[test]
    fn promoted_thumb_re_anchors_the_swipe_at_four_fingers() {
        let c = cfg();
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 3, Vec2::ZERO, true), &c);
        // The fourth contact is promoted: it was settled, so it joins without a landing.
        let mut promoted = at(8, 4, Vec2::ZERO, true);
        promoted.ids_changed = true;
        promoted.thumb_promoted = true;
        assert!(matches!(r.update(&promoted, &c), Proposal::Possible));
        let mut out = Vec::new();
        for (i, d) in line(Vec2::new(-20.0, 0.0), 4).iter().enumerate() {
            out.push(r.update(&at(16 + 8 * i as u64, 4, *d, true), &c));
        }
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn landing_fourth_finger_still_cancels_the_swipe() {
        let c = cfg();
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 3, Vec2::ZERO, true), &c);
        // A finger landing is unsettled: it cancels the attempt rather than re-anchoring.
        let mut landing = at(8, 4, Vec2::ZERO, true);
        landing.contacts[3].settled = false;
        landing.ids_changed = true;
        assert!(matches!(r.update(&landing, &c), Proposal::Fail));
    }

    #[test]
    fn settled_contact_joining_without_a_promotion_cancels_the_swipe() {
        // Review SEM-04: a settled contact can join the fingers for other reasons (a palm turning
        // into a finger). Only a promotion the tracker reports re-anchors.
        let c = cfg();
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 3, Vec2::ZERO, true), &c);
        let mut joined = at(8, 4, Vec2::ZERO, true);
        joined.ids_changed = true;
        assert!(matches!(r.update(&joined, &c), Proposal::Fail));
    }

    #[test]
    fn promotion_before_anchoring_defers_one_frame_then_swipes_at_four() {
        let mut c = cfg();
        c.swipe_fingers = vec![4];
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 3, Vec2::ZERO, true), &c);
        let mut promoted = at(8, 4, Vec2::ZERO, true);
        promoted.ids_changed = true;
        promoted.thumb_promoted = true;
        assert!(matches!(r.update(&promoted, &c), Proposal::Possible));
        let mut out = Vec::new();
        for (i, d) in line(Vec2::new(-20.0, 0.0), 4).iter().enumerate() {
            out.push(r.update(&at(16 + 8 * i as u64, 4, *d, true), &c));
        }
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn settled_lift_while_waiting_still_cancels_the_swipe() {
        let mut c = cfg();
        c.swipe_fingers = vec![3];
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 4, Vec2::ZERO, true), &c);
        // Four fingers lift to three: a membership change that is not an increase.
        let mut lift = at(8, 3, Vec2::ZERO, true);
        lift.ids_changed = true;
        assert!(matches!(r.update(&lift, &c), Proposal::Fail));
    }

    #[test]
    fn promotion_to_an_unlistened_count_cancels_the_swipe() {
        let mut c = cfg();
        c.swipe_fingers = vec![3];
        let mut r = SwipeRecognizer::new();
        r.update(&at(0, 3, Vec2::ZERO, true), &c);
        let mut promoted = at(8, 4, Vec2::ZERO, true);
        promoted.ids_changed = true;
        promoted.thumb_promoted = true;
        assert!(matches!(r.update(&promoted, &c), Proposal::Fail));
    }

    #[test]
    fn identity_matches_stub_contract() {
        let r = SwipeRecognizer::new();
        assert_eq!(r.id(), RecognizerId::Swipe);
        assert_eq!(r.priority(), 60);
        for n in 0..=10u8 {
            assert_eq!(r.accepts_count(n), n == 3 || n == 4, "count {n}");
        }
    }

    #[test]
    fn four_finger_swipe_in_each_direction() {
        let cases = [
            (Vec2::new(-30.0, 0.0), Direction::Left),
            (Vec2::new(30.0, 0.0), Direction::Right),
            (Vec2::new(0.0, -30.0), Direction::Up),
            (Vec2::new(0.0, 30.0), Direction::Down),
        ];
        for (end, dir) in cases {
            let mut r = SwipeRecognizer::new();
            let c = cfg();
            let out = run(&mut r, &c, 4, &line(end, 6));
            assert_eq!(
                swipes(&out),
                vec![GestureKind::Swipe { fingers: 4, dir }],
                "{dir:?}"
            );
        }
    }

    #[test]
    fn three_finger_swipe_emits_three() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, 3, &line(Vec2::new(-20.0, 0.0), 5));
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 3,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn three_fingers_ignored_when_only_four_listened() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_fingers = vec![4];
        let out = run(&mut r, &c, 3, &line(Vec2::new(-40.0, 0.0), 8));
        assert!(swipes(&out).is_empty());
        assert!(out.iter().all(|p| *p == Proposal::Possible));
    }

    #[test]
    fn four_fingers_ignored_when_only_three_listened() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_fingers = vec![3];
        let out = run(&mut r, &c, 4, &line(Vec2::new(-40.0, 0.0), 8));
        assert!(swipes(&out).is_empty());
    }

    #[test]
    fn empty_swipe_fingers_never_emits() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_fingers = vec![];
        assert!(swipes(&run(&mut r, &c, 4, &line(Vec2::new(-40.0, 0.0), 8))).is_empty());
    }

    #[test]
    fn distance_exactly_at_threshold_emits() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, 4, &[Vec2::new(-12.0, 0.0)]);
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn distance_just_below_threshold_does_not_emit_until_crossed() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, 4, &[Vec2::new(-11.999, 0.0)]);
        assert!(swipes(&out).is_empty());
        assert_eq!(out[1], Proposal::Possible);
        let out = r.update(&at(100, 4, Vec2::new(-12.0, 0.0), true), &c);
        assert_eq!(
            swipes(&[out]),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn ratio_exactly_at_threshold_emits() {
        // major = 2 × minor exactly; all values exact in f32.
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 2.0;
        let out = run(&mut r, &c, 4, &[Vec2::new(-20.0, -10.0)]);
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn ratio_just_below_threshold_is_diagonal_and_does_not_emit() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 1.6;
        // 15.9 / 10 < 1.6: ambiguous, so keep waiting.
        let out = run(&mut r, &c, 4, &[Vec2::new(-15.9, -10.0)]);
        assert!(swipes(&out).is_empty());
        assert_eq!(out[1], Proposal::Possible);
    }

    #[test]
    fn diagonal_motion_resolves_once_one_axis_dominates() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        // Starts diagonal (ratio fails), then runs mostly upward.
        // out[0] anchors; out[1] (10 mm, too short) is Possible; out[2] crosses the threshold.
        let path = [
            Vec2::new(-5.0, -10.0),
            Vec2::new(-6.0, -20.0),
            Vec2::new(-6.0, -30.0),
        ];
        let out = run(&mut r, &c, 4, &path);
        assert_eq!(out[1], Proposal::Possible);
        assert_eq!(
            out.iter().position(|p| matches!(p, Proposal::Begin(_))),
            Some(2)
        );
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Up
            }]
        );
    }

    #[test]
    fn tie_on_equal_axes_with_loose_ratio_resolves_vertical() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 1.0;
        let out = run(&mut r, &c, 4, &[Vec2::new(-12.0, 12.0)]);
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Down
            }]
        );
    }

    #[test]
    fn upward_motion_is_negative_y_and_downward_positive_y() {
        let c = cfg();
        let mut up = SwipeRecognizer::new();
        assert_eq!(
            swipes(&run(&mut up, &c, 4, &[Vec2::new(0.0, -12.0)])),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Up
            }]
        );
        let mut down = SwipeRecognizer::new();
        assert_eq!(
            swipes(&run(&mut down, &c, 4, &[Vec2::new(0.0, 12.0)])),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Down
            }]
        );
    }

    #[test]
    fn direction_locks_and_emits_once_then_ignores_the_rest_of_the_touch() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let path = [
            Vec2::new(-20.0, 0.0),
            Vec2::new(-20.0, 30.0),
            Vec2::new(-20.0, -60.0),
        ];
        let out = run(&mut r, &c, 4, &path);
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
        assert_eq!(out.last(), Some(&Proposal::Idle), "spent until lift");
    }

    #[test]
    fn emitted_event_is_stamped_with_the_crossing_frame_time() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        r.update(&at(0, 4, Vec2::ZERO, true), &c);
        r.update(&at(8, 4, Vec2::new(-5.0, 0.0), true), &c);
        match r.update(&at(16, 4, Vec2::new(-12.0, 0.0), true), &c) {
            Proposal::Begin(ev) => assert_eq!(ev[0].t, Micros::from_ms(16)),
            other => panic!("expected Begin, got {other:?}"),
        }
    }

    #[test]
    fn lifting_all_fingers_before_threshold_is_idle_and_resets() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        assert_eq!(r.update(&none(40), &c), Proposal::Idle);
        assert_eq!(r.state, SwipeState::Waiting);
    }

    #[test]
    fn second_swipe_after_lift_is_recognized() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            swipes(&run(&mut r, &c, 4, &[Vec2::new(-20.0, 0.0)])).len(),
            1
        );
        r.update(&none(100), &c);
        assert_eq!(
            swipes(&run(&mut r, &c, 4, &[Vec2::new(0.0, 20.0)])).len(),
            1
        );
    }

    #[test]
    fn fourth_finger_landing_mid_three_finger_swipe_fails() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 3, &[Vec2::new(-5.0, 0.0)]);
        // Fourth finger lands: count 4 != anchored 3.
        assert_eq!(
            r.update(&at(40, 4, Vec2::new(-6.0, 0.0), true), &c),
            Proposal::Fail
        );
        assert_eq!(
            r.update(&at(48, 4, Vec2::new(-40.0, 0.0), true), &c),
            Proposal::Idle
        );
    }

    #[test]
    fn finger_lifting_mid_swipe_fails_rather_than_reanchoring() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        assert_eq!(
            r.update(&at(40, 3, Vec2::new(-6.0, 0.0), true), &c),
            Proposal::Fail
        );
        assert!(swipes(&[r.update(&at(48, 3, Vec2::new(-40.0, 0.0), true), &c)]).is_empty());
    }

    #[test]
    fn anchored_count_change_fails_and_the_touch_never_re_anchors() {
        // Rows: the count the swipe anchored at (all settled, at rest), then the count after one
        // finger lands or lifts. The remaining fingers then sweep: nothing fires.
        for (anchored, after) in [(4, 3), (3, 4)] {
            let mut r = SwipeRecognizer::new();
            let c = cfg();
            assert_eq!(
                r.update(&at(0, anchored, Vec2::ZERO, true), &c),
                Proposal::Possible,
                "{anchored} at rest anchors without a proposal"
            );
            let mut change = at(8, after, Vec2::ZERO, true);
            change.ids_changed = true;
            assert_eq!(
                r.update(&change, &c),
                Proposal::Fail,
                "{anchored} to {after}"
            );
            let mut out = Vec::new();
            for (i, d) in line(Vec2::new(-40.0, 0.0), 6).iter().enumerate() {
                out.push(r.update(&at(16 + 8 * i as u64, after, *d, true), &c));
            }
            assert!(swipes(&out).is_empty(), "{anchored} to {after}");
        }
    }

    #[test]
    fn id_swap_in_same_count_fails() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        let mut swapped = at(40, 4, Vec2::new(-30.0, 0.0), true);
        swapped.ids_changed = true;
        assert_eq!(r.update(&swapped, &c), Proposal::Fail);
    }

    #[test]
    fn button_press_during_swipe_fails() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        let mut pressed = at(40, 4, Vec2::new(-30.0, 0.0), true);
        pressed.button = true;
        assert_eq!(r.update(&pressed, &c), Proposal::Fail);
    }

    #[test]
    fn button_press_before_anchor_fails() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let mut pressed = at(0, 4, Vec2::ZERO, true);
        pressed.button = true;
        assert_eq!(r.update(&pressed, &c), Proposal::Fail);
    }

    #[test]
    fn five_contacts_fail() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        assert_eq!(r.update(&at(0, 5, Vec2::ZERO, true), &c), Proposal::Fail);
    }

    #[test]
    fn unsettled_contacts_do_not_anchor_and_landing_motion_is_ignored() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        // Four fingers land and drift 20 mm while still quarantined.
        assert_eq!(
            r.update(&at(0, 4, Vec2::ZERO, false), &c),
            Proposal::Possible
        );
        assert_eq!(
            r.update(&at(20, 4, Vec2::new(-20.0, 0.0), false), &c),
            Proposal::Possible
        );
        // Settled here: the anchor is taken at this drifted position, so the drift does not count.
        assert_eq!(
            r.update(&at(40, 4, Vec2::new(-20.0, 0.0), true), &c),
            Proposal::Possible
        );
        // Only 12 mm of settled motion from the anchor (-20 -> -32) emits.
        assert_eq!(
            r.update(&at(48, 4, Vec2::new(-32.0, 0.0), true), &c),
            Proposal::Begin(EventBuf::one(GestureEvent {
                t: Micros::from_ms(48),
                phase: Phase::Discrete,
                kind: GestureKind::Swipe {
                    fingers: 4,
                    dir: Direction::Left
                },
            }))
        );
    }

    #[test]
    fn one_unsettled_contact_blocks_anchoring() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let mut s = at(0, 4, Vec2::ZERO, true);
        s.contacts[2].settled = false;
        assert_eq!(r.update(&s, &c), Proposal::Possible);
        assert_eq!(r.state, SwipeState::Waiting);
    }

    #[test]
    fn non_finite_centroid_fails() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        let mut bad = at(40, 4, Vec2::ZERO, true);
        bad.centroid = Vec2::new(f32::NAN, 0.0);
        assert_eq!(r.update(&bad, &c), Proposal::Fail);
    }

    #[test]
    fn nan_threshold_never_emits() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = f32::NAN;
        let out = run(&mut r, &c, 4, &line(Vec2::new(-100.0, 0.0), 10));
        assert!(swipes(&out).is_empty());
    }

    #[test]
    fn nan_ratio_never_emits() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = f32::NAN;
        assert!(swipes(&run(&mut r, &c, 4, &line(Vec2::new(-100.0, 0.0), 10))).is_empty());
    }

    #[test]
    fn zero_threshold_still_requires_real_motion() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = 0.0;
        // No motion at all: major == 0 must not emit.
        let out = run(&mut r, &c, 4, &[Vec2::ZERO]);
        assert!(swipes(&out).is_empty());
        // Any real motion now emits.
        assert_eq!(
            swipes(&[r.update(&at(40, 4, Vec2::new(0.0, 0.5), true), &c)]).len(),
            1
        );
    }

    #[test]
    fn zero_ratio_accepts_any_dominant_motion() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 0.0;
        let out = run(&mut r, &c, 4, &[Vec2::new(-12.0, 11.0)]);
        assert_eq!(
            swipes(&out),
            vec![GestureKind::Swipe {
                fingers: 4,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn single_finger_flick_moves_centroid_by_quarter_of_travel() {
        // One of four fingers flicks 40 mm left: the centroid moves 10 mm, below the 12 mm threshold.
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        r.update(&at(0, 4, Vec2::ZERO, true), &c);
        let mut flick = at(8, 4, Vec2::ZERO, true);
        flick.contacts[0].pos = base(0) + Vec2::new(-40.0, 0.0);
        flick.centroid = centroid_of(&flick.contacts);
        assert_eq!(flick.centroid, base_centroid() + Vec2::new(-10.0, 0.0));
        assert_eq!(r.update(&flick, &c), Proposal::Possible);
    }

    #[test]
    fn reset_returns_to_waiting_and_clears_spent_state() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            swipes(&run(&mut r, &c, 4, &[Vec2::new(-20.0, 0.0)])).len(),
            1
        );
        r.reset();
        assert_eq!(r.state, SwipeState::Waiting);
        assert_eq!(
            swipes(&run(&mut r, &c, 4, &[Vec2::new(-20.0, 0.0)])).len(),
            1
        );
    }

    #[test]
    fn reset_clears_failed_attempt() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        assert_eq!(r.update(&at(0, 5, Vec2::ZERO, true), &c), Proposal::Fail);
        r.reset();
        assert_eq!(
            r.update(&at(8, 4, Vec2::ZERO, true), &c),
            Proposal::Possible
        );
    }

    #[test]
    fn tick_and_deadlines_are_inert_for_swipe() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
        assert_eq!(r.tick(Micros::from_ms(10_000), &c), Proposal::Idle);
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn infinite_centroid_mid_swipe_fails() {
        for bad in [f32::INFINITY, f32::NEG_INFINITY] {
            let mut r = SwipeRecognizer::new();
            let c = cfg();
            run(&mut r, &c, 4, &[Vec2::new(-5.0, 0.0)]);
            let mut s = at(40, 4, Vec2::ZERO, true);
            s.centroid = Vec2::new(bad, 0.0);
            assert_eq!(r.update(&s, &c), Proposal::Fail, "centroid {bad}");
        }
    }

    #[test]
    fn nan_centroid_at_anchor_fails_instead_of_anchoring() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        let mut s = at(0, 4, Vec2::ZERO, true);
        s.centroid = Vec2::new(f32::NAN, f32::NAN);
        assert_eq!(r.update(&s, &c), Proposal::Fail);
        assert_eq!(r.state, SwipeState::Done);
    }

    #[test]
    fn infinite_distance_threshold_never_emits() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = f32::INFINITY;
        assert!(swipes(&run(&mut r, &c, 4, &line(Vec2::new(-100.0, 0.0), 10))).is_empty());
    }

    #[test]
    fn infinite_ratio_never_emits() {
        let mut r = SwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = f32::INFINITY;
        let out = run(&mut r, &c, 4, &line(Vec2::new(-100.0, 0.0), 10));
        assert!(swipes(&out).is_empty());
        assert!(out.iter().all(|p| *p == Proposal::Possible));
    }

    #[test]
    fn two_fingers_are_unlisted_and_never_fail_the_touch() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            r.update(&at(0, 2, Vec2::ZERO, true), &c),
            Proposal::Possible
        );
        assert_eq!(
            r.update(&at(8, 2, Vec2::new(-40.0, 0.0), true), &c),
            Proposal::Possible
        );
        // A third finger anchors at the current position, so the earlier 2-finger motion is not counted.
        assert_eq!(
            r.update(&at(16, 3, Vec2::new(-40.0, 0.0), true), &c),
            Proposal::Possible
        );
        assert_eq!(
            swipes(&[r.update(&at(24, 3, Vec2::new(-52.0, 0.0), true), &c)]),
            vec![GestureKind::Swipe {
                fingers: 3,
                dir: Direction::Left
            }]
        );
    }

    #[test]
    fn equal_timestamp_crossing_is_stamped_once_and_backwards_clock_never_refires() {
        let mut r = SwipeRecognizer::new();
        let c = cfg();
        r.update(&at(40, 4, Vec2::ZERO, true), &c);
        match r.update(&at(40, 4, Vec2::new(-12.0, 0.0), true), &c) {
            Proposal::Begin(ev) => assert_eq!(ev[0].t, Micros::from_ms(40)),
            other => panic!("expected Begin, got {other:?}"),
        }
        // A clock that runs backwards after the emission must not re-arm the gesture.
        assert_eq!(
            r.update(&at(8, 4, Vec2::new(-30.0, 0.0), true), &c),
            Proposal::Idle
        );
    }

    // Followed swipes, through the whole engine.

    use crate::recognizers::testing::{nothing, play, v};
    use crate::testkit::Script;

    fn following() -> EngineConfig {
        EngineConfig {
            swipe_fingers: vec![4],
            thumb_pinch: true,
            ..nothing()
        }
    }

    fn four() -> Script {
        let hand = [v(30.0, 32.0), v(40.0, 30.0), v(50.0, 30.0), v(60.0, 32.0)];
        Script::new().down(&hand).hold_ms(60)
    }

    /// What a swipe came to: its direction, how it ended and how far it was then.
    fn outcome(script: Script) -> Option<(Direction, Phase, f32)> {
        let events = play(&following(), script);
        let mut now = None;
        for (i, e) in events.iter().enumerate() {
            let GestureKind::Follow { fingers, dir, mm } = e.kind else {
                panic!("only a followed swipe: {events:?}");
            };
            assert_eq!(fingers, 4);
            let want = match i {
                0 => Phase::Begin,
                _ if i + 1 == events.len() => e.phase,
                _ => Phase::Change,
            };
            assert_eq!(e.phase, want, "one swipe: {events:?}");
            now = Some((dir, e.phase, mm));
        }
        assert!(now.is_none_or(|(_, p, _)| matches!(p, Phase::End | Phase::Cancel)));
        now
    }

    #[test]
    fn a_followed_swipe_counts_when_it_is_far_or_fast() {
        for (to, dir) in [
            (v(-1.0, 0.0), Direction::Left),
            (v(1.0, 0.1), Direction::Right),
            (v(0.1, -1.0), Direction::Up),
        ] {
            let slow = |mm: f32| {
                let ms = (mm * 25.0) as u64;
                outcome(four().move_all(to.scale(mm), ms).hold_ms(100).up_all())
            };
            assert_eq!(slow(4.0), None);
            assert!(matches!(slow(9.0), Some((d, Phase::Cancel, _)) if d == dir));
            assert!(matches!(slow(14.0), Some((d, Phase::End, _)) if d == dir));
            let flick = outcome(four().move_all(to.scale(8.0), 40).up_all());
            assert!(
                matches!(flick, Some((d, Phase::End, _)) if d == dir),
                "{flick:?}"
            );
        }
    }

    /// Some touchpads say nothing while the fingers rest: how fast they were before does not count.
    #[test]
    fn fingers_that_rested_unheard_have_no_speed() {
        for (rest, ends) in [(8, Phase::End), (100, Phase::Cancel)] {
            let c = following();
            let mut r = SwipeRecognizer::new();
            run(&mut r, &c, 4, &line(Vec2::new(-9.0, 0.0), 6));
            let mut lifted = none(48 + rest);
            lifted.ids_changed = true;
            let Proposal::End(ev) = r.update(&lifted, &c) else {
                panic!("it ends");
            };
            assert_eq!(ev[0].phase, ends, "after {rest} ms");
        }
    }

    #[test]
    fn a_followed_swipe_that_goes_back_does_not_count() {
        let out = || four().move_all(v(-25.0, 0.0), 200);
        let flung = outcome(out().move_all(v(10.0, 0.0), 40).up_all());
        assert!(
            matches!(flung, Some((_, Phase::Cancel, mm)) if mm > 12.0),
            "{flung:?}"
        );
        let slow = outcome(out().move_all(v(20.0, 0.0), 800).hold_ms(80).up_all());
        assert!(matches!(slow, Some((_, Phase::Cancel, _))), "{slow:?}");
        // Back a little, but still far.
        let far = outcome(out().move_all(v(5.0, 0.0), 400).hold_ms(80).up_all());
        assert!(matches!(far, Some((_, Phase::End, _))), "{far:?}");
        // Past the start: it keeps its direction and does nothing in the other one.
        let other = outcome(out().move_all(v(50.0, 0.0), 300).up_all());
        assert!(matches!(other, Some((Direction::Left, Phase::Cancel, mm)) if mm < 0.0));
    }

    /// The touch is over with it: neither the fingers that stay nor more of them swipe again.
    #[test]
    fn a_followed_swipe_ends_with_the_first_finger_and_once() {
        let away = v(-20.0, 0.0);
        let one_left = outcome(
            four()
                .move_all(away, 200)
                .up(1)
                .move_all(away, 200)
                .up_all(),
        );
        assert!(matches!(one_left, Some((_, Phase::End, _))));
        let more = four().move_all(v(-8.0, 0.0), 100).down(&[v(80.0, 30.0)]);
        let more = outcome(more.move_all(away, 200).up_all());
        assert!(matches!(more, Some((_, Phase::Cancel, _))), "{more:?}");
        let click = four().move_all(v(-8.0, 0.0), 100).press(true);
        let click = outcome(click.move_all(away, 200).press(false).up_all());
        assert!(matches!(click, Some((_, Phase::Cancel, _))), "{click:?}");
    }

    #[test]
    fn two_followed_swipes_in_a_row_both_count() {
        let hand = [v(30.0, 32.0), v(40.0, 30.0), v(50.0, 30.0), v(60.0, 32.0)];
        let one = four().move_all(v(-15.0, 0.0), 60).up_all().hold_ms(60);
        let both = one
            .down(&hand)
            .hold_ms(30)
            .move_all(v(-15.0, 0.0), 60)
            .up_all();
        let events = play(&following(), both);
        let ends = events.iter().filter(|e| e.phase == Phase::End).count();
        assert_eq!(ends, 2, "{events:?}");
    }

    /// Three fingers go to a thumb that stays, so the whole hand moves some way too. Whichever it is
    /// taken for first, it is one thing in the end.
    #[test]
    fn a_hand_closing_on_a_resting_thumb_is_a_pinch() {
        for (down, up_first) in [(16.0, false), (20.0, true)] {
            let hand = [v(34.0, 14.0), v(46.0, 10.0), v(58.0, 14.0), v(44.0, 46.0)];
            let mut script = Script::new().down(&hand).hold_ms(60);
            if up_first {
                // Everything goes up first, and then the fingers come back down.
                script = script.move_all(v(0.0, -6.0), 60);
                script = script.move_each(
                    &[v(0.0, 16.0), v(0.0, 16.0), v(0.0, 16.0), v(0.0, -2.0)],
                    200,
                );
            } else {
                let to = |x| v(x, down);
                script = script.move_each(&[to(4.0), to(0.0), to(-4.0), v(0.0, -4.0)], 200);
            }
            let events = play(&following(), script.up_all());
            let done: Vec<_> = events
                .iter()
                .filter(|e| matches!(e.phase, Phase::End | Phase::Discrete))
                .map(|e| e.kind)
                .collect();
            assert_eq!(
                done,
                [GestureKind::ThumbPinch { inward: true }],
                "{events:?}"
            );
        }
    }
}
