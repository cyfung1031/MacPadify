//! Two fingers entering from the right edge → Notification Center. GESTURE_ENGINE.md §4.
//! Begins when both contacts start inside `edge_zone_mm` of the right edge and the centroid
//! moves left by `swipe_min_distance_mm`.
//!
//! Decisions (the spec leaves these open):
//! - Zone test uses each contact's `start_pos` (its down position): `pad_width − x ≤ edge_zone_mm`.
//!   A contact that lands outside the zone fails the attempt, even if it later slides in.
//! - Anchor: taken once both contacts are settled, so the zone test and the motion baseline both
//!   exclude landing motion. Motion is the centroid displacement from the anchor.
//! - Direction: leftward and dominant. `−dx ≥ swipe_min_distance_mm` and
//!   `|dx| ≥ swipe_direction_ratio × |dy|`, so a vertical two-finger scroll at the edge is not
//!   stolen. The spec states only the distance rule; the ratio follows the swipe recognizer.
//! - Fails (until all contacts lift) on a count other than two, a changed id set, a button press,
//!   or a non-finite centroid.

use mp_core::Vec2;

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

#[derive(Debug, Clone, Copy, PartialEq)]
enum EdgeState {
    /// Not yet two settled contacts (or not yet decided).
    Waiting,
    /// Two settled contacts that started in the zone; motion is measured from `anchor`.
    Tracking { anchor: Vec2 },
    /// Emitted or disqualified; ignored until every contact lifts.
    Done,
}

/// Two-finger swipe from the right edge. Priority 80, accepts exactly 2 fingers.
pub struct EdgeSwipeRecognizer {
    state: EdgeState,
}

impl EdgeSwipeRecognizer {
    /// Waiting recognizer: no two-finger pair has settled yet.
    pub fn new() -> Self {
        EdgeSwipeRecognizer {
            state: EdgeState::Waiting,
        }
    }

    fn fail(&mut self) -> Proposal {
        self.state = EdgeState::Done;
        Proposal::Fail
    }

    /// True when a contact that went down at `start` lies inside the right-edge zone.
    fn in_zone(start: Vec2, cfg: &EngineConfig) -> bool {
        // A corrupt start is never in the zone: it must be a finite point on the pad. Without the
        // range check a finite x beyond the right edge (negative distance) would qualify, and for
        // start.x = +inf, `pad - start.x` is -inf, which would satisfy `<=`.
        let pad = cfg.pad_size_mm.x;
        pad.is_finite()
            && start.x.is_finite()
            && (0.0..=pad).contains(&start.x)
            && pad - start.x <= cfg.edge_zone_mm
    }

    fn track(&mut self, s: &TouchState, cfg: &EngineConfig, anchor: Vec2) -> Proposal {
        if s.button || s.ids_changed || s.count != 2 {
            return self.fail();
        }
        let d = s.centroid - anchor;
        if !(d.x.is_finite() && d.y.is_finite()) {
            return self.fail();
        }

        let leftward = -d.x;
        // Positive form: a NaN threshold or ratio never emits.
        if !(leftward > 0.0
            && leftward >= cfg.swipe_min_distance_mm
            && leftward >= cfg.swipe_direction_ratio * d.y.abs())
        {
            return Proposal::Possible;
        }
        self.state = EdgeState::Done;
        Proposal::Begin(EventBuf::one(GestureEvent {
            t: s.t,
            phase: Phase::Discrete,
            kind: GestureKind::EdgeSwipeFromRight,
        }))
    }
}

impl Default for EdgeSwipeRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for EdgeSwipeRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::EdgeSwipe
    }

    fn priority(&self) -> u8 {
        80
    }

    fn accepts_count(&self, n: u8) -> bool {
        n == 2
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        if s.count == 0 {
            self.state = EdgeState::Waiting;
            return Proposal::Idle;
        }
        match self.state {
            EdgeState::Done => Proposal::Idle,
            EdgeState::Tracking { anchor } => self.track(s, cfg, anchor),
            EdgeState::Waiting => {
                if s.button || s.count > 2 {
                    return self.fail();
                }
                if s.count < 2 || !s.fingers().all(|c| c.settled) {
                    return Proposal::Possible;
                }
                if !s.fingers().all(|c| Self::in_zone(c.start_pos, cfg)) {
                    return self.fail();
                }
                let anchor = s.centroid;
                self.state = EdgeState::Tracking { anchor };
                self.track(s, cfg, anchor)
            }
        }
    }

    fn reset(&mut self) {
        self.state = EdgeState::Waiting;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::{ContactClass, TrackedContact};
    use mp_config::Settings;
    use mp_core::{DeviceInfo, Micros};

    /// Mock pad is 100 × 65 mm. Defaults: zone 6 mm, min distance 12 mm, ratio 1.6.
    fn cfg() -> EngineConfig {
        EngineConfig::compile(&Settings::default(), &DeviceInfo::mock())
    }

    /// Two fingers starting inside the right-edge zone (x = 97 and 94; zone is x ≥ 94).
    fn starts() -> [Vec2; 2] {
        [Vec2::new(97.0, 30.0), Vec2::new(94.0, 40.0)]
    }

    fn contact(start: Vec2, delta: Vec2, settled: bool) -> TrackedContact {
        TrackedContact {
            id: 0,
            down_at: Micros::ZERO,
            start_pos: start,
            pos: start + delta,
            prev_pos: start + delta,
            velocity: Vec2::ZERO,
            total_travel_mm: 0.0,
            class: ContactClass::Finger,
            settled,
            lifted: false,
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

    /// Frame at `ms` with the two fingers at `starts` displaced by `delta`.
    fn pair(ms: u64, starts: [Vec2; 2], delta: Vec2, settled: bool) -> TouchState {
        let contacts: Vec<TrackedContact> = starts
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let mut c = contact(*s, delta, settled);
                c.id = i as u32;
                c
            })
            .collect();
        TouchState {
            t: Micros::from_ms(ms),
            dt: Micros::from_ms(8),
            centroid: centroid_of(&contacts),
            count: 2,
            contacts,
            ids_changed: false,
            session_max_count: 2,
            centroid_delta: Vec2::ZERO,
            spread_mm: 0.0,
            button: false,
            ..TouchState::default()
        }
    }

    fn none(ms: u64) -> TouchState {
        TouchState {
            t: Micros::from_ms(ms),
            dt: Micros::from_ms(8),
            ..TouchState::default()
        }
    }

    /// Settle at rest, then slide along `path` one frame per point (8 ms apart).
    fn run(
        r: &mut EdgeSwipeRecognizer,
        c: &EngineConfig,
        st: [Vec2; 2],
        path: &[Vec2],
    ) -> Vec<Proposal> {
        let mut out = vec![r.update(&pair(0, st, Vec2::ZERO, true), c)];
        for (i, d) in path.iter().enumerate() {
            out.push(r.update(&pair(8 * (i as u64 + 1), st, *d, true), c));
        }
        out
    }

    fn emitted(out: &[Proposal]) -> usize {
        out.iter()
            .filter(|p| match p {
                Proposal::Begin(ev) => {
                    assert_eq!(ev.len(), 1);
                    assert_eq!(ev[0].kind, GestureKind::EdgeSwipeFromRight);
                    assert_eq!(ev[0].phase, Phase::Discrete);
                    true
                }
                _ => false,
            })
            .count()
    }

    #[test]
    fn identity_matches_stub_contract() {
        let r = EdgeSwipeRecognizer::new();
        assert_eq!(r.id(), RecognizerId::EdgeSwipe);
        assert_eq!(r.priority(), 80);
        for n in 0..=10u8 {
            assert_eq!(r.accepts_count(n), n == 2, "count {n}");
        }
    }

    #[test]
    fn two_fingers_from_right_edge_swiping_left_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, starts(), &[Vec2::new(-20.0, 0.0)]);
        assert_eq!(emitted(&out), 1);
        assert_eq!(
            out[1],
            Proposal::Begin(EventBuf::one(GestureEvent {
                t: Micros::from_ms(8),
                phase: Phase::Discrete,
                kind: GestureKind::EdgeSwipeFromRight,
            }))
        );
    }

    #[test]
    fn zone_boundary_start_exactly_at_zone_width_is_inside() {
        // pad 100 mm, zone 6 mm → x = 94 is exactly on the boundary and counts.
        let c = cfg();
        assert!(EdgeSwipeRecognizer::in_zone(Vec2::new(94.0, 0.0), &c));
        assert!(EdgeSwipeRecognizer::in_zone(Vec2::new(100.0, 0.0), &c));
        assert!(!EdgeSwipeRecognizer::in_zone(Vec2::new(93.999, 0.0), &c));
    }

    #[test]
    fn zone_nan_start_is_outside() {
        assert!(!EdgeSwipeRecognizer::in_zone(
            Vec2::new(f32::NAN, 0.0),
            &cfg()
        ));
    }

    #[test]
    fn one_contact_outside_zone_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let st = [Vec2::new(97.0, 30.0), Vec2::new(93.9, 30.0)];
        let out = run(&mut r, &c, st, &[Vec2::new(-30.0, 0.0)]);
        assert_eq!(out[0], Proposal::Fail);
        assert_eq!(emitted(&out), 0);
    }

    #[test]
    fn both_contacts_outside_zone_fail() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let st = [Vec2::new(50.0, 30.0), Vec2::new(60.0, 40.0)];
        assert_eq!(r.update(&pair(0, st, Vec2::ZERO, true), &c), Proposal::Fail);
        assert_eq!(emitted(&run(&mut r, &c, st, &[Vec2::new(-30.0, 0.0)])), 0);
    }

    #[test]
    fn contact_sliding_into_zone_after_landing_outside_still_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        // Landed at x=80 (outside); it is in the zone by the time it settles, but start_pos decides.
        let mut s = pair(
            0,
            [Vec2::new(97.0, 30.0), Vec2::new(80.0, 40.0)],
            Vec2::ZERO,
            true,
        );
        s.contacts[1].pos = Vec2::new(96.0, 40.0);
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn distance_exactly_at_threshold_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-12.0, 0.0)])),
            1
        );
    }

    #[test]
    fn distance_just_below_threshold_is_possible_then_emits_when_crossed() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, starts(), &[Vec2::new(-11.999, 0.0)]);
        assert_eq!(out[1], Proposal::Possible);
        assert_eq!(emitted(&out), 0);
        assert_eq!(
            emitted(&[r.update(&pair(100, starts(), Vec2::new(-12.0, 0.0), true), &c)]),
            1
        );
    }

    #[test]
    fn ratio_exactly_at_threshold_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 2.0;
        // |dx| = 20 = 2 × |dy| = 10: dominant enough.
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-20.0, 10.0)])),
            1
        );
    }

    #[test]
    fn vertical_drift_beyond_ratio_does_not_emit() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        // 12 left vs 12 down: 12 < 1.6 × 12, so this is a vertical motion at the edge.
        let out = run(&mut r, &c, starts(), &[Vec2::new(-12.0, 12.0)]);
        assert_eq!(emitted(&out), 0);
        assert_eq!(out.last(), Some(&Proposal::Possible));
    }

    #[test]
    fn moving_right_never_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, starts(), &[Vec2::new(40.0, 0.0)]);
        assert_eq!(emitted(&out), 0);
    }

    #[test]
    fn centroid_of_one_moving_finger_counts_half() {
        // One finger slides 20 mm left, the other stays: centroid moves 10 mm.
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = 10.0;
        r.update(&pair(0, starts(), Vec2::ZERO, true), &c);
        let mut s = pair(8, starts(), Vec2::ZERO, true);
        s.contacts[0].pos = starts()[0] + Vec2::new(-20.0, 0.0);
        s.centroid = centroid_of(&s.contacts);
        assert_eq!(
            r.update(&s, &c),
            Proposal::Begin(EventBuf::one(GestureEvent {
                t: Micros::from_ms(8),
                phase: Phase::Discrete,
                kind: GestureKind::EdgeSwipeFromRight,
            }))
        );
    }

    #[test]
    fn one_finger_landing_first_waits_for_second() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let mut one = pair(0, starts(), Vec2::ZERO, true);
        one.contacts.truncate(1);
        one.count = 1;
        one.centroid = centroid_of(&one.contacts);
        assert_eq!(r.update(&one, &c), Proposal::Possible);
        assert_eq!(r.state, EdgeState::Waiting);
        let out = run(&mut r, &c, starts(), &[Vec2::new(-20.0, 0.0)]);
        assert_eq!(emitted(&out), 1);
    }

    #[test]
    fn unsettled_pair_waits_and_landing_drift_is_excluded() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        // Landing drift of 20 mm happens before settle; anchor is taken after.
        assert_eq!(
            r.update(&pair(0, starts(), Vec2::ZERO, false), &c),
            Proposal::Possible
        );
        assert_eq!(
            r.update(&pair(20, starts(), Vec2::new(-20.0, 0.0), false), &c),
            Proposal::Possible
        );
        assert_eq!(
            r.update(&pair(40, starts(), Vec2::new(-20.0, 0.0), true), &c),
            Proposal::Possible
        );
        // Only 5 mm of settled motion from the anchor: not enough.
        assert_eq!(
            r.update(&pair(48, starts(), Vec2::new(-25.0, 0.0), true), &c),
            Proposal::Possible
        );
        assert_eq!(
            emitted(&[r.update(&pair(56, starts(), Vec2::new(-32.0, 0.0), true), &c)]),
            1
        );
    }

    #[test]
    fn three_fingers_fail() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let mut s = pair(0, starts(), Vec2::ZERO, true);
        s.contacts
            .push(contact(Vec2::new(96.0, 50.0), Vec2::ZERO, true));
        s.count = 3;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn third_finger_landing_mid_swipe_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::new(-6.0, 0.0), true);
        s.contacts
            .push(contact(Vec2::new(96.0, 50.0), Vec2::ZERO, true));
        s.count = 3;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn finger_lifting_mid_swipe_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::new(-6.0, 0.0), true);
        s.contacts.truncate(1);
        s.count = 1;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
        assert_eq!(
            emitted(&[r.update(&pair(48, starts(), Vec2::new(-40.0, 0.0), true), &c)]),
            0
        );
    }

    #[test]
    fn id_change_mid_swipe_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::new(-30.0, 0.0), true);
        s.ids_changed = true;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn button_press_mid_swipe_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::new(-30.0, 0.0), true);
        s.button = true;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn button_press_before_pair_settles_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let mut s = pair(0, starts(), Vec2::ZERO, false);
        s.button = true;
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn non_finite_centroid_mid_swipe_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::ZERO, true);
        s.centroid = Vec2::new(f32::INFINITY, 0.0);
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn non_finite_start_position_fails() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let st = [Vec2::new(f32::NAN, 30.0), Vec2::new(97.0, 40.0)];
        assert_eq!(r.update(&pair(0, st, Vec2::ZERO, true), &c), Proposal::Fail);
    }

    #[test]
    fn nan_zone_fails_every_pair() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.edge_zone_mm = f32::NAN;
        assert_eq!(
            r.update(&pair(0, starts(), Vec2::ZERO, true), &c),
            Proposal::Fail
        );
    }

    #[test]
    fn nan_threshold_never_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = f32::NAN;
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-80.0, 0.0)])),
            0
        );
    }

    #[test]
    fn nan_ratio_never_emits() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = f32::NAN;
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-80.0, 0.0)])),
            0
        );
    }

    #[test]
    fn zero_threshold_still_requires_leftward_motion() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = 0.0;
        // No motion: must not emit even with a zero threshold.
        assert_eq!(emitted(&run(&mut r, &c, starts(), &[Vec2::ZERO])), 0);
        assert_eq!(
            emitted(&[r.update(&pair(40, starts(), Vec2::new(-0.5, 0.0), true), &c)]),
            1
        );
    }

    #[test]
    fn emits_once_then_ignores_rest_of_touch() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let out = run(
            &mut r,
            &c,
            starts(),
            &[Vec2::new(-20.0, 0.0), Vec2::new(-40.0, 0.0)],
        );
        assert_eq!(emitted(&out), 1);
        assert_eq!(out[2], Proposal::Idle);
    }

    #[test]
    fn lifting_both_resets_and_next_swipe_is_recognized() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-20.0, 0.0)])),
            1
        );
        assert_eq!(r.update(&none(100), &c), Proposal::Idle);
        assert_eq!(r.state, EdgeState::Waiting);
        assert_eq!(
            emitted(&run(&mut r, &c, starts(), &[Vec2::new(-20.0, 0.0)])),
            1
        );
    }

    #[test]
    fn lifting_before_threshold_is_idle_without_event() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let out = run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        assert_eq!(emitted(&out), 0);
        assert_eq!(r.update(&none(40), &c), Proposal::Idle);
    }

    #[test]
    fn reset_clears_failed_attempt() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        assert_eq!(
            r.update(
                &pair(0, [Vec2::new(10.0, 0.0), starts()[1]], Vec2::ZERO, true),
                &c
            ),
            Proposal::Fail
        );
        r.reset();
        assert_eq!(
            r.update(&pair(8, starts(), Vec2::ZERO, true), &c),
            Proposal::Possible
        );
    }

    #[test]
    fn reset_mid_tracking_restarts_the_anchor() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        r.reset();
        // After reset a fresh anchor is taken at the current position, so -5 mm is forgotten.
        assert_eq!(
            r.update(&pair(40, starts(), Vec2::new(-5.0, 0.0), true), &c),
            Proposal::Possible
        );
        assert_eq!(
            emitted(&[r.update(&pair(48, starts(), Vec2::new(-17.0, 0.0), true), &c)]),
            1
        );
    }

    #[test]
    fn tick_and_deadlines_are_inert() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        assert_eq!(r.tick(Micros::from_ms(10_000), &c), Proposal::Idle);
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn infinite_start_x_is_outside_the_zone() {
        // pad − (+inf) = −inf satisfies `<=`, so finiteness must be checked explicitly.
        assert!(!EdgeSwipeRecognizer::in_zone(
            Vec2::new(f32::INFINITY, 0.0),
            &cfg()
        ));
        assert!(!EdgeSwipeRecognizer::in_zone(
            Vec2::new(f32::NEG_INFINITY, 0.0),
            &cfg()
        ));
    }

    #[test]
    fn finite_start_off_the_pad_is_outside_the_zone() {
        // Review DISC-04: beyond the right edge the distance is negative, which used to pass.
        let c = cfg();
        assert!(!EdgeSwipeRecognizer::in_zone(Vec2::new(100.5, 0.0), &c));
        assert!(!EdgeSwipeRecognizer::in_zone(Vec2::new(1.0e9, 0.0), &c));
        assert!(!EdgeSwipeRecognizer::in_zone(Vec2::new(-1.0, 0.0), &c));
        let mut bad = c.clone();
        bad.pad_size_mm.x = f32::NAN;
        assert!(!EdgeSwipeRecognizer::in_zone(Vec2::new(97.0, 0.0), &bad));
    }

    #[test]
    fn infinite_start_position_fails_the_pair() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let st = [Vec2::new(f32::INFINITY, 30.0), Vec2::new(97.0, 40.0)];
        assert_eq!(r.update(&pair(0, st, Vec2::ZERO, true), &c), Proposal::Fail);
    }

    #[test]
    fn non_finite_start_y_fails_at_anchor() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        let st = [Vec2::new(97.0, f32::NAN), Vec2::new(94.0, 40.0)];
        assert_eq!(r.update(&pair(0, st, Vec2::ZERO, true), &c), Proposal::Fail);
    }

    #[test]
    fn nan_pad_width_fails_every_pair() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.pad_size_mm.x = f32::NAN;
        assert_eq!(
            r.update(&pair(0, starts(), Vec2::ZERO, true), &c),
            Proposal::Fail
        );
    }

    #[test]
    fn non_finite_centroid_with_nan_components_fails_mid_swipe() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        run(&mut r, &c, starts(), &[Vec2::new(-5.0, 0.0)]);
        let mut s = pair(40, starts(), Vec2::ZERO, true);
        s.centroid = Vec2::new(f32::NAN, f32::NAN);
        assert_eq!(r.update(&s, &c), Proposal::Fail);
    }

    #[test]
    fn ratio_just_below_threshold_does_not_emit() {
        let mut r = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = 2.0;
        // |dx| = 19.9 < 2 × |dy| = 20: too vertical for Notification Center.
        let out = run(&mut r, &c, starts(), &[Vec2::new(-19.9, 10.0)]);
        assert_eq!(emitted(&out), 0);
        assert_eq!(out[1], Proposal::Possible);
    }

    #[test]
    fn infinite_thresholds_never_emit() {
        let mut dist = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_min_distance_mm = f32::INFINITY;
        assert_eq!(
            emitted(&run(&mut dist, &c, starts(), &[Vec2::new(-80.0, 0.0)])),
            0
        );

        let mut ratio = EdgeSwipeRecognizer::new();
        let mut c = cfg();
        c.swipe_direction_ratio = f32::INFINITY;
        assert_eq!(
            emitted(&run(&mut ratio, &c, starts(), &[Vec2::new(-80.0, 0.0)])),
            0
        );
    }

    #[test]
    fn backwards_timestamp_emits_at_the_frame_time_once() {
        let mut r = EdgeSwipeRecognizer::new();
        let c = cfg();
        r.update(&pair(40, starts(), Vec2::ZERO, true), &c);
        match r.update(&pair(8, starts(), Vec2::new(-20.0, 0.0), true), &c) {
            Proposal::Begin(ev) => assert_eq!(ev[0].t, Micros::from_ms(8)),
            other => panic!("expected Begin, got {other:?}"),
        }
        assert_eq!(
            r.update(&pair(16, starts(), Vec2::new(-40.0, 0.0), true), &c),
            Proposal::Idle
        );
    }
}
