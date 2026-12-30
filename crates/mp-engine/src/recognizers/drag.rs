//! Three-finger drag. State machine: GESTURE_ENGINE.md §4.1.
//! Background: references/threefingerdragonwindows.md §4, references/libinput-three-finger-drag.md.
//!
//! Decisions where the spec is open or ambiguous:
//! - "Gesture origin had 3 fingers" means `session_max_count == 3` while arming. If the origin is 3
//!   and the count later differs from 3, or the origin exceeds 3, the touch is `Failed` until all
//!   fingers lift.
//! - Once the drag has begun, the origin is the drag's own: `DragOrigin` records the thumbs touching
//!   at `Begin`, and `drag_count` ignores those thumbs for the rest of the touch. A resting thumb
//!   promoted after `Begin` (GESTURE_ENGINE.md §3) therefore does not end or degrade the drag. A
//!   contact that was not present at `Begin` counts like any finger (§4.1).
//! - Arming travel is the longest per-finger *net* displacement from the position each finger had
//!   when arming began (its anchor). Net displacement is frame-rate independent and bounded for
//!   zero-mean sensor noise, so resting jitter cannot start a drag. Anchors are reset when the
//!   finger ids change.
//! - Arming travel must reach `drag_start_mm` within a rolling `ARM_WINDOW`: it is measured from
//!   finger positions sampled every `ARM_SAMPLE_STEP` over the last window, so it does not depend
//!   on when arming began (review SEM-03). Resting fingers that creep over seconds never
//!   accumulate a start, while a deliberate start does, whenever it happens.
//! - Thumbs are not fingers. A resting thumb neither changes the origin nor blocks arming or
//!   dragging, and its motion never moves the cursor (`TouchState::fingers`).
//! - A 4th finger during `Dragging` (a drag count of 4, see above) enters `Releasing`, as any other
//!   peak≠3 case (spec §4.1), not an immediate end. `accepts_count` is true while the drag owns the
//!   touch, so the arbiter hands every count to this state machine. `Releasing` cannot resume because
//!   the peak stays above 3.
//! - `drag_release_delay == 0` ends the drag on the frame that leaves `Dragging`; no `Releasing` state.
//! - While `Dragging`, every settled frame emits a `Change`, including zero-delta frames. The mapper's
//!   `smoothing_frames` window counts frames (reference `CursorAveraging`), so suppressing still frames
//!   would hold pending motion until the next move. Frames dropped by the jump filter, id changes or
//!   non-finite deltas emit nothing. The frame a resting thumb is promoted is not an id change for the
//!   drag: it still emits its `Change`.
//! - Arming ignores discontinuities: a frame in which any finger moved more than `drag_max_jump_mm`
//!   (when non-zero) re-anchors with zero travel instead of counting toward `drag_start_mm`.
//! - A release ends stamped at its deadline, whether a tick or a later frame observes it.
//! - Deadlines are `TouchState::t` plus the delay, saturating. Timestamps are never subtracted, so
//!   equal or backwards times cannot underflow. Deadlines use the latest frame time.
//! - One finger keeps the drag only with `drag_continue_with_one` (ThreeFingerDragOnWindows
//!   issue #103). It then emits nothing unless `drag_one_finger_moves`: under the Windows pointer
//!   engine Windows already moves the pointer for one finger, with the button still held.
//!   Keeping the drag with one finger includes keeping it with two: 3 → 2 → 1 passes through two.
//! - Re-placing three fingers during `Releasing` resumes only with `count == 3`. Two fingers do
//!   not resume (libinput parity).
//! - One or two fingers that point or scroll during `Releasing` end the drag at once (libinput
//!   parity): Windows moves the pointer for them, and would drag the dropped item along.
//! - Three contacts are not a three-finger hand when two of them were already scrolling (the third
//!   is a palm), or when one is a hand resting still on the side edge of the pad.
//! - After a deadline end, a later three-finger touch re-arms from zero travel. It does not
//!   resume the old drag.
//!
//! Allocation: none. `Proposal` carries an inline `EventBuf`, so emitting an event does not
//! allocate.

use arrayvec::ArrayVec;
use mp_core::{Micros, Vec2, MAX_CONTACTS};

use super::thumb_pinch::hand_opposes;
use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{EventBuf, GestureEvent, GestureKind, Phase};
use crate::tracker::{promote_threshold_mm, ContactClass, TouchState};

/// How far back arming travel looks. Travel is the largest displacement of any finger from a
/// position it had at most this long ago. At the default 2 mm start, a start must average more
/// than 2 mm/s. Resting fingers that creep more slowly never gain 2 mm within one window, so they
/// never start a drag. Apple's and libinput's public docs give no timing, so this is MacPadify's
/// choice. It is listed for calibration on hardware in `references/macos-trackpad.md`.
const ARM_WINDOW: Micros = Micros::from_ms(1000);

/// Spacing of the position samples arming travel is measured from. The window is rolling at this
/// resolution: a displacement is seen whole whenever it happens within `ARM_WINDOW −
/// ARM_SAMPLE_STEP` (875 ms), and up to `ARM_WINDOW` depending on phase.
const ARM_SAMPLE_STEP: Micros = Micros::from_ms(125);

/// Samples that can fall inside one window, plus the newest. Inline, so arming never allocates.
const ARM_SAMPLES: usize = (ARM_WINDOW.0 / ARM_SAMPLE_STEP.0) as usize + 1;

/// Positions of the three arming fingers (in `ArmHistory::ids` order) at time `t`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmSample {
    t: Micros,
    pos: [Vec2; 3],
}

/// Rolling position history of the three arming fingers, oldest first.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArmHistory {
    ids: [u32; 3],
    samples: [ArmSample; ARM_SAMPLES],
    len: usize,
}

impl ArmHistory {
    /// A history holding only the current positions.
    fn start(s: &TouchState) -> Self {
        let mut ids = [0; 3];
        let mut pos = [Vec2::ZERO; 3];
        for (k, c) in s.fingers().take(3).enumerate() {
            ids[k] = c.id;
            pos[k] = c.pos;
        }
        let first = ArmSample { t: s.t, pos };
        ArmHistory {
            ids,
            samples: [first; ARM_SAMPLES],
            len: 1,
        }
    }

    /// Current positions of the arming fingers, `None` when one is no longer touching.
    fn positions(&self, s: &TouchState) -> Option<[Vec2; 3]> {
        let mut pos = [Vec2::ZERO; 3];
        for (k, id) in self.ids.iter().enumerate() {
            pos[k] = s.fingers().find(|c| c.id == *id)?.pos;
        }
        Some(pos)
    }

    /// Drops samples outside the window ending at `now`: older than `ARM_WINDOW`, or after `now`
    /// (a clock that stepped back). Times are compared, never subtracted.
    fn expire(&mut self, now: Micros) {
        let mut kept = 0;
        for k in 0..self.len {
            let a = self.samples[k];
            if a.t <= now && now.0 < a.t.0.saturating_add(ARM_WINDOW.0) {
                self.samples[kept] = a;
                kept += 1;
            }
        }
        self.len = kept;
    }

    /// Largest displacement of any finger from any sample in the window. Non-finite values are
    /// ignored, so a bad sample cannot start a drag.
    fn travel(&self, now: &[Vec2; 3]) -> f32 {
        let mut best = 0.0_f32;
        for a in &self.samples[..self.len] {
            for (n, p) in now.iter().zip(a.pos.iter()) {
                let d = (*n - *p).length();
                if d.is_finite() && d > best {
                    best = d;
                }
            }
        }
        best
    }

    /// Records `pos` at `t` once `ARM_SAMPLE_STEP` has passed since the newest sample (or when
    /// the history is empty). A full history drops its oldest sample.
    fn record(&mut self, t: Micros, pos: [Vec2; 3]) {
        if self.len > 0 {
            let newest = self.samples[self.len - 1].t;
            if t.0 < newest.0.saturating_add(ARM_SAMPLE_STEP.0) {
                return;
            }
        }
        if self.len == ARM_SAMPLES {
            self.samples.copy_within(1.., 0);
            self.len -= 1;
        }
        self.samples[self.len] = ArmSample { t, pos };
        self.len += 1;
    }
}

/// During `Releasing`, a settled finger that moves this far is pointing or scrolling, mm.
const RELEASE_POINT_MM: f32 = 1.5;
/// Fingers left over from the drag must also outlast this before their motion counts: fingers
/// rarely leave together, and the last one often slides as it lifts.
const RELEASE_STRAGGLE: Micros = Micros::from_ms(100);
/// Two fingers that both moved this far before a third contact landed were scrolling, mm.
const SCROLL_MM: f32 = 3.0;
/// A contact that landed this close to the left or right edge may be the hand holding the
/// laptop, mm. It is a dragging finger only once it moves.
const SIDE_GRIP_MM: f32 = 5.0;

#[derive(Debug, Clone, Copy, PartialEq)]
// `Arming` holds the fixed arming ring inline; boxing it would allocate on every new touch, and
// the engine hot path is allocation-free (ARCHITECTURE.md §11).
#[allow(clippy::large_enum_variant)]
/// State of the three-finger drag (GESTURE_ENGINE.md §4.1).
pub enum DragState {
    /// Not tracking a three-finger touch.
    Idle,
    /// Three settled fingers down. `travel_mm` is the largest displacement of any finger over the
    /// rolling window (`ArmHistory`); the drag begins once it reaches `drag_start_mm`.
    Arming {
        /// Largest finger displacement over the window, mm.
        travel_mm: f32,
        /// Recent finger positions.
        history: ArmHistory,
    },
    /// Button is down.
    Dragging,
    /// Fingers dropped below the drag set; button stays down until `deadline`.
    Releasing {
        /// When the button is released unless enough fingers return.
        deadline: Micros,
    },
    /// Touch rejected (origin not three, or three lost before drag start). Ignored until all lift.
    Failed,
}

/// What the drag started from, recorded at `Begin` (GESTURE_ENGINE.md §3, §4.1).
#[derive(Debug, Default)]
struct DragOrigin {
    /// Thumbs touching at `Begin`. A resting thumb is not one of the three fingers the drag began
    /// with, so it does not count toward the drag even if the tracker promotes it later (§3). A
    /// contact that was not present at `Begin` always counts. Identity is per contact lifetime, not
    /// per id: HID contact ids are reused, so an entry is dropped as soon as its thumb lifts (see
    /// `ThreeFingerDragRecognizer::track`), and a later contact with the same id counts.
    thumbs: ArrayVec<u32, MAX_CONTACTS>,
    /// Largest drag finger count (`drag_count`) since the touch began. Starts at 3, the origin.
    peak: u8,
}

impl DragOrigin {
    /// The origin of a drag that begins with three settled fingers (`s.count` is 3 there).
    fn at_begin(s: &TouchState) -> Self {
        let mut thumbs = ArrayVec::new();
        thumbs.extend(
            s.touching()
                .filter(|c| c.class == ContactClass::Thumb)
                .map(|c| c.id)
                .take(MAX_CONTACTS),
        );
        DragOrigin {
            thumbs,
            peak: s.count,
        }
    }
}

/// Three-finger drag: presses the drag button and moves the pointer with the fingers.
pub struct ThreeFingerDragRecognizer {
    state: DragState,
    origin: DragOrigin,
    /// When `Releasing` began.
    released_at: Micros,
    /// Fingers still down when `Releasing` began, and where they were.
    left_over: ArrayVec<(u32, Vec2), MAX_CONTACTS>,
    /// Two fingers alone on the pad, and where they were when they became two.
    pair: Option<[(u32, Vec2); 2]>,
    /// This touch scrolled with two fingers, so it does not become a drag.
    scrolled: bool,
}

impl ThreeFingerDragRecognizer {
    /// An idle recognizer.
    pub fn new() -> Self {
        ThreeFingerDragRecognizer {
            state: DragState::Idle,
            origin: DragOrigin::default(),
            released_at: Micros::ZERO,
            left_over: ArrayVec::new(),
            pair: None,
            scrolled: false,
        }
    }

    /// Current state, for tests and diagnostics.
    pub fn state(&self) -> DragState {
        self.state
    }

    /// Fingers the drag counts: touching fingers, except thumbs that rested at `Begin`.
    fn drag_count(&self, s: &TouchState) -> u8 {
        let n = s
            .fingers()
            .filter(|c| !self.origin.thumbs.contains(&c.id))
            .count();
        u8::try_from(n).unwrap_or(u8::MAX)
    }

    /// Counts this frame toward the origin's peak and returns the drag count. A new touch
    /// (`TouchState::new_touch`) starts a new origin, as the tracker's session does. A recorded
    /// thumb that is no longer touching is forgotten first, so its id can come back as a finger.
    fn track(&mut self, s: &TouchState) -> u8 {
        if s.new_touch {
            self.origin = DragOrigin::default();
        }
        self.origin
            .thumbs
            .retain(|id| s.touching().any(|c| c.id == *id));
        let n = self.drag_count(s);
        self.origin.peak = self.origin.peak.max(n);
        n
    }

    fn event(t: Micros, phase: Phase, delta: Vec2) -> GestureEvent {
        GestureEvent {
            t,
            phase,
            kind: GestureKind::Drag { delta },
        }
    }

    /// Dragging ends or pauses: drop now if the delay is zero, else enter `Releasing`.
    fn begin_release(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let now = s.t;
        self.released_at = now;
        self.left_over.clear();
        self.left_over
            .extend(s.fingers().map(|c| (c.id, c.pos)).take(MAX_CONTACTS));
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
        // A promotion sets `ids_changed`, but the promoted thumb moves with the hand, so its delta
        // is real motion and the frame still emits its `Change`. Other changes of the finger set
        // are skipped as before.
        if s.ids_changed && !s.thumb_promoted {
            return Proposal::Continue(EventBuf::new());
        }
        let d = s.longest_settled_delta();
        let jump = cfg.drag_max_jump_mm > 0.0 && d.length() > cfg.drag_max_jump_mm;
        if jump || !d.x.is_finite() || !d.y.is_finite() {
            return Proposal::Continue(EventBuf::new());
        }
        Proposal::Continue(EventBuf::one(Self::event(s.t, Phase::Change, d)))
    }

    /// One or two fingers are pointing or scrolling while the button is still held.
    fn pointing(&mut self, s: &TouchState) -> bool {
        if s.new_touch {
            self.left_over.clear();
        }
        self.left_over
            .retain(|(id, _)| s.fingers().any(|c| c.id == *id));
        let straggling = s.t.0 < self.released_at.0.saturating_add(RELEASE_STRAGGLE.0);
        (1..=2).contains(&s.count)
            && s.fingers().filter(|c| c.settled).any(|c| {
                let from = match self.left_over.iter().find(|(id, _)| *id == c.id) {
                    Some(_) if straggling => return false,
                    Some((_, pos)) => *pos,
                    None => c.start_pos,
                };
                (c.pos - from).length() >= RELEASE_POINT_MM
            })
    }

    /// Notes whether two fingers alone on the pad have scrolled.
    fn watch_scroll(&mut self, s: &TouchState) {
        if s.new_touch {
            self.pair = None;
            self.scrolled = false;
        }
        if s.count != 2 {
            self.pair = None;
            return;
        }
        let mut now = [(0, Vec2::ZERO); 2];
        for (slot, c) in now.iter_mut().zip(s.fingers()) {
            *slot = (c.id, c.pos);
        }
        match self.pair {
            Some(from) if from[0].0 == now[0].0 && from[1].0 == now[1].0 => {
                let (a, b) = (now[0].1 - from[0].1, now[1].1 - from[1].1);
                self.scrolled |= a.length() >= SCROLL_MM
                    && b.length() >= SCROLL_MM
                    && a.x * b.x + a.y * b.y > 0.0;
            }
            _ => self.pair = Some(now),
        }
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
        self.watch_scroll(s);
        if self.scrolled && s.count == 3 {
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
        // Keep the history while the same ids stay down. A reassigned id or a jump starts a new
        // history at the current positions with zero travel, so neither can show up as motion.
        let continued = match self.state {
            DragState::Arming { history, .. } if !s.ids_changed && !jumped => {
                history.positions(s).map(|pos| (history, pos))
            }
            _ => None,
        };
        let (history, travel) = match continued {
            Some((mut history, pos)) => {
                history.expire(s.t);
                let travel = history.travel(&pos);
                history.record(s.t, pos);
                (history, travel)
            }
            None => (ArmHistory::start(s), 0.0),
        };
        // A pending resting thumb (review SEM-01) may still turn out to be a fourth finger. The
        // tracker promotes it once it has moved past the promotion threshold along with the
        // fingers. So while one is pending, a drag begins only on evidence that the three-finger
        // hand moved without it: every finger has moved at least that threshold along the
        // fingers' mean direction, and the thumb has followed less than half of the mean motion.
        // One finger leading alone is not that evidence, and a thumb trailing the hand by a
        // little is still moving with it: the drag waits until the tracker promotes it or the
        // fingers outrun it.
        let hand_moved = !s.thumb_pending || {
            let joint = joint_motion(s);
            let len = joint.length();
            len > 0.0
                && least_finger_motion(s, joint, len) >= promote_threshold_mm(cfg)
                && thumb_follow(s, joint, len) < 0.5 * len
        };
        // A closing or opening hand is the thumb pinch, once the thumb has shown it.
        let pinching = cfg.thumb_pinch && hand_opposes(s);
        if travel >= cfg.drag_start_mm && hand_moved && !pinching && !side_grip(s, cfg) {
            self.state = DragState::Dragging;
            self.origin = DragOrigin::at_begin(s);
            return Proposal::Begin(EventBuf::one(Self::event(s.t, Phase::Begin, Vec2::ZERO)));
        }
        self.state = DragState::Arming {
            travel_mm: travel,
            history,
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
        if self.track(s) == 3 && self.origin.peak == 3 {
            return self.drag_step(s, cfg);
        }
        if self.pointing(s) {
            self.state = DragState::Idle;
            return Proposal::End(EventBuf::one(Self::event(s.t, Phase::End, Vec2::ZERO)));
        }
        Proposal::Continue(EventBuf::new())
    }
}

/// A contact by the left or right edge has not moved since it landed: a hand holding the laptop,
/// not a dragging finger.
fn side_grip(s: &TouchState, cfg: &EngineConfig) -> bool {
    s.fingers().any(|c| {
        let x = c.start_pos.x;
        (x <= SIDE_GRIP_MM || x >= cfg.pad_size_mm.x - SIDE_GRIP_MM)
            && (c.pos - c.start_pos).length() < promote_threshold_mm(cfg)
    })
}

/// Mean displacement of the fingers since they landed, or zero if it is not finite.
fn joint_motion(s: &TouchState) -> Vec2 {
    let mut sum = Vec2::ZERO;
    let mut n = 0.0_f32;
    for c in s.fingers() {
        sum += c.pos - c.start_pos;
        n += 1.0;
    }
    if n == 0.0 {
        return Vec2::ZERO;
    }
    let mean = sum.scale(1.0 / n);
    if mean.x.is_finite() && mean.y.is_finite() {
        mean
    } else {
        Vec2::ZERO
    }
}

/// How far the fingers have moved along `joint` (of length `len`), the least of any finger.
/// Not finite counts as not moved, so the drag keeps waiting.
fn least_finger_motion(s: &TouchState, joint: Vec2, len: f32) -> f32 {
    let mut least = f32::INFINITY;
    for c in s.fingers() {
        let d = c.pos - c.start_pos;
        let along = (d.x * joint.x + d.y * joint.y) / len;
        least = if along.is_finite() {
            least.min(along)
        } else {
            f32::NEG_INFINITY
        };
    }
    if least.is_finite() {
        least
    } else {
        0.0
    }
}

/// How far the thumbs have moved along `joint` (of length `len`), the most of any thumb.
/// Not finite counts as following all the way, so the drag keeps waiting.
fn thumb_follow(s: &TouchState, joint: Vec2, len: f32) -> f32 {
    if len <= 0.0 {
        return 0.0;
    }
    let mut most = 0.0_f32;
    for c in s.touching().filter(|c| c.class == ContactClass::Thumb) {
        let d = c.pos - c.start_pos;
        let along = (d.x * joint.x + d.y * joint.y) / len;
        most = if along.is_finite() {
            most.max(along)
        } else {
            f32::INFINITY
        };
    }
    most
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

    /// Transitions (`s.count` = touching fingers, `s.session_max_count` = origin while arming;
    /// once dragging, `drag_count` and the peak of the drag's origin, see `DragOrigin`):
    /// - `Idle`/`Arming`/`Failed`: 0 fingers → `Idle`. Origin >3, or origin 3 with count ≠ 3 → `Failed`
    ///   (until all lift). Count ≠ 3, or any finger unsettled → `Idle`, `Possible`.
    ///   Three settled fingers: `Arming` tracks the longest net displacement from the anchors taken
    ///   when the window opened. At `drag_start_mm`, before the window ends → `Dragging`, `Begin` (zero
    ///   delta, no move during arming). An expired window re-anchors and reopens (`ARM_WINDOW`).
    /// - `Dragging`: origin peak 3 and drag count 3, count 2 with `drag_continue_with_two` or
    ///   `drag_continue_with_one`, or count 1 with `drag_continue_with_one` → `Continue`
    ///   with `Change` carrying the longest settled delta. Skipped (empty `Continue`) when ids changed
    ///   (a promotion excepted), when the delta exceeds `drag_max_jump_mm` (if non-zero), or when it is not finite.
    ///   Otherwise → `begin_release` (`Releasing` with deadline `t + release_delay`, or `End` if the delay is 0).
    /// - `Releasing`: `t >= deadline` → `End`. Origin peak 3 and drag count 3 → `Dragging` (no `Begin`).
    ///   One or two fingers pointing or scrolling → `End`. Otherwise `Continue` (empty).
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        match self.state {
            DragState::Releasing { deadline } => self.releasing_step(s, cfg, deadline),
            DragState::Dragging => {
                let n = self.track(s);
                let keeps = self.origin.peak == 3
                    && (n == 3
                        || (n == 2 && (cfg.drag_continue_with_two || cfg.drag_continue_with_one))
                        || (n == 1 && cfg.drag_continue_with_one));
                if n == 1 && keeps && !cfg.drag_one_finger_moves {
                    // Windows moves the pointer for one finger; the button just stays held.
                    self.state = DragState::Dragging;
                    Proposal::Continue(EventBuf::new())
                } else if keeps {
                    self.drag_step(s, cfg)
                } else {
                    self.begin_release(s, cfg)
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
        *self = Self::new();
    }

    fn in_release_delay(&self) -> bool {
        matches!(self.state, DragState::Releasing { .. })
    }

    fn end_release_delay(&mut self, now: Micros) -> EventBuf {
        if !self.in_release_delay() {
            return EventBuf::new();
        }
        self.state = DragState::Idle;
        EventBuf::one(Self::event(now, Phase::End, Vec2::ZERO))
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
    use crate::tracker::{ContactTracker, TrackedContact};
    use crate::Engine;
    use mp_core::{Contact, ContactPhase, DeviceId, Frame};

    /// Defaults with one-finger continuation off: most tests below follow a drag into `Releasing`.
    fn cfg() -> EngineConfig {
        let mut s = mp_config::Settings::default();
        s.dragging.continue_with_one_finger = false;
        EngineConfig::compile(&s, &mp_core::DeviceInfo::mock())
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
            pressure: None,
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

    /// An `Arming` state with `travel_mm` and an empty history, for hand-built states.
    fn arming(travel_mm: f32) -> DragState {
        let first = ArmSample {
            t: at(0),
            pos: [Vec2::ZERO; 3],
        };
        DragState::Arming {
            travel_mm,
            history: ArmHistory {
                ids: [0, 1, 2],
                samples: [first; ARM_SAMPLES],
                len: 1,
            },
        }
    }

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
        // 1.5 mm out and 1.5 mm back, repeatedly. Path length grows without bound, but no finger
        // is ever more than 1.5 mm from where it was within the window.
        let zigzag = |i: u64| match i % 6 {
            0..=2 => Vec2::new(0.5, 0.0),
            _ => Vec2::new(-0.5, 0.0),
        };
        let proposals = walk(&mut r, &cfg, zigzag, 60);
        assert!(proposals.iter().all(|p| *p == Proposal::Possible));
        assert!(travel_of(&r).unwrap() <= 1.5 + 1e-4);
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
            start_pos: thumb_pos,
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
    fn travel_older_than_the_window_no_longer_counts() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        assert_eq!(still_at(&mut r, &cfg, 0, 0.0), Proposal::Possible);
        assert_eq!(still_at(&mut r, &cfg, 500, 1.5), Proposal::Possible);
        assert_eq!(travel_of(&r), Some(1.5));
        // At 1000 ms the 0 ms sample is a full window old: the 1.5 mm from it no longer counts.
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
    fn two_mm_from_a_sample_exactly_one_window_old_does_not_begin() {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        assert_eq!(still_at(&mut r, &cfg, 0, 0.0), Proposal::Possible);
        // 2 mm measured from a sample exactly ARM_WINDOW old: outside the window.
        assert_eq!(still_at(&mut r, &cfg, 1000, 2.0), Proposal::Possible);
        assert_eq!(travel_of(&r), Some(0.0));
        assert!(
            matches!(still_at(&mut r, &cfg, 1200, 4.0), Proposal::Begin(_)),
            "2 mm inside the new window begins"
        );
    }

    #[test]
    fn backward_clock_step_does_not_stretch_the_window() {
        // Samples after `now` (a clock that stepped back) are dropped, not compared.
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

    /// Lifting to one finger: off by default (release), on with `continue_with_one`. Under the
    /// Windows pointer engine the drag then only holds the button (Windows moves the pointer).
    #[test]
    fn three_to_one_keeps_dragging_only_when_asked() {
        let one = || {
            vec![
                finger(0, Vec2::new(1.0, 0.0), true),
                lift(finger(1, Vec2::ZERO, true)),
                lift(finger(2, Vec2::ZERO, true)),
            ]
        };
        let base = cfg();
        let mut r = dragging(&base);
        r.update(&touch(at(32), one(), 3, false), &base);
        assert!(
            matches!(r.state(), DragState::Releasing { .. }),
            "off by default"
        );

        let mut held = cfg();
        held.drag_continue_with_one = true;
        held.drag_one_finger_moves = false;
        let mut r = dragging(&held);
        let p = r.update(&touch(at(32), one(), 3, false), &held);
        assert!(events(&p).is_empty(), "Windows moves the pointer");
        assert_eq!(r.state(), DragState::Dragging);

        let mut moves = held;
        moves.drag_one_finger_moves = true;
        let mut r = dragging(&moves);
        let p = r.update(&touch(at(32), one(), 3, false), &moves);
        assert_eq!(delta_of(&events(&p)[0]), Vec2::new(1.0, 0.0));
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

    /// One slide at a steady speed, starting `start_ms` after arming began: 0.5 mm every 125 ms
    /// (4 mm/s) for 2 mm. Returns the time of the Begin.
    fn slide_from(start_ms: u64) -> Option<u64> {
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let mut t = 0;
        while t < start_ms {
            still_at(&mut r, &cfg, t, 0.0);
            t += 8;
        }
        for k in 0..=80u64 {
            let ms = start_ms + k * 8;
            let x = (0.5 * (k * 8) as f32 / 125.0).min(2.0);
            if matches!(still_at(&mut r, &cfg, ms, x), Proposal::Begin(_)) {
                return Some(ms - start_ms);
            }
        }
        None
    }

    #[test]
    fn a_slide_arms_the_same_whenever_it_starts() {
        // Review SEM-03: with a tumbling window, a slide starting just before a window boundary
        // lost the travel made before it. A rolling window arms at the same point of the slide
        // whatever its phase against arming start.
        let base = slide_from(0).expect("a 4 mm/s slide arms");
        for start in [300, 760, 880, 990, 1000, 1010, 1500, 2990, 5000] {
            assert_eq!(
                slide_from(start),
                Some(base),
                "slide starting at {start} ms"
            );
        }
    }

    #[test]
    fn two_mm_spanning_a_former_window_boundary_begins() {
        // 1.2 mm in the 300 ms before 1000 ms (where a window opened at 0 ms used to close), then
        // 0.8 mm in the 300 ms after: 2 mm in 600 ms.
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let mut began = false;
        for ms in (0..=1400u64).step_by(8) {
            let x = if ms < 700 {
                0.0
            } else if ms < 1000 {
                1.2 * (ms - 700) as f32 / 300.0
            } else {
                (1.2 + 0.8 * (ms - 1000) as f32 / 300.0).min(2.0)
            };
            if matches!(still_at(&mut r, &cfg, ms, x), Proposal::Begin(_)) {
                began = true;
                break;
            }
        }
        assert!(began, "2 mm in 600 ms arms across the old boundary");
    }

    /// Frames at 8 ms where finger `k` sits at `spot + offsets[k]`, with a pending resting thumb.
    fn with_pending_thumb(ms: u64, offsets: [Vec2; 3]) -> TouchState {
        let fingers = (0..3u32)
            .map(|k| finger_at(k, spot(k) + offsets[k as usize], Vec2::ZERO, true))
            .collect();
        let mut s = touch(at(ms), fingers, 3, false);
        s.thumb_pending = true;
        s
    }

    #[test]
    fn one_finger_alone_does_not_begin_while_a_thumb_is_pending() {
        // Review SEM-01: one upper finger moves 2.1 mm, the other two stay. With a resting thumb
        // still pending, that is not evidence of a three-finger hand moving: no Begin.
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let still = [Vec2::ZERO; 3];
        r.update(&with_pending_thumb(0, still), &cfg);
        for k in 1..=20u64 {
            let x = (0.15 * k as f32).min(2.1);
            let p = r.update(
                &with_pending_thumb(k * 8, [Vec2::new(x, 0.0), Vec2::ZERO, Vec2::ZERO]),
                &cfg,
            );
            assert_eq!(p, Proposal::Possible, "frame {k}");
        }
        // Without a pending thumb the same motion is a drag.
        let mut r = ThreeFingerDragRecognizer::new();
        let mut began = false;
        for k in 0..=20u64 {
            let x = (0.15 * k as f32).min(2.1);
            let mut s = with_pending_thumb(k * 8, [Vec2::new(x, 0.0), Vec2::ZERO, Vec2::ZERO]);
            s.thumb_pending = false;
            began |= matches!(r.update(&s, &cfg), Proposal::Begin(_));
        }
        assert!(began);
    }

    #[test]
    fn joint_motion_begins_while_a_thumb_stays_pending() {
        // All three fingers move together and the thumb is still pending (it did not move with
        // them, or the tracker would have promoted it): a three-finger drag with a resting thumb.
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let mut began = None;
        for k in 0..=20u64 {
            let d = Vec2::new((0.15 * k as f32).min(2.1), 0.0);
            if matches!(
                r.update(&with_pending_thumb(k * 8, [d; 3]), &cfg),
                Proposal::Begin(_)
            ) {
                began = Some(k);
                break;
            }
        }
        assert_eq!(began, Some(14), "at 2.1 mm, the first frame past 2 mm");
    }

    /// `with_pending_thumb` plus the thumb itself, moved by `thumb` since it landed.
    fn with_trailing_thumb(ms: u64, offsets: [Vec2; 3], thumb: Vec2) -> TouchState {
        let mut s = with_pending_thumb(ms, offsets);
        let start = Vec2::new(40.0, 60.0);
        let mut c = finger_at(9, start + thumb, Vec2::ZERO, true);
        c.start_pos = start;
        c.class = ContactClass::Thumb;
        s.contacts.push(c);
        s
    }

    #[test]
    fn thumb_trailing_the_hand_holds_off_the_drag_until_it_stays_behind() {
        // Review SEM-01: one finger leads by 0.7 mm of mean motion, the thumb follows the hand a
        // little behind. While the thumb has followed half the joint motion or more, it may still
        // be promoted to a fourth finger, so no Begin; once it stops, the drag begins.
        let cfg = cfg();
        let mut r = ThreeFingerDragRecognizer::new();
        let lead = Vec2::new(2.1, 0.0);
        for k in 0..=20u64 {
            let d = Vec2::new(0.1 * k as f32, 0.0);
            let p = r.update(
                &with_trailing_thumb(k * 8, [lead + d, d, d], d.scale(0.9)),
                &cfg,
            );
            assert_eq!(p, Proposal::Possible, "frame {k}");
        }
        // The thumb stays at 1.72 mm while the fingers go on: it is resting after all.
        let mut began = None;
        for k in 21..=60u64 {
            let d = Vec2::new(0.1 * k as f32, 0.0);
            let p = r.update(
                &with_trailing_thumb(k * 8, [lead + d, d, d], Vec2::new(1.72, 0.0)),
                &cfg,
            );
            if matches!(p, Proposal::Begin(_)) {
                began = Some(k);
                break;
            }
        }
        // Mean joint motion is 0.7 + 0.1k; it must exceed 3.44 mm (twice 1.72): k = 28.
        assert_eq!(began, Some(28));
    }

    #[test]
    fn tick_when_not_releasing_is_idle() {
        let cfg = cfg();
        for state in [
            DragState::Idle,
            DragState::Dragging,
            DragState::Failed,
            arming(1.0),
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
        for state in [arming(1.0), DragState::Failed, DragState::Idle] {
            let mut r = ThreeFingerDragRecognizer::new();
            r.state = state;
            assert!(r.cancel(at(10)).is_empty(), "{state:?}");
            assert_eq!(r.state(), DragState::Idle);
        }
    }

    #[test]
    fn reset_from_every_state_returns_to_idle_without_events() {
        for state in [
            arming(1.0),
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

    // --- Whole engine: a resting thumb promoted after Begin (GESTURE_ENGINE.md §3, §4.1) ---

    /// Frames are 8 ms apart; the hand lifts at this time.
    const FRAME_MS: u64 = 8;
    const HAND_LIFT_MS: u64 = 488;

    /// One report at `ms` with the listed contacts.
    fn report(ms: u64, contacts: &[(u32, Vec2, ContactPhase)]) -> Frame {
        Frame {
            device: DeviceId(1),
            t: at(ms),
            contacts: contacts
                .iter()
                .map(|&(id, pos, phase)| Contact {
                    id,
                    pos,
                    phase,
                    confidence: true,
                    size: None,
                    pressure: None,
                })
                .collect(),
            button: false,
        }
    }

    /// Three fingers land at (20,30), (35,30), (50,30) and a thumb (id 3) at (40,60), in one
    /// report. The fingers move 0.4 mm per frame along x. The thumb moves with them from
    /// `thumb_from_ms` on, or stays put for `None`. `extra` lands a fourth finger (id 4) still at
    /// `pos` at `ms`. Every contact lifts at `HAND_LIFT_MS`.
    fn resting_thumb_hand(thumb_from_ms: Option<u64>, extra: Option<(u64, Vec2)>) -> Vec<Frame> {
        let mut frames = vec![report(
            0,
            &[
                (0, Vec2::new(20.0, 30.0), ContactPhase::Down),
                (1, Vec2::new(35.0, 30.0), ContactPhase::Down),
                (2, Vec2::new(50.0, 30.0), ContactPhase::Down),
                (3, Vec2::new(40.0, 60.0), ContactPhase::Down),
            ],
        )];
        for ms in (FRAME_MS..=HAND_LIFT_MS).step_by(FRAME_MS as usize) {
            let fingers = 0.4 * (ms / FRAME_MS) as f32;
            let thumb = match thumb_from_ms {
                Some(from) if ms >= from => 0.4 * ((ms - from) / FRAME_MS + 1) as f32,
                _ => 0.0,
            };
            let phase = if ms == HAND_LIFT_MS {
                ContactPhase::Up
            } else {
                ContactPhase::Move
            };
            let mut contacts = vec![
                (0, Vec2::new(20.0 + fingers, 30.0), phase),
                (1, Vec2::new(35.0 + fingers, 30.0), phase),
                (2, Vec2::new(50.0 + fingers, 30.0), phase),
                (3, Vec2::new(40.0 + thumb, 60.0), phase),
            ];
            if let Some((at_ms, pos)) = extra {
                if ms == at_ms {
                    contacts.push((4, pos, ContactPhase::Down));
                } else if ms > at_ms {
                    contacts.push((4, pos, phase));
                }
            }
            frames.push(report(ms, &contacts));
        }
        frames
    }

    /// Runs frames through a whole `Engine` (tracker, recognizers, arbiter), delivers every
    /// deadline it asks for, and returns the events.
    fn run_engine(frames: &[Frame]) -> Vec<GestureEvent> {
        let mut engine = Engine::new(cfg());
        let mut out = Vec::new();
        for f in frames {
            engine.on_frame(f, &mut out);
        }
        while let Some(d) = engine.next_deadline() {
            engine.on_tick(d, &mut out);
        }
        out
    }

    /// Did the tracker promote a resting thumb on any of these frames?
    fn promotes_a_thumb(frames: &[Frame]) -> bool {
        let cfg = cfg();
        let mut tracker = ContactTracker::new();
        frames
            .iter()
            .any(|f| tracker.update(f, &cfg).thumb_promoted)
    }

    /// The drag is one `Begin`, then a `Change` on every frame before `stop_ms` (the lift, or the
    /// frame a fourth finger lands), then one `End` at the release deadline. Returns the Begin
    /// time in ms.
    fn assert_one_continuous_drag(events: &[GestureEvent], stop_ms: u64) -> u64 {
        let begin = events[0].t.0 / 1000;
        assert_eq!(events[0].t, at(begin), "Begin is on a frame");
        let changes = (stop_ms - begin) / FRAME_MS - 1;
        let mut want = vec![Phase::Begin];
        want.extend(std::iter::repeat_n(Phase::Change, changes as usize));
        want.push(Phase::End);
        let phases: Vec<Phase> = events.iter().map(|e| e.phase).collect();
        assert_eq!(
            phases, want,
            "drag from {begin} ms, stopping at {stop_ms} ms"
        );
        assert_eq!(
            events.last().unwrap().t,
            Micros(at(stop_ms).0 + cfg().drag_release_delay.0),
            "End stamped at the release deadline"
        );
        begin
    }

    #[test]
    fn resting_thumb_promoted_after_begin_keeps_the_drag_to_lift() {
        // Fingers and a thumb land together. The fingers begin the drag while the thumb rests. The
        // thumb then moves with the hand and is promoted. The drag must go on: a Change on every
        // frame, one End at the deadline after the lift.
        let frames = resting_thumb_hand(Some(160), None);
        assert!(promotes_a_thumb(&frames), "the scenario promotes the thumb");
        let events = run_engine(&frames);
        let begin = assert_one_continuous_drag(&events, HAND_LIFT_MS);
        assert!(
            begin < 160,
            "Begin comes while the thumb still rests: {begin} ms"
        );
    }

    #[test]
    fn still_resting_thumb_gives_the_same_continuous_drag() {
        let events = run_engine(&resting_thumb_hand(None, None));
        assert_one_continuous_drag(&events, HAND_LIFT_MS);
    }

    #[test]
    fn fourth_finger_landing_mid_drag_still_releases_after_a_thumb_promotion() {
        // The thumb is promoted (it moved with the hand), then a real fourth finger lands at
        // 240 ms. It is not one of the fingers the drag began with, so the drag enters Releasing
        // there: no Change after the landing, and the End at the deadline.
        let frames = resting_thumb_hand(Some(160), Some((240, Vec2::new(80.0, 20.0))));
        assert!(promotes_a_thumb(&frames));
        let events = run_engine(&frames);
        assert_one_continuous_drag(&events, 240);
    }

    #[test]
    fn thumb_promoted_before_begin_still_keeps_the_touch_from_dragging() {
        // The thumb moves with the fingers from the first frame, so it is promoted before the
        // drag could begin. Four fingers is not a three-finger drag (origin 4), as before.
        let frames = resting_thumb_hand(Some(0), None);
        assert!(promotes_a_thumb(&frames));
        let events = run_engine(&frames);
        assert!(
            events
                .iter()
                .all(|e| !matches!(e.kind, GestureKind::Drag { .. })),
            "no drag events: {:?}",
            events.iter().map(|e| e.phase).collect::<Vec<_>>()
        );
    }

    #[test]
    fn thumb_lifts_and_its_id_is_reused_by_a_fourth_finger() {
        // The resting thumb (id 3) lifts at 296 ms. At 400 ms a real fourth finger lands with the
        // same id: HID contact ids are reused, so the drag must not treat it as the old thumb.
        let mut frames = vec![report(
            0,
            &[
                (0, Vec2::new(20.0, 30.0), ContactPhase::Down),
                (1, Vec2::new(35.0, 30.0), ContactPhase::Down),
                (2, Vec2::new(50.0, 30.0), ContactPhase::Down),
                (3, Vec2::new(40.0, 60.0), ContactPhase::Down),
            ],
        )];
        for ms in (FRAME_MS..=HAND_LIFT_MS).step_by(FRAME_MS as usize) {
            let fingers = 0.4 * (ms / FRAME_MS) as f32;
            let phase = if ms == HAND_LIFT_MS {
                ContactPhase::Up
            } else {
                ContactPhase::Move
            };
            let mut contacts = vec![
                (0, Vec2::new(20.0 + fingers, 30.0), phase),
                (1, Vec2::new(35.0 + fingers, 30.0), phase),
                (2, Vec2::new(50.0 + fingers, 30.0), phase),
            ];
            if ms < 296 {
                contacts.push((3, Vec2::new(40.0, 60.0), ContactPhase::Move));
            } else if ms == 296 {
                contacts.push((3, Vec2::new(40.0, 60.0), ContactPhase::Up));
            } else if ms == 400 {
                contacts.push((3, Vec2::new(80.0, 20.0), ContactPhase::Down));
            } else if ms > 400 {
                contacts.push((3, Vec2::new(80.0, 20.0), phase));
            }
            frames.push(report(ms, &contacts));
        }
        let events = run_engine(&frames);
        assert_one_continuous_drag(&events, 400);
    }
}
