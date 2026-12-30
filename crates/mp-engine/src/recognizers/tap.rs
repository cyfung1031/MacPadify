//! Taps (3 = look up, 4 = tap_four) and two-finger double tap (smart zoom).
//! Tap = all contacts down & up within tap_max_duration, travel < tap_max_travel_mm, no button.
//! Fails as soon as travel exceeds the limit, so 3-finger drag never collides (GESTURE_ENGINE.md §4.2).
//!
//! Emission rules (decided here, see the report):
//! - `Tap{3}` / `Tap{4}` only when the matching `cfg` flag is on, so an unbound count never arms
//!   the arbiter cooldown for that finger count.
//! - `DoubleTap{2}` when a second two-finger tap starts within `double_tap_window` of a first
//!   two-finger tap and `cfg.smart_zoom` is on. The first tap stays `Pending` until the window
//!   closes (`next_deadline` / `tick`).
//! - `Tap{2}`, the secondary click, only with `cfg.secondary_tap`: MacPadify then makes it instead
//!   of Windows, which would open a menu on the first tap of every smart zoom. Without smart zoom
//!   it is emitted at once. With it, as soon as no second tap can follow: when the window closes,
//!   or when the next touch turns out to be something else. It is then a [`Proposal::Late`],
//!   because the next touch may already be scrolling or pointing.
//! - Single-finger taps emit nothing: tap to click belongs to Windows.

use mp_core::Micros;

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::{ContactClass, TouchState};

/// Most contacts a tap may use; more is never a tap.
const MAX_TAP_FINGERS: u8 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TapState {
    Idle,
    /// Contacts are down. `fingers` is the peak count of this attempt; `second` marks the
    /// attempt that started inside a pending double-tap window.
    Touching {
        since: Micros,
        fingers: u8,
        second: bool,
    },
    /// A two-finger tap finished; a second one may start before `deadline`.
    Pending {
        deadline: Micros,
    },
    /// Attempt disqualified; ignored until every contact lifts.
    Failed,
}

/// Discrete tap and double-tap recognizer. Priority 40, accepts 1–4 fingers.
pub struct TapRecognizer {
    state: TapState,
    /// A finished two-finger tap is a secondary click unless a second tap follows.
    owed: bool,
}

impl TapRecognizer {
    /// Idle recognizer with no touch or pending window.
    pub fn new() -> Self {
        TapRecognizer {
            state: TapState::Idle,
            owed: false,
        }
    }

    fn discrete(t: Micros, kind: GestureKind) -> Proposal {
        Proposal::Begin(EventBuf::one(GestureEvent {
            t,
            phase: Phase::Discrete,
            kind,
        }))
    }

    /// The secondary click of a two-finger tap that stayed alone.
    fn secondary(t: Micros) -> GestureEvent {
        GestureEvent {
            t,
            phase: Phase::Discrete,
            kind: GestureKind::Tap { fingers: 2 },
        }
    }

    /// Adds the secondary click owed for an earlier tap to `p`, once no second tap can follow.
    fn settle(&mut self, p: Proposal, t: Micros) -> Proposal {
        let undecided = matches!(
            self.state,
            TapState::Pending { .. } | TapState::Touching { second: true, .. }
        );
        if !self.owed || undecided {
            return p;
        }
        self.owed = false;
        let mut events = EventBuf::one(Self::secondary(t));
        match p {
            Proposal::Begin(e)
                if e.iter()
                    .any(|e| matches!(e.kind, GestureKind::DoubleTap { .. })) =>
            {
                Proposal::Begin(e)
            }
            Proposal::Begin(e) => {
                for e in e {
                    events.push(e);
                }
                Proposal::Begin(events)
            }
            _ => Proposal::Late(events),
        }
    }

    /// Start a new attempt at this frame.
    fn start(&mut self, s: &TouchState, second: bool) {
        self.state = TapState::Touching {
            since: s.t,
            fingers: 0,
            second,
        };
    }

    /// Advance a `Touching` attempt by one frame.
    fn track(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let TapState::Touching {
            since,
            fingers,
            second,
        } = self.state
        else {
            return Proposal::Idle;
        };

        // Disqualifiers. Travel is checked on every finger, including ones lifting this frame:
        // a contact is only present in `contacts` on its lift frame. A thumb is not part of the
        // tap (review DISC-03): a resting thumb shifting under the hand does not cancel it.
        let too_long = s.t.saturating_sub(since) > cfg.tap_max_duration;
        // Positive form: a non-finite travel or limit (NaN, ±inf) counts as moved.
        let moved = s
            .contacts
            .iter()
            .filter(|c| c.class != ContactClass::Thumb)
            .any(|c| !(c.total_travel_mm.is_finite() && c.total_travel_mm < cfg.tap_max_travel_mm));
        if s.button || s.count > MAX_TAP_FINGERS || too_long || moved {
            self.state = TapState::Failed;
            return Proposal::Fail;
        }

        let fingers = fingers.max(s.count);
        // One finger that has settled is alone, and three are no second two-finger tap.
        let second = second
            && fingers <= 2
            && !(fingers == 1 && s.count == 1 && s.fingers().all(|c| c.settled));
        if s.count > 0 {
            self.state = TapState::Touching {
                since,
                fingers,
                second,
            };
            return Proposal::Possible;
        }

        // Last contact lifted: the attempt is a tap.
        self.state = TapState::Idle;
        match fingers {
            2 if second && cfg.smart_zoom => {
                Self::discrete(s.t, GestureKind::DoubleTap { fingers: 2 })
            }
            2 if cfg.smart_zoom => {
                self.state = TapState::Pending {
                    deadline: Micros(s.t.0.saturating_add(cfg.double_tap_window.0)),
                };
                self.owed = cfg.secondary_tap;
                Proposal::Possible
            }
            2 if cfg.secondary_tap => Proposal::Begin(EventBuf::one(Self::secondary(s.t))),
            3 if cfg.tap_three_finger => Self::discrete(s.t, GestureKind::Tap { fingers: 3 }),
            4 if cfg.tap_four_finger => Self::discrete(s.t, GestureKind::Tap { fingers: 4 }),
            _ => Proposal::Idle,
        }
    }
}

impl Default for TapRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for TapRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::Tap
    }

    fn priority(&self) -> u8 {
        40
    }

    fn accepts_count(&self, n: u8) -> bool {
        matches!(n, 1..=4)
    }

    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let p = self.judge(s, cfg);
        self.settle(p, s.t)
    }

    /// Closes the double-tap window.
    fn tick(&mut self, now: Micros, _cfg: &EngineConfig) -> Proposal {
        let TapState::Pending { deadline } = self.state else {
            return Proposal::Idle;
        };
        if now < deadline {
            return Proposal::Idle;
        }
        self.state = TapState::Idle;
        self.settle(Proposal::Idle, deadline)
    }

    fn next_deadline(&self) -> Option<Micros> {
        match self.state {
            TapState::Pending { deadline } => Some(deadline),
            _ => None,
        }
    }

    fn overtaken(&mut self, now: Micros) -> EventBuf {
        if std::mem::take(&mut self.owed) {
            EventBuf::one(Self::secondary(now))
        } else {
            EventBuf::new()
        }
    }

    fn reset(&mut self) {
        *self = Self::new();
    }
}

impl TapRecognizer {
    /// One frame, without what is owed for an earlier tap.
    fn judge(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        // A window that closed before this frame (late tick) ends the pending tap.
        if matches!(self.state, TapState::Pending { deadline } if s.t >= deadline) {
            self.state = TapState::Idle;
        }
        // A hand landing around a resting thumb starts a new touch (review SEM-02): the time the
        // thumb spent alone, or an attempt it already failed, is not part of this tap.
        if s.new_touch && matches!(self.state, TapState::Touching { .. } | TapState::Failed) {
            self.state = TapState::Idle;
        }
        match self.state {
            TapState::Idle if s.count > 0 => {
                self.start(s, false);
                self.track(s, cfg)
            }
            TapState::Pending { .. } if s.count > 0 => {
                self.start(s, true);
                self.track(s, cfg)
            }
            TapState::Pending { .. } => Proposal::Possible,
            TapState::Touching { .. } => self.track(s, cfg),
            TapState::Idle => Proposal::Idle,
            TapState::Failed => {
                if s.count == 0 {
                    self.state = TapState::Idle;
                }
                Proposal::Idle
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::{ContactClass, TrackedContact};
    use mp_config::Settings;
    use mp_core::{DeviceInfo, Vec2};

    fn cfg() -> EngineConfig {
        EngineConfig::compile(&Settings::default(), &DeviceInfo::mock())
    }

    /// Tap-capable config: 3- and 4-finger taps on, smart zoom off, default thresholds. The
    /// secondary click of a two-finger tap is left to Windows.
    fn tap_cfg() -> EngineConfig {
        let mut c = cfg();
        c.secondary_tap = false;
        c.tap_three_finger = true;
        c.tap_four_finger = true;
        c.smart_zoom = false;
        c
    }

    fn smart_cfg() -> EngineConfig {
        let mut c = tap_cfg();
        c.smart_zoom = true;
        c
    }

    fn contact(id: u32, pos: Vec2, travel: f32, lifted: bool) -> TrackedContact {
        TrackedContact {
            id,
            down_at: Micros::ZERO,
            start_pos: pos,
            pos,
            prev_pos: pos,
            velocity: Vec2::ZERO,
            total_travel_mm: travel,
            class: ContactClass::Finger,
            settled: true,
            lifted,
            pressure: None,
        }
    }

    /// Frame at `ms` with `n` fingers at rest (zero travel), all still touching.
    fn down(ms: u64, n: u32) -> TouchState {
        frame(
            ms,
            (0..n)
                .map(|i| contact(i, Vec2::new(10.0 + i as f32 * 5.0, 30.0), 0.0, false))
                .collect(),
        )
    }

    /// Frame at `ms` where the first `n` contacts lift (`lifted` set on those, count excludes them).
    fn up_all(ms: u64, n: u32) -> TouchState {
        frame(
            ms,
            (0..n)
                .map(|i| contact(i, Vec2::new(10.0 + i as f32 * 5.0, 30.0), 0.0, true))
                .collect(),
        )
    }

    fn frame(ms: u64, contacts: Vec<TrackedContact>) -> TouchState {
        let touching: Vec<&TrackedContact> = contacts.iter().filter(|c| !c.lifted).collect();
        let count = touching.len() as u8;
        let centroid = if touching.is_empty() {
            Vec2::ZERO
        } else {
            touching
                .iter()
                .fold(Vec2::ZERO, |acc, c| acc + c.pos)
                .scale(1.0 / touching.len() as f32)
        };
        TouchState {
            t: Micros::from_ms(ms),
            dt: Micros::from_ms(8),
            contacts,
            count,
            ids_changed: false,
            session_max_count: count,
            centroid,
            centroid_delta: Vec2::ZERO,
            spread_mm: 0.0,
            button: false,
            ..TouchState::default()
        }
    }

    /// Replace the travel of every contact in `s`.
    fn with_travel(mut s: TouchState, travel: f32) -> TouchState {
        for c in &mut s.contacts {
            c.total_travel_mm = travel;
        }
        s
    }

    fn expect_discrete(p: Proposal) -> GestureKind {
        match p {
            Proposal::Begin(ev) => {
                assert_eq!(ev.len(), 1, "exactly one event per tap");
                assert_eq!(ev[0].phase, Phase::Discrete);
                ev[0].kind
            }
            other => panic!("expected Begin, got {other:?}"),
        }
    }

    /// Feed `frames` in order and collect every proposal.
    fn feed(r: &mut TapRecognizer, c: &EngineConfig, frames: &[TouchState]) -> Vec<Proposal> {
        frames.iter().map(|f| r.update(f, c)).collect()
    }

    #[test]
    fn identity_matches_stub_contract() {
        let r = TapRecognizer::new();
        assert_eq!(r.id(), RecognizerId::Tap);
        assert_eq!(r.priority(), 40);
        for n in 0..=10u8 {
            assert_eq!(r.accepts_count(n), (1..=4).contains(&n), "count {n}");
        }
    }

    #[test]
    fn three_finger_tap_emits_tap3_on_last_lift() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        assert_eq!(r.update(&down(0, 3), &c), Proposal::Possible);
        assert_eq!(r.update(&down(8, 3), &c), Proposal::Possible);
        let p = r.update(&up_all(40, 3), &c);
        assert_eq!(expect_discrete(p.clone()), GestureKind::Tap { fingers: 3 });
        if let Proposal::Begin(ev) = p {
            assert_eq!(
                ev[0].t,
                Micros::from_ms(40),
                "event stamped at the lift frame"
            );
        }
        assert_eq!(r.state, TapState::Idle);
    }

    #[test]
    fn four_finger_tap_emits_tap4() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 4), &c);
        assert_eq!(
            expect_discrete(r.update(&up_all(60, 4), &c)),
            GestureKind::Tap { fingers: 4 }
        );
    }

    #[test]
    fn three_finger_tap_is_silent_when_look_up_disabled_by_config() {
        let mut r = TapRecognizer::new();
        let mut c = tap_cfg();
        c.tap_three_finger = false;
        r.update(&down(0, 3), &c);
        assert_eq!(r.update(&up_all(40, 3), &c), Proposal::Idle);
    }

    #[test]
    fn four_finger_tap_is_silent_when_disabled_by_config() {
        let mut r = TapRecognizer::new();
        let mut c = tap_cfg();
        c.tap_four_finger = false;
        r.update(&down(0, 4), &c);
        assert_eq!(r.update(&up_all(40, 4), &c), Proposal::Idle);
    }

    #[test]
    fn single_and_lone_two_finger_taps_emit_nothing_without_smart_zoom() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        for n in [1u32, 2] {
            r.update(&down(0, n), &c);
            assert_eq!(
                r.update(&up_all(40, n), &c),
                Proposal::Idle,
                "{n} finger(s)"
            );
            assert_eq!(r.state, TapState::Idle);
        }
    }

    #[test]
    fn lone_two_finger_tap_with_smart_zoom_becomes_pending_not_emitted() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        // Lift at 40 ms: window runs to 40 + 300 = 340 ms.
        assert_eq!(r.update(&up_all(40, 2), &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros::from_ms(340)));
    }

    #[test]
    fn two_finger_double_tap_emits_double_tap_on_second_lift() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        // Second tap starts at 200 ms, inside the window.
        assert_eq!(r.update(&down(200, 2), &c), Proposal::Possible);
        let p = r.update(&up_all(240, 2), &c);
        assert_eq!(expect_discrete(p), GestureKind::DoubleTap { fingers: 2 });
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn double_tap_second_touch_starting_exactly_at_deadline_is_not_a_double_tap() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c); // deadline 340 ms
                                      // The window is [first lift, deadline): a touch at exactly 340 ms starts a fresh attempt.
        assert_eq!(r.update(&down(340, 2), &c), Proposal::Possible);
        assert_eq!(
            r.state,
            TapState::Touching {
                since: Micros::from_ms(340),
                fingers: 2,
                second: false
            }
        );
        assert_eq!(r.next_deadline(), None);
        // ...which, lifted, opens its own window rather than emitting DoubleTap.
        assert_eq!(r.update(&up_all(360, 2), &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros::from_ms(660)));
    }

    #[test]
    fn double_tap_second_touch_one_frame_before_deadline_counts() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c); // deadline 340 ms
        assert_eq!(r.update(&down(332, 2), &c), Proposal::Possible);
        assert_eq!(
            expect_discrete(r.update(&up_all(360, 2), &c)),
            GestureKind::DoubleTap { fingers: 2 }
        );
    }

    #[test]
    fn pending_tap_expires_on_tick_at_deadline_and_emits_nothing() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        assert_eq!(r.tick(Micros::from_ms(339), &c), Proposal::Idle);
        assert!(
            r.next_deadline().is_some(),
            "still pending one microsecond early"
        );
        assert_eq!(r.tick(Micros::from_ms(340), &c), Proposal::Idle);
        assert_eq!(r.next_deadline(), None);
        assert_eq!(r.state, TapState::Idle);
    }

    #[test]
    fn late_tick_still_closes_window_past_deadline() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        assert_eq!(r.tick(Micros::from_ms(5000), &c), Proposal::Idle);
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn touch_after_expired_window_is_a_fresh_attempt_not_a_double_tap() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        // No tick delivered; the frame itself is past the deadline.
        assert_eq!(r.update(&down(1000, 2), &c), Proposal::Possible);
        assert_eq!(
            r.state,
            TapState::Touching {
                since: Micros::from_ms(1000),
                fingers: 2,
                second: false
            }
        );
        // Lifting it starts a new pending window rather than emitting DoubleTap.
        assert_eq!(r.update(&up_all(1040, 2), &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros::from_ms(1340)));
    }

    #[test]
    fn second_tap_with_three_fingers_drops_pending_and_emits_tap3() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        r.update(&down(100, 3), &c);
        assert_eq!(
            expect_discrete(r.update(&up_all(140, 3), &c)),
            GestureKind::Tap { fingers: 3 }
        );
    }

    #[test]
    fn second_tap_with_one_finger_emits_nothing() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        r.update(&down(100, 1), &c);
        assert_eq!(r.update(&up_all(140, 1), &c), Proposal::Idle);
    }

    #[test]
    fn double_tap_requires_smart_zoom_so_without_it_second_pair_is_two_lone_taps() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg(); // smart_zoom off
        r.update(&down(0, 2), &c);
        assert_eq!(r.update(&up_all(40, 2), &c), Proposal::Idle);
        r.update(&down(100, 2), &c);
        assert_eq!(r.update(&up_all(140, 2), &c), Proposal::Idle);
    }

    #[test]
    fn double_tap_window_zero_closes_immediately_on_next_frame() {
        let mut r = TapRecognizer::new();
        let mut c = smart_cfg();
        c.double_tap_window = Micros::ZERO;
        r.update(&down(0, 2), &c);
        assert_eq!(r.update(&up_all(40, 2), &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros::from_ms(40)));
        // Any later frame is past the deadline, so the pending tap is dropped.
        assert_eq!(r.update(&down(48, 2), &c), Proposal::Possible);
        assert_eq!(
            r.state,
            TapState::Touching {
                since: Micros::from_ms(48),
                fingers: 2,
                second: false
            }
        );
    }

    #[test]
    fn travel_just_under_limit_still_taps() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        let limit = c.tap_max_travel_mm;
        r.update(&with_travel(down(0, 3), limit - 0.001), &c);
        assert!(matches!(
            r.update(&with_travel(up_all(40, 3), limit - 0.001), &c),
            Proposal::Begin(_)
        ));
    }

    #[test]
    fn travel_equal_to_limit_fails_because_limit_is_exclusive() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        let limit = c.tap_max_travel_mm;
        r.update(&down(0, 3), &c);
        assert_eq!(
            r.update(&with_travel(down(8, 3), limit), &c),
            Proposal::Fail
        );
        assert_eq!(
            r.update(&up_all(40, 3), &c),
            Proposal::Idle,
            "no tap after fail"
        );
    }

    #[test]
    fn travel_over_limit_fails_on_the_frame_it_is_exceeded() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 3), &c);
        assert_eq!(r.update(&with_travel(down(8, 3), 5.0), &c), Proposal::Fail);
        assert_eq!(r.state, TapState::Failed);
    }

    #[test]
    fn contact_that_moved_then_lifted_still_fails_on_its_lift_frame() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 3), &c);
        // Finger 0 lifts this frame having travelled 3 mm; it is absent from the next frame.
        let mut lifting = up_all(40, 1);
        lifting.contacts.extend([
            contact(1, Vec2::new(15.0, 30.0), 0.0, false),
            contact(2, Vec2::new(20.0, 30.0), 0.0, false),
        ]);
        lifting.contacts[0].total_travel_mm = 3.0;
        lifting.count = 2;
        assert_eq!(r.update(&lifting, &c), Proposal::Fail);
    }

    #[test]
    fn nan_travel_fails_safe() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 3), &c);
        assert_eq!(
            r.update(&with_travel(down(8, 3), f32::NAN), &c),
            Proposal::Fail
        );
    }

    #[test]
    fn duration_equal_to_limit_still_taps() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        let max_ms = c.tap_max_duration.0 / 1000;
        r.update(&down(0, 3), &c);
        r.update(&down(max_ms / 2, 3), &c);
        assert!(matches!(
            r.update(&up_all(max_ms, 3), &c),
            Proposal::Begin(_)
        ));
    }

    #[test]
    fn duration_over_limit_fails() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        let max_ms = c.tap_max_duration.0 / 1000;
        r.update(&down(0, 3), &c);
        assert_eq!(r.update(&up_all(max_ms + 1, 3), &c), Proposal::Fail);
    }

    #[test]
    fn duration_is_measured_from_first_contact_not_last() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 1), &c);
        // Second finger lands late; the attempt still began at 0 ms.
        r.update(&down(100, 2), &c);
        assert_eq!(r.update(&up_all(200, 2), &c), Proposal::Fail);
    }

    #[test]
    fn button_press_during_tap_fails() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 3), &c);
        let mut pressed = down(8, 3);
        pressed.button = true;
        assert_eq!(r.update(&pressed, &c), Proposal::Fail);
    }

    #[test]
    fn five_contacts_fail_and_stay_failed_until_all_lift() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        assert_eq!(r.update(&down(0, 5), &c), Proposal::Fail);
        assert_eq!(
            r.update(&down(8, 3), &c),
            Proposal::Idle,
            "still failed while fingers remain"
        );
        assert_eq!(r.update(&up_all(40, 3), &c), Proposal::Idle);
        assert_eq!(r.state, TapState::Idle);
    }

    #[test]
    fn fingers_lifting_before_the_last_are_still_one_tap_with_peak_count() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 4), &c);
        // Three lift, one remains: count drops to 1 but the attempt peaked at 4.
        let mut two_lifted = down(20, 1);
        two_lifted
            .contacts
            .extend((1..4).map(|i| contact(i, Vec2::new(10.0, 30.0), 0.0, true)));
        assert_eq!(r.update(&two_lifted, &c), Proposal::Possible);
        assert_eq!(
            expect_discrete(r.update(&up_all(40, 1), &c)),
            GestureKind::Tap { fingers: 4 }
        );
    }

    #[test]
    fn zero_contact_frames_while_idle_are_idle() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        assert_eq!(r.update(&frame(0, vec![]), &c), Proposal::Idle);
        assert_eq!(r.state, TapState::Idle);
    }

    #[test]
    fn empty_touch_frames_while_pending_keep_the_window_open() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        assert_eq!(r.update(&frame(100, vec![]), &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros::from_ms(340)));
    }

    #[test]
    fn timestamps_before_start_do_not_underflow_duration() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(100, 3), &c);
        // Non-monotonic clock: lift stamped earlier than the start. Duration saturates to 0.
        assert!(matches!(r.update(&up_all(50, 3), &c), Proposal::Begin(_)));
    }

    #[test]
    fn deadline_near_u64_max_saturates_instead_of_overflowing() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        let near_max = Micros(u64::MAX - 10);
        r.state = TapState::Touching {
            since: near_max,
            fingers: 2,
            second: false,
        };
        // Lift frame at near_max: deadline = near_max + window, saturated to u64::MAX.
        let mut lift = up_all(0, 2);
        lift.t = near_max;
        assert_eq!(r.update(&lift, &c), Proposal::Possible);
        assert_eq!(r.next_deadline(), Some(Micros(u64::MAX)));
    }

    #[test]
    fn reset_drops_pending_window() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        r.reset();
        assert_eq!(r.next_deadline(), None);
        assert_eq!(r.update(&down(100, 2), &c), Proposal::Possible);
        assert_eq!(
            r.state,
            TapState::Touching {
                since: Micros::from_ms(100),
                fingers: 2,
                second: false
            }
        );
    }

    #[test]
    fn reset_clears_failed_state() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        assert_eq!(r.update(&down(0, 5), &c), Proposal::Fail);
        r.reset();
        assert_eq!(r.update(&down(0, 3), &c), Proposal::Possible);
    }

    #[test]
    fn feed_helper_drives_full_double_tap_sequence() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        let seq = [down(0, 2), up_all(40, 2), down(120, 2), up_all(160, 2)];
        let out = feed(&mut r, &c, &seq);
        assert_eq!(out[0], Proposal::Possible);
        assert_eq!(out[1], Proposal::Possible);
        assert_eq!(out[2], Proposal::Possible);
        assert_eq!(
            expect_discrete(out[3].clone()),
            GestureKind::DoubleTap { fingers: 2 }
        );
    }

    #[test]
    fn non_finite_travel_fails_the_attempt() {
        for travel in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut r = TapRecognizer::new();
            let c = tap_cfg();
            r.update(&down(0, 3), &c);
            assert_eq!(
                r.update(&with_travel(down(8, 3), travel), &c),
                Proposal::Fail,
                "travel {travel}"
            );
        }
    }

    #[test]
    fn non_finite_travel_limit_never_taps() {
        for limit in [f32::NAN, f32::NEG_INFINITY] {
            let mut r = TapRecognizer::new();
            let mut c = tap_cfg();
            c.tap_max_travel_mm = limit;
            assert_eq!(r.update(&down(0, 3), &c), Proposal::Fail, "limit {limit}");
        }
    }

    #[test]
    fn zero_travel_limit_rejects_even_a_stationary_tap() {
        // Limit is exclusive, so a limit of 0 mm admits no tap at all.
        let mut r = TapRecognizer::new();
        let mut c = tap_cfg();
        c.tap_max_travel_mm = 0.0;
        assert_eq!(r.update(&down(0, 3), &c), Proposal::Fail);
    }

    #[test]
    fn infinite_travel_limit_never_disqualifies_on_travel() {
        let mut r = TapRecognizer::new();
        let mut c = tap_cfg();
        c.tap_max_travel_mm = f32::INFINITY;
        r.update(&with_travel(down(0, 3), 1000.0), &c);
        assert!(matches!(
            r.update(&with_travel(up_all(40, 3), 1000.0), &c),
            Proposal::Begin(_)
        ));
    }

    #[test]
    fn duration_boundary_is_exact_to_the_microsecond() {
        let c = tap_cfg();
        let limit = c.tap_max_duration.0;

        let mut at_limit = TapRecognizer::new();
        at_limit.update(&down(0, 3), &c);
        let mut lift = up_all(0, 3);
        lift.t = Micros(limit);
        assert!(matches!(at_limit.update(&lift, &c), Proposal::Begin(_)));

        let mut over = TapRecognizer::new();
        over.update(&down(0, 3), &c);
        let mut lift = up_all(0, 3);
        lift.t = Micros(limit + 1);
        assert_eq!(over.update(&lift, &c), Proposal::Fail);
    }

    #[test]
    fn physical_click_on_the_lift_frame_cancels_the_tap() {
        let mut r = TapRecognizer::new();
        let c = tap_cfg();
        r.update(&down(0, 3), &c);
        let mut lift = up_all(40, 3);
        lift.button = true;
        assert_eq!(r.update(&lift, &c), Proposal::Fail);
        assert_eq!(r.state, TapState::Failed);
    }

    #[test]
    fn physical_click_during_the_second_touch_suppresses_double_tap() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        let mut clicked = down(120, 2);
        clicked.button = true;
        assert_eq!(r.update(&clicked, &c), Proposal::Fail);
        assert_eq!(r.update(&up_all(160, 2), &c), Proposal::Idle);
    }

    #[test]
    fn three_finger_drag_never_taps_because_tap_fails_before_drag_can_begin() {
        // GESTURE_ENGINE.md §4.2: the tap travel limit must sit below the drag start distance.
        let c = tap_cfg();
        assert!(c.tap_max_travel_mm < c.drag_start_mm);

        let mut r = TapRecognizer::new();
        let mut out = vec![r.update(&down(0, 3), &c)];
        // Fingers slide in steps; the tap fails at 1.6 mm, before the 2.0 mm drag start.
        for (i, travel) in [0.5_f32, 1.0, 1.6, 2.0].into_iter().enumerate() {
            out.push(r.update(&with_travel(down(8 * (i as u64 + 1), 3), travel), &c));
        }
        out.push(r.update(&with_travel(up_all(80, 3), 2.0), &c));

        assert_eq!(out[1], Proposal::Possible);
        assert_eq!(out[2], Proposal::Possible);
        assert_eq!(out[3], Proposal::Fail);
        assert!(out.iter().all(|p| !matches!(p, Proposal::Begin(_))));
    }

    #[test]
    fn double_tap_window_is_exact_to_the_microsecond() {
        let c = smart_cfg();
        let deadline = Micros::from_ms(40) + c.double_tap_window;
        let mut r = TapRecognizer::new();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        let mut one_us_early = down(0, 2);
        one_us_early.t = Micros(deadline.0 - 1);
        assert_eq!(r.update(&one_us_early, &c), Proposal::Possible);
        assert!(matches!(r.state, TapState::Touching { second: true, .. }));
    }

    #[test]
    fn second_touch_and_lift_in_the_same_millisecond_is_a_double_tap() {
        let mut r = TapRecognizer::new();
        let c = smart_cfg();
        r.update(&down(0, 2), &c);
        r.update(&up_all(40, 2), &c);
        r.update(&down(40, 2), &c);
        assert_eq!(
            expect_discrete(r.update(&up_all(40, 2), &c)),
            GestureKind::DoubleTap { fingers: 2 }
        );
    }

    // ───────────── the secondary click of a two-finger tap ─────────────

    use crate::recognizers::testing::{nothing, play, play_frames, two, v};
    use crate::testkit::Script;

    fn both() -> EngineConfig {
        EngineConfig {
            smart_zoom: true,
            secondary_tap: true,
            scroll: true,
            pointer: true,
            ..nothing()
        }
    }

    const SECONDARY: GestureKind = GestureKind::Tap { fingers: 2 };

    fn discrete(ev: &[GestureEvent]) -> Vec<GestureKind> {
        ev.iter()
            .filter(|e| e.phase == Phase::Discrete)
            .map(|e| e.kind)
            .collect()
    }

    fn pair() -> [Vec2; 2] {
        [v(40.0, 30.0), v(60.0, 30.0)]
    }

    /// Review finding 1: Windows clicked on the first tap of every double tap.
    #[test]
    fn a_double_tap_makes_no_secondary_click_and_a_single_tap_exactly_one() {
        let once = two().hold_ms(56).up_all();
        let frames = once.frames();
        let lifted = frames.last().unwrap().t;
        let ev = play_frames(&both(), &frames);
        assert_eq!(discrete(&ev), [SECONDARY]);
        assert_eq!(
            ev[0].t,
            Micros(lifted.0 + both().double_tap_window.0),
            "at the end of the window"
        );
        let twice = two()
            .hold_ms(56)
            .up_all()
            .hold_ms(100)
            .down(&pair())
            .hold_ms(56)
            .up_all();
        assert_eq!(
            discrete(&play(&both(), twice)),
            [GestureKind::DoubleTap { fingers: 2 }]
        );
    }

    #[test]
    fn without_smart_zoom_the_secondary_click_does_not_wait() {
        let c = both().basics();
        let frames = two().hold_ms(56).up_all().frames();
        let ev = play_frames(&c, &frames);
        assert_eq!(discrete(&ev), [SECONDARY]);
        assert_eq!(ev[0].t, frames.last().unwrap().t);
    }

    /// Whatever the hand does next, the click of the first tap is neither lost nor doubled, and
    /// it comes before what follows.
    #[test]
    fn the_secondary_click_survives_every_next_touch() {
        let first = || two().hold_ms(56).up_all().hold_ms(60);
        let next: [(&str, Script); 5] = [
            (
                "pointing",
                first()
                    .down(&[v(40.0, 30.0)])
                    .hold_ms(8)
                    .move_all(v(20.0, 0.0), 160)
                    .up_all(),
            ),
            (
                "scrolling",
                first()
                    .down(&pair())
                    .hold_ms(48)
                    .move_all(v(0.0, 20.0), 160)
                    .up_all(),
            ),
            (
                "one-finger tap",
                first().down(&[v(40.0, 30.0)]).hold_ms(56).up_all(),
            ),
            (
                "resting two fingers",
                first().down(&pair()).hold_ms(600).up_all(),
            ),
            (
                "press",
                first().down(&pair()).press(true).press(false).up_all(),
            ),
        ];
        for (case, script) in next {
            let ev = play(&both(), script);
            assert_eq!(discrete(&ev), [SECONDARY], "{case}");
            assert_eq!(ev[0].kind, SECONDARY, "{case}: first of all");
        }
    }

    #[test]
    fn a_three_finger_tap_after_a_two_finger_tap_runs_both() {
        let c = EngineConfig {
            tap_three_finger: true,
            ..both()
        };
        let script = two()
            .hold_ms(56)
            .up_all()
            .hold_ms(60)
            .down(&[v(30.0, 30.0), v(45.0, 30.0), v(60.0, 30.0)])
            .hold_ms(56)
            .up_all();
        assert_eq!(
            discrete(&play(&c, script)),
            [SECONDARY, GestureKind::Tap { fingers: 3 }]
        );
    }
}
