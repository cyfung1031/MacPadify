//! Three-finger drag. State machine: GESTURE_ENGINE.md §4.1.
//! Background: references/threefingerdragonwindows.md §4, references/libinput-three-finger-drag.md.
//!
//! Decisions where the spec is open or ambiguous:
//! - "Gesture origin had 3 fingers" means `session_max_count == 3`. If the origin is 3 and the
//!   count later differs from 3, or the origin exceeds 3, the touch is `Failed` until all fingers lift.
//! - Arming travel is the longest per-finger *net* displacement from the position each finger had
//!   when arming began (its anchor). Net displacement is frame-rate independent and bounded for
//!   zero-mean sensor noise, so resting jitter cannot start a drag. Anchors are reset when the
//!   finger ids change.
//! - Arming travel must reach `drag_start_mm` within `ARM_WINDOW` of the window opening. A window
//!   that expires first re-anchors at the current positions and opens a new one. Resting fingers
//!   that creep over seconds therefore never accumulate a start, while a deliberate start does.
//! - Thumbs are not fingers. A resting thumb neither changes the origin nor blocks arming or
//!   dragging, and its motion never moves the cursor (`TouchState::fingers`).
//! - A 4th finger during `Dragging` enters `Releasing` like any other origin≠3 case (spec §4.1),
//!   not an immediate end. `accepts_count` is true while the drag owns the touch, so the arbiter
//!   hands every count to this state machine. `Releasing` cannot resume because the origin stays above 3.
//! - `drag_release_delay == 0` ends the drag on the frame that leaves `Dragging`; no `Releasing` state.
//! - While `Dragging`, every settled frame emits a `Change`, including zero-delta frames. The mapper's
//!   `smoothing_frames` window counts frames (reference `CursorAveraging`), so suppressing still frames
//!   would hold pending motion until the next move. Frames dropped by the jump filter, id changes or
//!   non-finite deltas emit nothing.
//! - Arming ignores discontinuities: a frame in which any finger moved more than `drag_max_jump_mm`
//!   (when non-zero) re-anchors with zero travel instead of counting toward `drag_start_mm`.
//! - A release ends stamped at its deadline, whether a tick or a later frame observes it.
//! - Deadlines are `TouchState::t` plus the delay, saturating. Timestamps are never subtracted, so
//!   equal or backwards times cannot underflow. Deadlines use the latest frame time.
//! - Re-placing three fingers during `Releasing` resumes only with `count == 3`. Two fingers do
//!   not resume (libinput parity).
//! - After a deadline end, a later three-finger touch re-arms from zero travel. It does not
//!   resume the old drag.
//!
//! Allocation: none. `Proposal` carries an inline `EventBuf`, so emitting an event does not
//! allocate.

use mp_core::{Micros, Vec2};

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// Contact id and the position it had when arming began.
type Anchor = (u32, Vec2);

/// How long arming travel has to reach `drag_start_mm`. A window opens when arming begins, and again
/// when one expires or the finger ids change. A deliberate start covers 2 mm in about 300 ms, well
/// inside the window. At the default 2 mm, a start must average more than 2 mm/s. Resting fingers
/// that creep more slowly gain less than 2 mm per window, so they never start a drag. Apple's and
/// libinput's public docs give no timing, so this is MacPadify's choice. It is listed for calibration
/// on hardware in `references/macos-trackpad.md`.
const ARM_WINDOW: Micros = Micros::from_ms(1000);

/// True while `now` is inside the window that opened at `start`. A time before `start` (a clock that
/// stepped back) is outside it, so it cannot stretch a window. Compared, never subtracted.
fn window_open(start: Micros, now: Micros) -> bool {
    start <= now && now.0 < start.0.saturating_add(ARM_WINDOW.0)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DragState {
    Idle,
    /// Three settled fingers down. `travel_mm` is the longest net displacement from `anchors`;
    /// the drag begins once it reaches `drag_start_mm` while the window is open (`ARM_WINDOW` after
    /// `window_start`).
    Arming {
        travel_mm: f32,
        anchors: [Anchor; 3],
        window_start: Micros,
    },
    /// Button is down.
    Dragging,
    /// Fingers dropped below the drag set; button stays down until `deadline`.
    Releasing {
        deadline: Micros,
    },
    /// Touch rejected (origin not three, or three lost before drag start). Ignored until all lift.
    Failed,
}

pub struct ThreeFingerDragRecognizer {
    state: DragState,
}

impl ThreeFingerDragRecognizer {
    pub fn new() -> Self {
        ThreeFingerDragRecognizer {
            state: DragState::Idle,
        }
    }

    pub fn state(&self) -> DragState {
        self.state
    }

    fn event(t: Micros, phase: Phase, delta: Vec2) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::Drag { delta },
        }
    }

    /// Dragging ends or pauses: drop now if the delay is zero, else enter `Releasing`.
    fn begin_release(&mut self, now: Micros, cfg: &EngineConfig) -> Proposal {
        if cfg.drag_release_delay == Micros::ZERO {
            self.state = DragState::Idle;
            return Proposal::End(EventBuf::one(Self::event(now, Phase::End, Vec2::ZERO)));
        }
        let deadline = Micros(now.0.saturating_add(cfg.drag_release_delay.0));
        self.state = DragState::Releasing { deadline };
        Proposal::Continue(EventBuf::new())
    }

    /// One frame of an active drag: emit the longest settled delta as `Change`.
    fn drag_step(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        self.state = DragState::Dragging;
        if s.ids_changed {
            return Proposal::Continue(EventBuf::new());
        }
        let d = s.longest_settled_delta();
        let jump = cfg.drag_max_jump_mm > 0.0 && d.length() > cfg.drag_max_jump_mm;
        if jump || !d.x.is_finite() || !d.y.is_finite() {
            return Proposal::Continue(EventBuf::new());
        }
        Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, d)))
    }

    /// `Idle`/`Arming`/`Failed`: wait for three settled fingers, then measure net travel.
    fn arm_step(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        if s.count == 0 {
            self.state = DragState::Idle;
            return Proposal::Idle;
        }
        if self.state == DragState::Failed {
            return Proposal::Fail;
        }
        if s.session_max_count > 3 || (s.session_max_count == 3 && s.count != 3) {
            self.state = DragState::Failed;
            return Proposal::Fail;
        }
        let three_down = s.session_max_count == 3 && s.count == 3;
        if !three_down || !s.fingers().all(|c| c.settled) {
            self.state = DragState::Idle;
            return Proposal::Possible;
        }
        // A one-frame step larger than `drag_max_jump_mm` is a sensor discontinuity, not motion:
        // it re-anchors instead of counting as arming travel, so it cannot press the button.
        let jumped = cfg.drag_max_jump_mm > 0.0
            && s.fingers().any(|c| {
                let d = (c.pos - c.prev_pos).length();
                !d.is_finite() || d > cfg.drag_max_jump_mm
            });
        // Keep the anchors and window while the same ids stay down and the window is open. Otherwise
        // open a new window at the current positions with zero travel, so a reassigned id cannot show
        // up as a jump and a slow creep cannot accumulate across windows.
        let (anchors, travel, window_start) = match self.state {
            DragState::Arming {
                anchors,
                window_start,
                ..
            } if !s.ids_changed && !jumped && window_open(window_start, s.t) => {
                match net_travel(&anchors, s) {
                    Some(t) => (anchors, t, window_start),
                    None => fresh_window(s),
                }
            }
            _ => fresh_window(s),
        };
        if travel >= cfg.drag_start_mm {
            self.state = DragState::Dragging;
            return Proposal::Begin(EventBuf::one(Self::event(s.t, Phase::Begin, Vec2::ZERO)));
        }
        self.state = DragState::Arming {
            travel_mm: travel,
            anchors,
            window_start,
        };
        Proposal::Possible
    }

    /// `Releasing`: resume on three fingers, end at the deadline, otherwise wait. A late frame
    /// ends the drag stamped at the deadline, the instant it actually ended.
    fn releasing_step(&mut self, s: &TouchState, cfg: &EngineConfig, deadline: Micros) -> Proposal {
        if s.t >= deadline {
            self.state = DragState::Idle;
            return Proposal::End(EventBuf::one(Self::event(deadline, Phase::End, Vec2::ZERO)));
        }
        if s.session_max_count == 3 && s.count == 3 {
            return self.drag_step(s, cfg);
        }
        Proposal::Continue(EventBuf::new())
    }
}

/// Anchors for the three fingers. Only called once exactly three are touching.
fn anchors_now(s: &TouchState) -> [Anchor; 3] {
    let mut anchors = [(0, Vec2::ZERO); 3];
    for (slot, c) in anchors.iter_mut().zip(s.fingers()) {
        *slot = (c.id, c.pos);
    }
    anchors
}

/// Anchors at the current positions, zero travel, and a window opening at `s.t`.
fn fresh_window(s: &TouchState) -> ([Anchor; 3], f32, Micros) {
    (anchors_now(s), 0.0, s.t)
}

/// Longest displacement of any anchored finger from its anchor. Non-finite positions are
/// ignored, so a bad sample cannot start a drag. `None` when an anchored id is no longer touching.
fn net_travel(anchors: &[Anchor; 3], s: &TouchState) -> Option<f32> {
    let mut best = 0.0_f32;
    for &(id, origin) in anchors {
        let c = s.fingers().find(|c| c.id == id)?;
        let d = (c.pos - origin).length();
        if d.is_finite() && d > best {
            best = d;
        }
    }
    Some(best)
}

impl Default for ThreeFingerDragRecognizer {
    fn default() -> Self {
        Self::new()
    }
}

impl Recognizer for ThreeFingerDragRecognizer {
    fn id(&self) -> RecognizerId {
        RecognizerId::ThreeFingerDrag
    }

    fn priority(&self) -> u8 {
        75
    }

    /// While arming, only 0–3 fingers are handled. Once the drag owns the touch, every count is
    /// accepted so the state machine can route it: 2 fingers (`continue_with_two`) or a 4th finger
    /// go to `Releasing` instead of being cut off by the arbiter.
    fn accepts_count(&self, n: u8) -> bool {
        matches!(
            self.state,
            DragState::Dragging | DragState::Releasing { .. }
        ) || n <= 3
    }

    /// Transitions (`s.count` = touching fingers, `s.session_max_count` = origin):
    /// - `Idle`/`Arming`/`Failed`: 0 fingers → `Idle`. Origin >3, or origin 3 with count ≠ 3 → `Failed`
    ///   (until all lift). Count ≠ 3, or any finger unsettled → `Idle`, `Possible`.
    ///   Three settled fingers: `Arming` tracks the longest net displacement from the anchors taken
    ///   when the window opened. At `drag_start_mm`, before the window ends → `Dragging`, `Begin` (zero
    ///   delta, no move during arming). An expired window re-anchors and reopens (`ARM_WINDOW`).
    /// - `Dragging`: origin 3 and count 3, or count 2 with `drag_continue_with_two` → `Continue`
    ///   with `Change` carrying the longest settled delta. Skipped (empty `Continue`) when ids changed,
    ///   when the delta exceeds `drag_max_jump_mm` (if non-zero), or when it is not finite.
    ///   Otherwise → `begin_release` (`Releasing` with deadline `t + release_delay`, or `End` if the delay is 0).
    /// - `Releasing`: `t >= deadline` → `End`. Origin 3 and count 3 → `Dragging` (no `Begin`). Otherwise `Continue` (empty).
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        match self.state {
            DragState::Releasing { deadline } => self.releasing_step(s, cfg, deadline),
            DragState::Dragging => {
                let keeps = s.session_max_count == 3
                    && (s.count == 3 || (s.count == 2 && cfg.drag_continue_with_two));
                if keeps {
                    self.drag_step(s, cfg)
                } else {
                    self.begin_release(s.t, cfg)
                }
            }
            DragState::Idle | DragState::Arming { .. } | DragState::Failed => self.arm_step(s, cfg),
        }
    }

    fn tick(&mut self, now: Micros, _cfg: &EngineConfig) -> Proposal {
        match self.state {
            // Stamped at the deadline, not `now`: output does not depend on tick latency.
            DragState::Releasing { deadline } if now >= deadline => {
                self.state = DragState::Idle;
                Proposal::End(EventBuf::one(Self::event(deadline, Phase::End, Vec2::ZERO)))
            }
            _ => Proposal::Idle,
        }
    }

    fn next_deadline(&self) -> Option<Micros> {
        match self.state {
            DragState::Releasing { deadline } => Some(deadline),
            _ => None,
        }
    }

    fn reset(&mut self) {
        self.state = DragState::Idle;
    }

    /// Stuck-button guard: `Dragging` and `Releasing` hold the button and emit `Cancel`.
    /// `Idle`, `Arming` and `Failed` hold nothing and emit nothing.
    fn cancel(&mut self, now: Micros) -> EventBuf {
        let holding = matches!(
            self.state,
            DragState::Dragging | DragState::Releasing { .. }
        );
        self.reset();
        if holding {
            EventBuf::one(Self::event(now, Phase::Cancel, Vec2::ZERO))
        } else {
            EventBuf::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tracker::{ContactClass, TrackedContact};

    fn cfg() -> EngineConfig {
        EngineConfig::compile(
            &mp_config::Settings::default(),
            &mp_core::DeviceInfo::mock(),
        )
    }

    fn at(ms: u64) -> Micros {
        Micros::from_ms(ms)
    }

    fn spot(id: u32) -> Vec2 {
        Vec2::new(30.0 + 15.0 * id as f32, 30.0)
    }

    /// A finger at `pos`, having moved by `delta` since the previous frame.
    fn finger_at(id: u32, pos: Vec2, delta: Vec2, settled: bool) -> TrackedContact {
        TrackedContact {
            id,
            down_at: Micros::ZERO,
            start_pos: spot(id),
            pos,
            prev_pos: pos - delta,
            velocity: Vec2::ZERO,
            total_travel_mm: 0.0,
            class: ContactClass::Finger,
            settled,
            lifted: false,
        }
    }

    /// A finger at its fixed spot, moved by `delta` since the previous frame.
    fn finger(id: u32, delta: Vec2, settled: bool) -> TrackedContact {
        finger_at(id, spot(id), delta, settled)
    }

    fn fingers(ids: &[u32], delta: Vec2, settled: bool) -> Vec<TrackedContact> {
        ids.iter().map(|&id| finger(id, delta, settled)).collect()
    }

    /// Three settled fingers whose positions have advanced to `spot + offset`, each moving
    /// `delta` in the last frame. Arming measures displacement from the anchors, so tests that
    /// exercise travel need positions that actually move between frames.
    fn three_at(offset: Vec2, delta: Vec2) -> Vec<TrackedContact> {
        [0, 1, 2]
            .iter()
            .map(|&id| finger_at(id, spot(id) + offset, delta, true))
            .collect()
    }

    /// Anchor placeholder for hand-built `Arming` states.
    const NO_ANCHORS: [Anchor; 3] = [(0, Vec2::ZERO); 3];

    /// Travel while arming, `None` in any other state.
    fn travel_of(r: &ThreeFingerDragRecognizer) -> Option<f32> {
        match r.state() {
            DragState::Arming { travel_mm, .. } => Some(travel_mm),
            _ => None,
        }
    }

    fn three(delta: Vec2) -> Vec<TrackedContact> {
        fingers(&[0, 1, 2], delta, true)
    }

    /// The tracker keeps a lifted contact for one frame; it does not count as touching.
    fn lift(mut c: TrackedContact) -> TrackedContact {
        c.lifted = true;
        c
    }

    fn touch(
        t: Micros,
        contacts: Vec<TrackedContact>,
        session_max: u8,
        ids_changed: bool,
    ) -> TouchState {
        let count = contacts.iter().filter(|c| !c.lifted).count() as u8;
        TouchState {
            t,
            dt: at(8),
            contacts,
            count,
            ids_changed,
            session_max_count: session_max,
            ..Default::default()
        }
    }

    fn events(p: &Proposal) -> &[GestureEvent] {
        match p {
            Proposal::Begin(e) | Proposal::Continue(e) | Proposal::End(e) => e,
            other => panic!("expected events, got {other:?}"),
        }
    }

    fn delta_of(e: &GestureEvent) -> Vec2 {
        match e.kind {
            GestureKind::Drag { delta } => delta,
            other => panic!("expected Drag, got {other:?}"),
        }
    }

    /// Feeds three settled fingers moving 0.5 mm per frame (8 ms apart) from `t0_ms` until the
    /// recognizer begins with the default `drag_start_mm` of 2.0. Returns the Begin frame time.
    fn begin_drag(r: &mut ThreeFingerDragRecognizer, cfg: &EngineConfig, t0_ms: u64) -> u64 {
        for i in 0..20u64 {
            let t = t0_ms + i * 8;
            let step = Vec2::new(0.5, 0.0);
            let offset = Vec2::new(0.5 * i as f32, 0.0);
            match r.update(&touch(at(t), three_at(offset, step), 3, false), cfg) {
                Proposal::Begin(e) => {
                    assert_eq!(e.len(), 1);
                    assert_eq!(e[0].phase, Phase::Begin);
                    assert_eq!(delta_of(&e[0]), Vec2::ZERO);
                    return t;
                }
                Proposal::Possible => {}
                other => panic!("unexpected {other:?} at {t} ms"),
            }
        }
        panic!("drag never began");
    }

    fn dragging(cfg: &EngineConfig) -> ThreeFingerDragRecognizer {
        let mut r = ThreeFingerDragRecognizer::new();
        begin_drag(&mut r, cfg, 0);
        assert_eq!(r.state(), DragState::Dragging);
        r
    }

    // --- Existing behaviour ---

    #[test]
    fn release_deadline_ends_drag() {
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Releasing {
            deadline: Micros(1000),
        };
        let cfg = cfg();
        assert_eq!(r.next_deadline(), Some(Micros(1000)));
        assert_eq!(r.tick(Micros(999), &cfg), Proposal::Idle);
        assert!(
            matches!(r.tick(Micros(1000), &cfg), Proposal::End(ev) if ev[0].phase == Phase::End)
        );
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn cancel_while_dragging_releases_button() {
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Dragging;
        let ev = r.cancel(Micros(5));
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].phase, Phase::Cancel);
        assert!(r.cancel(Micros(6)).is_empty());
    }

    // --- Start: Idle -> Arming -> Dragging ---

    #[test]
    fn one_and_two_fingers_before_third_are_possible() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let one = r.update(
            &touch(at(0), fingers(&[0], Vec2::ZERO, true), 1, false),
            &cfg,
        );
        assert_eq!(one, Proposal::Possible);
        let two = r.update(
            &touch(at(8), fingers(&[0, 1], Vec2::ZERO, true), 2, false),
            &cfg,
        );
        assert_eq!(two, Proposal::Possible);
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn unsettled_third_finger_waits_for_settle_without_travel() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let p = r.update(
            &touch(
                at(0),
                fingers(&[0, 1, 2], Vec2::new(5.0, 0.0), false),
                3,
                false,
            ),
            &cfg,
        );
        assert_eq!(p, Proposal::Possible);
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn settled_three_fingers_enter_arming_with_zero_travel_when_still() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let p = r.update(&touch(at(0), three(Vec2::ZERO), 3, false), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    /// Positions advance by `step` per frame (8 ms apart) for `frames` frames, from the spot.
    fn walk(
        r: &mut ThreeFingerDragRecognizer,
        cfg: &EngineConfig,
        step_of: impl Fn(u64) -> Vec2,
        frames: u64,
    ) -> Vec<Proposal> {
        let mut offset = Vec2::ZERO;
        let mut out = Vec::new();
        for i in 0..frames {
            let step = step_of(i);
            offset += step;
            out.push(r.update(&touch(at(i * 8), three_at(offset, step), 3, false), cfg));
        }
        out
    }

    #[test]
    fn resting_jitter_never_starts_a_drag() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // Zero-mean wobble of up to 0.3 mm per frame, 1000 frames. Its net displacement stays
        // within 0.3 mm, far below the 2 mm start distance.
        let wobble = |i: u64| {
            if i & 1 == 0 {
                Vec2::new(0.3, 0.0)
            } else {
                Vec2::new(-0.3, 0.0)
            }
        };
        for (i, p) in walk(&mut r, &cfg, wobble, 1000).iter().enumerate() {
            assert_eq!(*p, Proposal::Possible, "frame {i}");
        }
        assert!(travel_of(&r).unwrap() <= 0.31);
    }

    #[test]
    fn slow_steady_start_below_old_per_frame_floor_still_begins() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // 1/32 mm per 8 ms (3.9 mm/s). Each step is below the 0.05 mm per-frame floor that a
        // summing design would need, so such a design never began. Net displacement reaches 2 mm
        // after 64 frames (512 ms).
        let slow = |_| Vec2::new(1.0 / 32.0, 0.0);
        let proposals = walk(&mut r, &cfg, slow, 100);
        let begin = proposals
            .iter()
            .position(|p| matches!(p, Proposal::Begin(_)))
            .expect("slow start must begin");
        assert_eq!(begin, 64);
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn frame_rate_does_not_change_start_distance() {
        // Same 2 mm of net motion: 4 frames of 0.5 mm at 8 ms, or 64 frames of 1/32 mm at 1 ms.
        // Both begin on the frame that reaches 2 mm. The 1 ms case is below a 0.05 mm per-frame
        // floor, which is why the floor design depended on the sample rate.
        for (frames, step, dt_ms) in [(4u64, 0.5_f32, 8u64), (64, 1.0 / 32.0, 1)] {
            let cfg = cfg();
            let mut r = ThreeFingerDragRecognizer::new();
            let mut began = None;
            for i in 0..=frames {
                let offset = Vec2::new(step * i as f32, 0.0);
                let p = r.update(
                    &touch(
                        at(i * dt_ms),
                        three_at(offset, Vec2::new(step, 0.0)),
                        3,
                        false,
                    ),
                    &cfg,
                );
                if matches!(p, Proposal::Begin(_)) {
                    began = Some(i);
                    break;
                }
            }
            assert_eq!(began, Some(frames), "step {step} mm, dt {dt_ms} ms");
        }
    }

    #[test]
    fn sustained_motion_accumulates_until_start_distance_then_begins() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // Anchors are taken on the arming frame (t = 0), so four 0.5 mm steps after it reach
        // 2.0 mm at t = 32 ms.
        assert_eq!(begin_drag(&mut r, &cfg, 0), 32);
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn travel_arming_frames_emit_no_motion() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let proposals = walk(&mut r, &cfg, |_| Vec2::new(0.5, 0.0), 4);
        assert!(proposals.iter().all(|p| *p == Proposal::Possible));
        assert_eq!(travel_of(&r), Some(1.5));
    }

    #[test]
    fn travel_uses_longest_finger_not_sum_of_fingers() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // Each finger moves 0.6 mm per frame. Longest-finger net travel is 0.6 per frame, so the
        // drag begins at frame 4 (2.4 mm). Summing across fingers would begin at frame 2.
        let proposals = walk(&mut r, &cfg, |_| Vec2::new(0.6, 0.0), 10);
        let begun_at = proposals
            .iter()
            .position(|p| matches!(p, Proposal::Begin(_)));
        assert_eq!(begun_at, Some(4));
    }

    #[test]
    fn reversing_motion_reduces_net_travel_instead_of_accumulating() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // 1.5 mm out and 1.5 mm back, repeatedly. Path length grows without bound, but the
        // excursion from the anchor (taken at 0.5 mm) never exceeds 1.0 mm.
        let zigzag = |i: u64| match i % 6 {
            0..=2 => Vec2::new(0.5, 0.0),
            _ => Vec2::new(-0.5, 0.0),
        };
        let proposals = walk(&mut r, &cfg, zigzag, 60);
        assert!(proposals.iter().all(|p| *p == Proposal::Possible));
        assert!(travel_of(&r).unwrap() <= 1.0 + 1e-4);
    }

    #[test]
    fn non_finite_position_does_not_start_a_drag() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.update(&touch(at(0), three(Vec2::ZERO), 3, false), &cfg);
        // A single infinite sample must not count as infinite travel.
        let bad = vec![
            finger_at(0, Vec2::new(f32::INFINITY, 30.0), Vec2::ZERO, true),
            finger_at(1, spot(1), Vec2::ZERO, true),
            finger_at(2, spot(2), Vec2::ZERO, true),
        ];
        assert_eq!(
            r.update(&touch(at(8), bad, 3, false), &cfg),
            Proposal::Possible
        );
        assert_eq!(travel_of(&r), Some(0.0));
        // NaN is ignored the same way.
        let nan = vec![
            finger_at(0, Vec2::new(f32::NAN, 30.0), Vec2::ZERO, true),
            finger_at(1, spot(1), Vec2::ZERO, true),
            finger_at(2, spot(2), Vec2::ZERO, true),
        ];
        assert_eq!(
            r.update(&touch(at(16), nan, 3, false), &cfg),
            Proposal::Possible
        );
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn id_change_while_arming_re_anchors_and_restarts_travel() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // Build up 1.5 mm of travel on ids 0..3, then the ids change: a reassigned id must not
        // turn into a jump, and the travel starts again from zero at the new anchors.
        walk(&mut r, &cfg, |_| Vec2::new(0.5, 0.0), 4);
        assert_eq!(travel_of(&r), Some(1.5));
        let reassigned = vec![
            finger_at(7, spot(0) + Vec2::new(2.0, 0.0), Vec2::ZERO, true),
            finger_at(1, spot(1) + Vec2::new(2.0, 0.0), Vec2::ZERO, true),
            finger_at(2, spot(2) + Vec2::new(2.0, 0.0), Vec2::ZERO, true),
        ];
        let p = r.update(&touch(at(40), reassigned, 3, true), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    /// Three fingers at their spots plus `offset`, and a thumb in the thumb zone. The thumb is
    /// classified `Thumb` (not a finger), `settled` as given. The touch counts three fingers.
    fn with_thumb(
        t_ms: u64,
        offset: Vec2,
        step: Vec2,
        thumb_pos: Vec2,
        thumb_settled: bool,
    ) -> TouchState {
        let mut contacts = three_at(offset, step);
        contacts.push(TrackedContact {
            class: ContactClass::Thumb,
            ..finger_at(9, thumb_pos, Vec2::ZERO, thumb_settled)
        });
        TouchState {
            t: at(t_ms),
            dt: at(8),
            contacts,
            count: 3,
            ids_changed: false,
            session_max_count: 3,
            ..Default::default()
        }
    }

    #[test]
    fn two_mm_within_300_ms_begins() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // Arming at t = 0, then 0.5 mm every 75 ms: 2.0 mm at t = 300 ms, inside the window.
        let mut began = None;
        for i in 0..=4u64 {
            let offset = Vec2::new(0.5 * i as f32, 0.0);
            let p = r.update(
                &touch(at(i * 75), three_at(offset, Vec2::new(0.5, 0.0)), 3, false),
                &cfg,
            );
            if matches!(p, Proposal::Begin(_)) {
                began = Some(i * 75);
                break;
            }
        }
        assert_eq!(began, Some(300));
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn two_mm_creep_over_four_seconds_never_begins() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // 0.004 mm every 8 ms: 0.5 mm/s, 2.0 mm at t = 4000 ms. Every window reopens, so no
        // window ever sees more than about 0.5 mm of it.
        for i in 0..=500u64 {
            let offset = Vec2::new(0.004 * i as f32, 0.0);
            let p = r.update(
                &touch(at(i * 8), three_at(offset, Vec2::new(0.004, 0.0)), 3, false),
                &cfg,
            );
            assert_eq!(p, Proposal::Possible, "frame {i} at {} ms", i * 8);
        }
        assert!(
            travel_of(&r).unwrap() <= 0.5,
            "travel {:?} must be bounded by one window of creep",
            travel_of(&r)
        );
    }

    #[test]
    fn expired_window_reanchors_and_restarts_travel_from_the_expiry_frame() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        assert_eq!(still_at(&mut r, &cfg, 0, 0.0), Proposal::Possible);
        assert_eq!(still_at(&mut r, &cfg, 500, 1.5), Proposal::Possible);
        assert_eq!(travel_of(&r), Some(1.5));
        // The window opened at 0 ms ends at 1000 ms: 1.5 mm does not carry over to the new window.
        assert_eq!(still_at(&mut r, &cfg, 1000, 1.5), Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
        assert_eq!(
            still_at(&mut r, &cfg, 1200, 2.5),
            Proposal::Possible,
            "1.0 mm of the new window"
        );
        assert_eq!(travel_of(&r), Some(1.0));
        assert!(
            matches!(still_at(&mut r, &cfg, 1400, 3.5), Proposal::Begin(_)),
            "2.0 mm inside the new window"
        );
    }

    /// Three fingers at `x` mm from their spots, still, at `ms`.
    fn still_at(
        r: &mut ThreeFingerDragRecognizer,
        cfg: &EngineConfig,
        ms: u64,
        x: f32,
    ) -> Proposal {
        r.update(
            &touch(at(ms), three_at(Vec2::new(x, 0.0), Vec2::ZERO), 3, false),
            cfg,
        )
    }

    #[test]
    fn two_mm_landing_on_the_expiry_frame_does_not_begin() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        assert_eq!(still_at(&mut r, &cfg, 0, 0.0), Proposal::Possible);
        // 2 mm arrives exactly when the window closes: the old window is spent, so it re-anchors.
        assert_eq!(still_at(&mut r, &cfg, 1000, 2.0), Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
        assert!(
            matches!(still_at(&mut r, &cfg, 1200, 4.0), Proposal::Begin(_)),
            "2 mm inside the new window begins"
        );
    }

    #[test]
    fn backward_clock_step_does_not_stretch_the_window() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        assert_eq!(still_at(&mut r, &cfg, 10_000, 0.0), Proposal::Possible);
        // The clock steps back 5 s. Without the guard the window would stay open until 11 s, so the
        // creep between the two frames would accumulate. The step closes the window instead.
        assert_eq!(still_at(&mut r, &cfg, 5_000, 1.5), Proposal::Possible);
        assert_eq!(
            travel_of(&r),
            Some(0.0),
            "old anchors must not survive a backward step"
        );
        assert_eq!(still_at(&mut r, &cfg, 5_500, 2.5), Proposal::Possible);
        assert_eq!(
            travel_of(&r),
            Some(1.0),
            "the new window opened at the step"
        );
        assert!(
            matches!(still_at(&mut r, &cfg, 5_900, 3.5), Proposal::Begin(_)),
            "2 mm inside the window opened at the step begins"
        );
    }

    #[test]
    fn resting_thumb_does_not_block_arming_or_count_as_a_finger() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        // The thumb is unsettled for the first frames, which would block arming if it counted.
        assert_eq!(
            r.update(
                &with_thumb(0, Vec2::ZERO, Vec2::ZERO, Vec2::new(40.0, 60.0), false),
                &cfg
            ),
            Proposal::Possible
        );
        let p = r.update(
            &with_thumb(
                100,
                Vec2::new(2.0, 0.0),
                Vec2::new(0.5, 0.0),
                Vec2::new(40.0, 60.0),
                true,
            ),
            &cfg,
        );
        assert!(
            matches!(p, Proposal::Begin(_)),
            "three fingers travelled 2 mm: {p:?}"
        );
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn thumb_motion_is_not_drag_motion() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        // The fingers rest; the thumb moves 3 mm in this frame. The cursor must not move.
        let mut s = with_thumb(200, Vec2::ZERO, Vec2::ZERO, Vec2::new(43.0, 60.0), true);
        s.contacts[3].prev_pos = Vec2::new(40.0, 60.0);
        match r.update(&s, &cfg) {
            Proposal::Continue(e) => assert_eq!(e.first().map(delta_of), Some(Vec2::ZERO)),
            other => panic!("expected Continue, got {other:?}"),
        }
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn travel_follows_current_net_displacement_not_peak() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        walk(&mut r, &cfg, |_| Vec2::new(0.5, 0.0), 3);
        assert_eq!(travel_of(&r), Some(1.0));
        // Fingers drift back to the anchor (offset 0.5): net displacement is 0, not the old peak.
        let back = three_at(Vec2::new(0.5, 0.0), Vec2::new(-0.5, 0.0));
        assert_eq!(
            r.update(&touch(at(24), back, 3, false), &cfg),
            Proposal::Possible
        );
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn unsettled_contact_motion_does_not_arm() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let mut c = three(Vec2::ZERO);
        c[0] = finger(0, Vec2::new(5.0, 0.0), false);
        let p = r.update(&touch(at(0), c, 3, false), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn ids_changed_frame_does_not_count_toward_travel() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let p = r.update(&touch(at(0), three(Vec2::new(5.0, 0.0)), 3, true), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn zero_start_distance_begins_on_first_settled_frame() {
        let mut cfg = cfg();
        cfg.drag_start_mm = 0.0;
        let mut r = ThreeFingerDragRecognizer::new();
        let p = r.update(&touch(at(0), three(Vec2::ZERO), 3, false), &cfg);
        assert!(matches!(p, Proposal::Begin(_)));
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn max_start_distance_needs_full_travel() {
        let mut cfg = cfg();
        cfg.drag_start_mm = 10.0;
        let mut r = ThreeFingerDragRecognizer::new();
        // Anchor at frame 0, then 0.5 mm per frame: frame k has 0.5 * k mm. 19 frames = 9.5 mm.
        let proposals = walk(&mut r, &cfg, |_| Vec2::new(0.5, 0.0), 20);
        assert!(proposals[..19].iter().all(|p| *p == Proposal::Possible));
        assert_eq!(travel_of(&r), Some(9.5));
        // Frame 20 reaches exactly 10.0 mm.
        assert!(matches!(proposals[19], Proposal::Possible));
        let p = r.update(
            &touch(
                at(20 * 8),
                three_at(Vec2::new(10.5, 0.0), Vec2::new(0.5, 0.0)),
                3,
                false,
            ),
            &cfg,
        );
        assert!(matches!(p, Proposal::Begin(_)));
    }

    #[test]
    fn nan_start_distance_never_begins() {
        let mut cfg = cfg();
        cfg.drag_start_mm = f32::NAN;
        let mut r = ThreeFingerDragRecognizer::new();
        let proposals = walk(&mut r, &cfg, |_| Vec2::new(3.0, 0.0), 50);
        assert!(proposals.iter().all(|p| *p == Proposal::Possible));
        // Travel still accumulates (49 steps * 3 mm); the comparison is what never succeeds.
        assert_eq!(travel_of(&r), Some(147.0));
    }

    #[test]
    fn zero_count_while_arming_returns_to_idle() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.update(&touch(at(0), three(Vec2::new(0.5, 0.0)), 3, false), &cfg);
        assert!(matches!(r.state(), DragState::Arming { .. }));
        let p = r.update(&touch(at(8), vec![], 0, false), &cfg);
        assert_eq!(p, Proposal::Idle);
        assert_eq!(r.state(), DragState::Idle);
    }

    // --- Failure: origin not three, until all lift ---

    #[test]
    fn fourth_finger_before_drag_fails_until_all_lift() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.update(&touch(at(0), three(Vec2::new(0.5, 0.0)), 3, false), &cfg);
        // Four fingers: origin is now 4.
        let four = fingers(&[0, 1, 2, 3], Vec2::new(0.5, 0.0), true);
        assert_eq!(
            r.update(&touch(at(8), four, 4, false), &cfg),
            Proposal::Fail
        );
        assert_eq!(r.state(), DragState::Failed);
        // Back to three settled fingers: still failed, no Begin.
        assert_eq!(
            r.update(&touch(at(16), three(Vec2::new(5.0, 0.0)), 4, false), &cfg),
            Proposal::Fail
        );
        // All lift: back to idle, then a fresh three-finger touch can arm.
        assert_eq!(
            r.update(&touch(at(24), vec![], 0, false), &cfg),
            Proposal::Idle
        );
        assert_eq!(r.state(), DragState::Idle);
        let p = r.update(&touch(at(32), three(Vec2::ZERO), 3, false), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn lifting_one_of_three_before_start_fails_even_if_replaced() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.update(&touch(at(0), three(Vec2::new(0.5, 0.0)), 3, false), &cfg);
        let two = vec![
            finger(0, Vec2::ZERO, true),
            finger(1, Vec2::ZERO, true),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        assert_eq!(r.update(&touch(at(8), two, 3, false), &cfg), Proposal::Fail);
        assert_eq!(r.state(), DragState::Failed);
        // The third finger returns: still failed, no re-arm.
        assert_eq!(
            r.update(&touch(at(16), three(Vec2::new(5.0, 0.0)), 3, false), &cfg),
            Proposal::Fail
        );
        assert_eq!(r.state(), DragState::Failed);
    }

    #[test]
    fn two_finger_origin_grows_to_three_while_idle_then_begins() {
        // 1 -> 2 -> 3 fingers in one touch: origin becomes 3, arming starts normally.
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.update(
            &touch(at(0), fingers(&[0], Vec2::ZERO, true), 1, false),
            &cfg,
        );
        r.update(
            &touch(at(8), fingers(&[0, 1], Vec2::ZERO, true), 2, false),
            &cfg,
        );
        let p = r.update(&touch(at(16), three(Vec2::ZERO), 3, true), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn failed_touch_emits_no_events_and_cancel_is_empty() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Failed;
        assert_eq!(
            r.update(&touch(at(0), three(Vec2::ZERO), 3, false), &cfg),
            Proposal::Fail
        );
        assert!(r.cancel(at(1)).is_empty());
        assert_eq!(r.state(), DragState::Idle);
    }

    // --- Dragging ---

    #[test]
    fn drag_frame_emits_longest_settled_delta_as_change() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let p = r.update(&touch(at(32), three(Vec2::new(1.0, -2.0)), 3, false), &cfg);
        let e = events(&p);
        assert_eq!(e.len(), 1);
        assert_eq!(e[0].phase, Phase::Change);
        assert_eq!(e[0].t, at(32));
        assert_eq!(delta_of(&e[0]), Vec2::new(1.0, -2.0));
        assert!(matches!(p, Proposal::Continue(_)));
    }

    #[test]
    fn ids_changed_frame_while_dragging_emits_no_move() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let p = r.update(&touch(at(32), three(Vec2::new(4.0, 0.0)), 3, true), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn unsettled_contact_motion_does_not_move_while_dragging() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let mut c = three(Vec2::ZERO);
        c[2] = finger(2, Vec2::new(8.0, 0.0), false);
        let p = r.update(&touch(at(32), c, 3, false), &cfg);
        assert_eq!(
            p,
            Proposal::Continue(EventBuf::one(ThreeFingerDragRecognizer::event(
                at(32),
                Phase::Change,
                Vec2::ZERO
            )))
        );
    }

    #[test]
    fn max_jump_discards_large_delta_and_keeps_dragging() {
        let mut cfg = cfg();
        cfg.drag_max_jump_mm = 5.0;
        let mut r = dragging(&cfg);
        let p = r.update(&touch(at(32), three(Vec2::new(6.0, 0.0)), 3, false), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(r.state(), DragState::Dragging);
        // Normal frame after the jump moves again.
        let p = r.update(&touch(at(40), three(Vec2::new(1.0, 0.0)), 3, false), &cfg);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(1.0, 0.0));
    }

    #[test]
    fn max_jump_at_threshold_is_kept() {
        let mut cfg = cfg();
        cfg.drag_max_jump_mm = 5.0;
        let mut r = dragging(&cfg);
        let p = r.update(&touch(at(32), three(Vec2::new(5.0, 0.0)), 3, false), &cfg);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(5.0, 0.0));
    }

    #[test]
    fn zero_max_jump_disables_jump_filter() {
        let cfg = cfg();
        assert_eq!(cfg.drag_max_jump_mm, 0.0);
        let mut r = dragging(&cfg);
        let p = r.update(&touch(at(32), three(Vec2::new(25.0, 0.0)), 3, false), &cfg);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(25.0, 0.0));
    }

    #[test]
    fn infinite_delta_is_discarded_while_dragging() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let p = r.update(
            &touch(at(32), three(Vec2::new(f32::INFINITY, 0.0)), 3, false),
            &cfg,
        );
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn three_to_two_with_continue_keeps_dragging() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let two = vec![
            finger(0, Vec2::new(1.0, 0.0), true),
            finger(1, Vec2::new(1.0, 0.0), true),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        let p = r.update(&touch(at(32), two, 3, false), &cfg);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(1.0, 0.0));
        assert_eq!(r.state(), DragState::Dragging);
    }

    #[test]
    fn three_to_two_without_continue_enters_releasing() {
        let mut cfg = cfg();
        cfg.drag_continue_with_two = false;
        let mut r = dragging(&cfg);
        let two = vec![
            finger(0, Vec2::ZERO, true),
            finger(1, Vec2::ZERO, true),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        let p = r.update(&touch(at(1000), two, 3, false), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(
            r.state(),
            DragState::Releasing {
                deadline: at(1000 + 500)
            }
        );
        assert_eq!(r.next_deadline(), Some(at(1500)));
    }

    #[test]
    fn one_finger_left_enters_releasing_with_deadline_now_plus_delay() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        let p = r.update(&touch(at(1000), one, 3, false), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(r.state(), DragState::Releasing { deadline: at(1500) });
    }

    #[test]
    fn release_delay_zero_ends_on_the_frame_that_leaves_dragging() {
        let mut cfg = cfg();
        cfg.drag_release_delay = Micros::ZERO;
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        let p = r.update(&touch(at(1000), one, 3, false), &cfg);
        match p {
            Proposal::End(e) => {
                assert_eq!(e.len(), 1);
                assert_eq!(e[0].phase, Phase::End);
                assert_eq!(e[0].t, at(1000));
            }
            other => panic!("expected End, got {other:?}"),
        }
        assert_eq!(r.state(), DragState::Idle);
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn fourth_finger_while_dragging_enters_releasing_and_cannot_resume() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let four = fingers(&[0, 1, 2, 3], Vec2::new(1.0, 0.0), true);
        assert_eq!(
            r.update(&touch(at(32), four, 4, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        assert_eq!(r.state(), DragState::Releasing { deadline: at(532) });
        // Four lifted, three remain. Origin is still 4, so no resume.
        let three_left = three(Vec2::new(1.0, 0.0));
        assert_eq!(
            r.update(&touch(at(40), three_left, 4, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        assert!(matches!(r.state(), DragState::Releasing { .. }));
    }

    // --- Releasing: lift-and-replace grace ---

    #[test]
    fn lifting_one_by_one_with_continue_holds_until_last_lift_then_deadline_ends() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        // 3 -> 2: continue_with_two keeps dragging.
        let two = vec![
            finger(0, Vec2::ZERO, true),
            finger(1, Vec2::ZERO, true),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(100), two, 3, false), &cfg);
        assert_eq!(r.state(), DragState::Dragging);
        // 2 -> 1: releasing starts at 108 ms.
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(108), one, 3, false), &cfg);
        assert_eq!(r.state(), DragState::Releasing { deadline: at(608) });
        // 1 -> 0 (session max still 3 this frame): still waiting.
        let none = vec![
            lift(finger(0, Vec2::ZERO, true)),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        assert_eq!(
            r.update(&touch(at(116), none, 3, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        assert_eq!(r.tick(at(607), &cfg), Proposal::Idle);
        assert!(matches!(r.tick(at(608), &cfg), Proposal::End(_)));
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn retouch_three_within_grace_resumes_without_begin() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        // All lift: tracker resets the origin to 0.
        let none = vec![
            lift(finger(0, Vec2::ZERO, true)),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1100), none, 3, false), &cfg);
        assert!(matches!(r.state(), DragState::Releasing { .. }));
        assert_eq!(
            r.update(&touch(at(1110), vec![], 0, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        // Three fingers placed again: new ids, origin 3. Resume without a Begin.
        let p = r.update(&touch(at(1200), three(Vec2::ZERO), 3, true), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert_eq!(r.state(), DragState::Dragging);
        // Next motion frame moves the drag again.
        let p = r.update(&touch(at(1208), three(Vec2::new(2.0, 0.0)), 3, false), &cfg);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(2.0, 0.0));
        assert_eq!(r.next_deadline(), None);
    }

    #[test]
    fn retouch_two_fingers_within_grace_does_not_resume() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        let two = fingers(&[0, 1], Vec2::new(1.0, 0.0), true);
        assert_eq!(
            r.update(&touch(at(1100), two, 3, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        assert_eq!(r.state(), DragState::Releasing { deadline: at(1500) });
    }

    #[test]
    fn retouch_after_deadline_tick_ends_and_rearms_from_zero_travel() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one.clone(), 3, false), &cfg);
        let ended = r.tick(at(1500), &cfg);
        assert!(matches!(ended, Proposal::End(_)));
        assert_eq!(r.state(), DragState::Idle);
        // Remaining finger plus two new ones: origin still 3, arming starts from zero.
        let p = r.update(&touch(at(1600), three(Vec2::ZERO), 3, false), &cfg);
        assert_eq!(p, Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
    }

    #[test]
    fn deadline_passed_before_tick_ends_on_update_without_resuming() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        // Frame arrives after the deadline with three fingers. Drop wins; no resume.
        let p = r.update(&touch(at(1600), three(Vec2::new(3.0, 0.0)), 3, false), &cfg);
        match p {
            Proposal::End(e) => {
                assert_eq!(e[0].phase, Phase::End);
                assert_eq!(
                    e[0].t,
                    at(1500),
                    "stamped at the deadline, not the late frame"
                );
            }
            other => panic!("expected End, got {other:?}"),
        }
        assert_eq!(r.state(), DragState::Idle);
    }

    #[test]
    fn tick_before_deadline_is_idle_and_keeps_state() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Releasing { deadline: at(500) };
        assert_eq!(r.tick(at(499), &cfg), Proposal::Idle);
        assert_eq!(r.state(), DragState::Releasing { deadline: at(500) });
    }

    #[test]
    fn tick_when_not_releasing_is_idle() {
        let cfg = cfg();
        for state in [
            DragState::Idle,
            DragState::Dragging,
            DragState::Failed,
            DragState::Arming {
                travel_mm: 1.0,
                anchors: NO_ANCHORS,
                window_start: at(0),
            },
        ] {
            let mut r = ThreeFingerDragRecognizer::new();
            r.state = state;
            assert_eq!(r.tick(at(10_000), &cfg), Proposal::Idle, "{state:?}");
            assert_eq!(r.state(), state);
        }
    }

    #[test]
    fn equal_timestamp_frames_keep_deadline_and_do_not_panic() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one.clone(), 3, false), &cfg);
        // Same timestamp again: deadline is unchanged, nothing ends.
        assert_eq!(
            r.update(&touch(at(1000), one, 3, false), &cfg),
            Proposal::Continue(EventBuf::new())
        );
        assert_eq!(r.state(), DragState::Releasing { deadline: at(1500) });
    }

    #[test]
    fn backwards_timestamp_uses_latest_frame_time_for_deadline() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        // Clock steps back 200 ms while releasing: fingers return and the drag resumes.
        r.update(&touch(at(800), three(Vec2::ZERO), 3, true), &cfg);
        assert_eq!(r.state(), DragState::Dragging);
        // Lift again at an earlier time: deadline is relative to that frame.
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(700), one, 3, false), &cfg);
        assert_eq!(r.state(), DragState::Releasing { deadline: at(1200) });
    }

    #[test]
    fn deadline_arithmetic_saturates_instead_of_overflowing() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let t = Micros(u64::MAX - 5);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(t, one, 3, false), &cfg);
        assert_eq!(r.next_deadline(), Some(Micros(u64::MAX)));
    }

    // --- Config extremes ---

    #[test]
    fn max_release_delay_sets_full_two_second_deadline() {
        let mut cfg = cfg();
        cfg.drag_release_delay = Micros::from_ms(2000);
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        assert_eq!(r.next_deadline(), Some(at(3000)));
    }

    // --- Cancel and reset ---

    #[test]
    fn cancel_while_releasing_emits_cancel_once() {
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Releasing { deadline: at(500) };
        let ev = r.cancel(at(10));
        assert_eq!(ev.len(), 1);
        assert_eq!(ev[0].phase, Phase::Cancel);
        assert_eq!(r.state(), DragState::Idle);
        assert!(r.cancel(at(11)).is_empty());
    }

    #[test]
    fn cancel_while_arming_or_failed_emits_nothing() {
        for state in [
            DragState::Arming {
                travel_mm: 1.0,
                anchors: NO_ANCHORS,
                window_start: at(0),
            },
            DragState::Failed,
            DragState::Idle,
        ] {
            let mut r = ThreeFingerDragRecognizer::new();
            r.state = state;
            assert!(r.cancel(at(10)).is_empty(), "{state:?}");
            assert_eq!(r.state(), DragState::Idle);
        }
    }

    #[test]
    fn reset_from_every_state_returns_to_idle_without_events() {
        for state in [
            DragState::Arming {
                travel_mm: 1.0,
                anchors: NO_ANCHORS,
                window_start: at(0),
            },
            DragState::Dragging,
            DragState::Releasing { deadline: at(500) },
            DragState::Failed,
        ] {
            let mut r = ThreeFingerDragRecognizer::new();
            r.state = state;
            r.reset();
            assert_eq!(r.state(), DragState::Idle);
        }
    }

    #[test]
    fn accepts_up_to_three_fingers_while_idle_and_any_count_while_owning() {
        let mut r = ThreeFingerDragRecognizer::new();
        assert!(
            r.accepts_count(0) && r.accepts_count(1) && r.accepts_count(2) && r.accepts_count(3)
        );
        assert!(!r.accepts_count(4));
        // Owning the touch: the state machine decides 2-finger continuation and the 4th-finger
        // Releasing transition, so the arbiter must not cut the owner off.
        r.state = DragState::Dragging;
        assert!(r.accepts_count(4) && r.accepts_count(0));
        r.state = DragState::Releasing { deadline: at(500) };
        assert!(r.accepts_count(4));
        r.state = DragState::Failed;
        assert!(!r.accepts_count(4));
        assert_eq!(r.id(), RecognizerId::ThreeFingerDrag);
        assert_eq!(r.priority(), 75);
    }

    #[test]
    fn fourth_finger_while_dragging_is_routed_to_releasing_not_cancelled() {
        // Regression for the arbiter: accepts_count(4) must be true while dragging, otherwise the
        // owner is handed off and the button is released without the Releasing grace.
        let cfg = cfg();
        let mut r = dragging(&cfg);
        assert!(r.accepts_count(4));
        let four = fingers(&[0, 1, 2, 3], Vec2::ZERO, true);
        let p = r.update(&touch(at(40), four, 4, false), &cfg);
        assert_eq!(p, Proposal::Continue(EventBuf::new()));
        assert!(matches!(r.state(), DragState::Releasing { .. }));
    }

    #[test]
    fn one_frame_jump_while_arming_re_anchors_and_does_not_press() {
        // Review DRAG-01: start 2 mm, max jump 5 mm, one finger leaps 20 mm in one report.
        let mut cfg = cfg();
        cfg.drag_start_mm = 2.0;
        cfg.drag_max_jump_mm = 5.0;
        let mut r = ThreeFingerDragRecognizer::new();
        let p = r.update(&touch(at(100), three(Vec2::ZERO), 3, false), &cfg);
        assert_eq!(p, Proposal::Possible);
        let leap = Vec2::new(20.0, 0.0);
        let mut jumped = three(Vec2::ZERO);
        jumped[1] = finger_at(1, spot(1) + leap, leap, true);
        assert_eq!(
            r.update(&touch(at(108), jumped.clone(), 3, false), &cfg),
            Proposal::Possible
        );
        assert_eq!(travel_of(&r), Some(0.0), "the jump re-anchored");
        // Resting after the jump: still no drag.
        let mut rest = jumped;
        rest[1].prev_pos = rest[1].pos;
        assert_eq!(
            r.update(&touch(at(116), rest, 3, false), &cfg),
            Proposal::Possible
        );
        // Genuine sustained motion from there still arms.
        let mut began = false;
        for k in 1..=4u64 {
            let step = Vec2::new(1.0, 0.0);
            let off = step.scale(k as f32);
            let mut moving = three_at(off, step);
            moving[1] = finger_at(1, spot(1) + leap + off, step, true);
            if let Proposal::Begin(_) = r.update(&touch(at(116 + 8 * k), moving, 3, false), &cfg) {
                began = true;
                break;
            }
        }
        assert!(began, "real motion after a jump arms the drag");
    }

    #[test]
    fn release_tick_is_stamped_at_the_deadline() {
        let cfg = cfg();
        let mut r = dragging(&cfg);
        let one = vec![
            finger(0, Vec2::ZERO, true),
            lift(finger(1, Vec2::ZERO, true)),
            lift(finger(2, Vec2::ZERO, true)),
        ];
        r.update(&touch(at(1000), one, 3, false), &cfg);
        let deadline = r.next_deadline().unwrap();
        match r.tick(Micros(deadline.0 + 37_000), &cfg) {
            Proposal::End(e) => assert_eq!(e[0].t, deadline),
            other => panic!("expected End, got {other:?}"),
        }
    }
}
