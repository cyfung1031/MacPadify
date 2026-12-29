//! Per-contact state, velocity, finger/thumb/palm classification. GESTURE_ENGINE.md §3.

use mp_config::PalmRejection;
use mp_core::{ContactPhase, Frame, Micros, Vec2, MAX_CONTACTS};

use crate::config::EngineConfig;

/// Weight of the newest instantaneous velocity in the per-contact EMA (GESTURE_ENGINE.md §3).
const VELOCITY_ALPHA: f32 = 0.4;
/// Sensor jitter between two reports, mm: the step size the review found could turn into a
/// large velocity (E-02).
const SENSOR_JITTER_MM: f32 = 0.05;
/// Shortest interval a velocity sample may cover, ms (GESTURE_ENGINE.md §3). Reports closer
/// together than this, such as two Scan Time units (0.1 ms) apart, do not update velocity. Their
/// displacement is folded into the next sample, which covers the whole interval. The floor is
/// `SENSOR_JITTER_MM / PINCH_MIN_SPEED` = 0.05 mm / 0.02 mm/ms = 2.5 ms: a step of that much
/// jitter over the interval reads as no more than the slowest speed the engine acts on. Typical
/// reports come every 8 ms, well above the floor.
const VELOCITY_MIN_DT_MS: f32 = SENSOR_JITTER_MM / PINCH_MIN_SPEED;
/// A contact wider or taller than this is a palm when the device reports its size.
const PALM_SIZE_MM: f32 = 15.0;
/// The same with strict palm rejection. A fingertip is about 8 to 11 mm wide.
const STRICT_PALM_SIZE_MM: f32 = 12.0;
/// Width of the band along the top and side edges where a contact is a palm while the user types
/// (strict palm rejection), mm.
const TYPING_EDGE_MM: f32 = 3.0;
/// Positions farther than this from the pad origin on either axis are corrupt input.
const SANE_POS_MM: f32 = 1000.0;
/// Speed below which a contact is not "moving" for the thumb-pinch test, mm/ms.
const PINCH_MIN_SPEED: f32 = 0.02;
/// A resting thumb must have at least this many other touching fingers when it lands.
const RESTING_THUMB_MIN_OTHERS: usize = 2;
/// A resting thumb must sit at least this far (mm, vertically) below the lowest other finger
/// when it lands. Fingers that land level, even inside the thumb zone, stay fingers. The
/// references do not give a figure (macos-trackpad.md and libinput-three-finger-drag.md have no
/// thumb-gap rule), so 10 mm is a judgement call. It is one named constant to tune on hardware.
const THUMB_MIN_GAP_MM: f32 = 10.0;
/// Net displacement from the landing point at which a latched resting thumb is promoted to a
/// finger, if it moves with the other fingers. Net, not path length, so jitter never promotes.
/// This is the ceiling. The effective threshold is `promote_threshold_mm`, which is lower when
/// `drag_start_mm` is small.
const THUMB_PROMOTE_MM: f32 = 1.0;
/// Invariant: the promotion threshold is at most this fraction of `drag_start_mm`, so promotion
/// happens before a three-finger drag can arm. A four-finger swipe whose fourth contact started
/// low is then a four-finger swipe, not a drag. `drag_start_mm` ranges over 0.5..=10.0
/// (mp-config `validate.rs`), so the threshold ranges over 0.25..=1.0 mm. Tested across that range.
const PROMOTE_DRAG_START_FRACTION: f32 = 0.5;
/// With this many touching non-palm contacts, a lowest contact in the thumb zone moving against
/// the others is a thumb (pinch with a thumb).
const PINCH_THUMB_MIN_COUNT: u8 = 3;
/// A pinch slower than `PINCH_MIN_SPEED` is still a pinch once the lowest contact and the mean of
/// the others have each moved this far (net, mm) in opposite directions. Net displacement, like
/// promotion, so jitter never latches. 2 mm is twice the promotion ceiling: a pinch must show
/// clearly before it changes the count. A judgement call to tune on hardware.
const PINCH_MIN_TRAVEL_MM: f32 = 2.0;

/// A one-report step longer than this, from a contact that was not already moving that fast, is
/// held for one report before it counts (`accept`). Per 10 ms of report gap: a longer gap allows
/// a longer step. A finger starting from rest needs about 25 m/s² to trip it, so ordinary motion
/// never waits. A judgement call to tune on hardware.
const SUDDEN_STEP_MM: f32 = 2.5;
/// The report gap `SUDDEN_STEP_MM` is stated for, ms.
const SUDDEN_STEP_DT_MS: f32 = 10.0;
/// A step is sudden only when it is also this many times faster than the contact's last step.
const SUDDEN_RATIO: f32 = 4.0;
/// A held step was real motion when the contact goes on in the same direction at this fraction of
/// its speed or more. A finger cannot stop dead within one report; a wrong position can.
const HELD_CONTINUES: f32 = 1.0 / 3.0;
/// Shortest report gap used for the step speeds above, ms, so two reports delivered back to back
/// do not read as an enormous speed.
const STEP_MIN_DT_MS: f32 = 4.0;
/// A moving contact that repeats its position for less than this, ms, has not stopped: the pad
/// reports faster than it scans.
const REPEAT_MAX_MS: f32 = 30.0;
/// Some touchpads report the horizontal motion of every finger multiplied by exactly this for a
/// few reports (ThreeFingerDragOnWindows issues #68, #77, #108).
const X_BURST_FACTOR: i64 = 8;
/// A burst is at least this many times longer than the previous horizontal step.
const X_BURST_RATIO: i64 = 4;
/// Horizontal steps shorter than this are never treated as a burst, mm.
const X_BURST_MIN_MM: f32 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// What a contact is judged to be.
pub enum ContactClass {
    /// A finger: counts toward gestures.
    Finger,
    /// A thumb (resting or pinching): visible, but not a finger.
    Thumb,
    /// A palm: kept out of `TouchState`.
    Palm,
}

#[derive(Debug, Clone, Copy, PartialEq)]
/// One contact with the history recognizers need.
pub struct TrackedContact {
    /// Contact identifier.
    pub id: u32,
    /// When this touch began.
    pub down_at: Micros,
    /// Where it landed, mm.
    pub start_pos: Vec2,
    /// Where it is now, mm.
    pub pos: Vec2,
    /// Where it was on the previous frame, mm.
    pub prev_pos: Vec2,
    /// mm per ms, exponential moving average (α = 0.4) of samples that each cover at least
    /// `VELOCITY_MIN_DT_MS`.
    pub velocity: Vec2,
    /// Path length since landing, mm.
    pub total_travel_mm: f32,
    /// Finger, thumb or palm.
    pub class: ContactClass,
    /// Down for at least `EngineConfig::settle` (reference "quarantine").
    pub settled: bool,
    /// True on the frame this contact lifted; it is removed on the next frame.
    pub lifted: bool,
    /// How hard it presses, 0‥1 of the pad's range, when the pad reports it.
    pub pressure: Option<f32>,
}

/// Snapshot recognizers consume. Palms are excluded from `contacts`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TouchState {
    /// Frame time.
    pub t: Micros,
    /// Time since the previous frame.
    pub dt: Micros,
    /// Non-palm contacts: touching ones (thumbs included), plus those that lifted on this frame.
    pub contacts: Vec<TrackedContact>,
    /// Touching fingers: `fingers()`, the touching non-palm contacts that are not thumbs. A
    /// resting or pinch thumb is not a finger, so a three-finger drag with a thumb on the pad
    /// reads as three.
    pub count: u8,
    /// True when the set of touching fingers differs from the previous frame.
    pub ids_changed: bool,
    /// Largest finger count of the current touch session. Kept after the last finger lifts
    /// (so the release frame still reports the gesture's count) and restarted when a new
    /// touch begins from zero fingers (reference "originalFingersCount").
    pub session_max_count: u8,
    /// Mean position of the fingers, mm.
    pub centroid: Vec2,
    /// Mean displacement since last frame of the fingers that were also touching last frame.
    /// Zero when there are none; landing or lifting fingers do not move it.
    pub centroid_delta: Vec2,
    /// Mean distance of the fingers to the centroid, mm.
    pub spread_mm: f32,
    /// Physical button state.
    pub button: bool,
    /// A latched resting thumb that may still be promoted is touching. Its role is not settled:
    /// if it moves with the fingers it becomes one. Recognizers that would commit on the finger
    /// count without it (three-finger drag) must first see the hand move jointly while it stays
    /// put (review SEM-01).
    pub thumb_pending: bool,
    /// A resting thumb was promoted to a finger on this frame (review SEM-04). The only reason a
    /// settled contact joins the fingers; recognizers re-anchor on it instead of cancelling.
    pub thumb_promoted: bool,
    /// A new touch began on this frame: fingers arrived from zero, or a hand landed around a
    /// contact that was the only finger and is now latched as a resting thumb.
    /// `session_max_count` restarts on the same frame. Recognizers that time a touch from its
    /// first finger restart on it.
    pub new_touch: bool,
}

impl TouchState {
    /// Every touching non-palm contact, thumbs included.
    pub fn touching(&self) -> impl Iterator<Item = &TrackedContact> {
        self.contacts.iter().filter(|c| !c.lifted)
    }

    /// The touching contacts that are fingers: not palms (already excluded) and not thumbs.
    /// `count`, `centroid`, `spread_mm` and `ids_changed` describe exactly this set. Finger-count
    /// recognizers must use it instead of `touching()`. A thumb stays visible as a
    /// `ContactClass::Thumb` contact for recognizers that use it, such as `ThumbPinch`.
    pub fn fingers(&self) -> impl Iterator<Item = &TrackedContact> {
        self.touching().filter(|c| c.class != ContactClass::Thumb)
    }

    /// Longest per-finger displacement since last frame among settled fingers
    /// (reference `DistanceManager.GetLongestDist2D`).
    pub fn longest_settled_delta(&self) -> Vec2 {
        self.fingers()
            .filter(|c| c.settled)
            .map(|c| c.pos - c.prev_pos)
            .fold(Vec2::ZERO, |best, d| {
                if d.length() > best.length() {
                    d
                } else {
                    best
                }
            })
    }
}

/// Thumb decision for one contact lifetime. Each transition happens at most once, so the class
/// never flips back and forth from frame to frame (GESTURE_ENGINE.md §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Thumbness {
    /// No decision yet. The contact counts as a finger.
    Open,
    /// Latched thumb. `promotable` resting thumbs may still become fingers once they move
    /// with the other fingers. A pinch thumb moving against them is never promoted.
    Thumb { promotable: bool },
    /// Promoted to a finger. Permanent for this lifetime.
    Finger,
}

/// Tracker-internal bookkeeping around a `TrackedContact`. Palms stay in the tracker so
/// that their lift and re-confidence are seen, but they never reach `TouchState`.
#[derive(Debug, Clone, Copy)]
struct Slot {
    c: TrackedContact,
    /// Judged a palm for good: it lay at an edge of the pad while the user typed.
    typing_palm: bool,
    /// Reported in the current frame. Slots still unset after pass 1 vanished without a lift.
    seen: bool,
    /// Touching (non-palm, not lifted) at the end of the previous frame.
    was_touching: bool,
    /// Touching finger at the end of the previous frame.
    was_finger: bool,
    /// Thumb latch. Reset whenever the contact starts a new lifetime, and when a hand joins
    /// the contact while it was alone (`alone`).
    thumb: Thumbness,
    /// The only touching contact at the end of the previous frame.
    alone: bool,
    /// Where the thumb decision measures this contact's displacement from: the landing point,
    /// or the point where it was left alone on the pad. A thumb that pinched and then stayed down
    /// after the fingers lifted is judged again from where it came to rest (review F-1), not from
    /// where it first landed.
    thumb_anchor: Vec2,
    /// Position at the last velocity sample. The next sample is measured from here.
    vel_anchor: Vec2,
    /// Time since `vel_anchor`, ms. Reports too close together to sample accumulate here until
    /// `VELOCITY_MIN_DT_MS` is reached.
    vel_elapsed_ms: f32,
    /// Position as last reported, before any correction.
    raw: Vec2,
    /// Reported position minus tracked position: the sum of the jumps this contact made that
    /// were not motion.
    offset: Vec2,
    /// Speed of the last accepted step, mm/ms.
    step_speed: f32,
    /// A sudden step waiting for the next report to show whether it was motion.
    held: Option<HeldStep>,
    /// Time covered by the latest reports that only repeated the position before them, ms.
    repeat_ms: f32,
}

/// A sudden step not yet accepted (see `accept`).
#[derive(Debug, Clone, Copy)]
struct HeldStep {
    /// Where the contact was reported, in tracked coordinates.
    to: Vec2,
    /// Report gap of the step, ms (at least `STEP_MIN_DT_MS`).
    dt_ms: f32,
}

/// Recognizes the reports in which a touchpad multiplies the horizontal motion of every finger
/// by `X_BURST_FACTOR`. Works in device units, where the factor is exact.
#[derive(Debug, Clone, Copy, Default)]
struct XBurst {
    /// Longest horizontal step of the previous report, device units; `None` with no history.
    last: Option<i64>,
    /// The device has reported a step that is not a multiple of the factor. One that only ever
    /// reports multiples has a coarse sensor, and is left alone.
    fine: bool,
}

impl XBurst {
    /// True when this frame's horizontal motion is multiplied. Judges contacts that were also
    /// on the pad in the previous frame.
    fn detect(&mut self, slots: &[Slot], frame: &Frame, unit_mm: f32) -> bool {
        if !unit_mm.is_finite() || unit_mm <= 0.0 {
            return false;
        }
        let (mut moving, mut longest, mut multiples) = (0u32, 0i64, true);
        for c in &frame.contacts {
            let (Some(p), Some(s)) = (
                sane_pos(c.pos),
                slots.iter().find(|s| s.c.id == c.id && s.was_touching),
            ) else {
                continue;
            };
            let units = (p.x - s.raw.x) / unit_mm;
            let whole = units.round();
            if whole == 0.0 {
                continue;
            }
            let n = whole as i64;
            moving += 1;
            longest = longest.max(n.abs());
            if (units - whole).abs() > 0.1 || n % X_BURST_FACTOR != 0 {
                multiples = false;
                self.fine = true;
            }
        }
        if moving == 0 && self.last.is_some() {
            // A repeated report, or a rest: the last real step stays the one to compare with.
            return false;
        }
        let burst = multiples
            && self.fine
            && moving >= 2
            && longest as f32 * unit_mm >= X_BURST_MIN_MM
            && self.last.is_some_and(|l| longest > X_BURST_RATIO * l);
        self.last = Some(if burst {
            longest / X_BURST_FACTOR
        } else {
            longest
        });
        burst
    }
}

/// Folds frames into per-contact state. Scratch space is reserved in `new`, so `update`
/// does not heap-allocate (ARCHITECTURE.md §11).
pub struct ContactTracker {
    slots: Vec<Slot>,
    last_t: Option<Micros>,
    x_burst: XBurst,
    typing: bool,
    snapshot: TouchState,
}

impl Default for ContactTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl ContactTracker {
    /// An empty tracker, with its scratch space reserved.
    pub fn new() -> Self {
        // A frame holds at most MAX_CONTACTS unique ids. Touching contacts from the previous
        // frame plus this frame's new ones bound the slot list at twice that.
        ContactTracker {
            slots: Vec::with_capacity(2 * MAX_CONTACTS),
            last_t: None,
            x_burst: XBurst::default(),
            typing: false,
            snapshot: TouchState {
                contacts: Vec::with_capacity(2 * MAX_CONTACTS),
                ..TouchState::default()
            },
        }
    }

    /// Whether the user is typing, for strict palm rejection. Holds until it is set again.
    pub fn set_typing(&mut self, typing: bool) {
        self.typing = typing;
    }

    /// Whether any contact, a palm included, is on the pad.
    pub fn is_touched(&self) -> bool {
        self.slots.iter().any(|s| !s.c.lifted)
    }

    /// Fold a frame into the tracker and return the snapshot for recognizers. The snapshot is
    /// owned by the tracker and valid until the next call.
    ///
    /// Rules (GESTURE_ENGINE.md §3):
    /// - Timestamps: `dt` is the gap to the latest frame time seen, saturating at zero, so a
    ///   non-monotonic clock never yields negative or inflated time. A zero `dt` moves positions but leaves
    ///   velocity unchanged.
    /// - A contact is a palm when palm rejection is on and its HID confidence is off or its
    ///   reported size exceeds 15 mm (12 mm when strict). When strict, a contact that landed at
    ///   the top or a side edge and is still there while the user types is a palm until it lifts.
    ///   Palms are tracked but not counted.
    /// - A palm that turns into a finger starts a new lifetime at its current position, so the
    ///   jump is not treated as motion and the settle quarantine applies again.
    /// - Thumb: latched per contact lifetime, never re-decided per frame. A lowest contact in
    ///   `thumb_zone_mm` of the bottom edge becomes a resting thumb if it lands (within
    ///   `finger_settle`) with two or more other fingers and `THUMB_MIN_GAP_MM` below them. It
    ///   is promoted to a finger for good once it moves `promote_threshold_mm` with the others
    ///   (at most `THUMB_PROMOTE_MM`, and at most half of `drag_start_mm`). A pinch thumb,
    ///   moving against the others, is never promoted.
    /// - A contact that is reported with `Phase::Up`, or that vanishes without one, lifts. It
    ///   stays in `contacts` (flagged `lifted`) for one frame.
    /// - A jump that is not motion (a wrong position, a contact id that changes finger) moves
    ///   nothing: see `accept` and `XBurst`.
    /// - Duplicate ids within a frame: the first wins. Non-finite or out-of-range positions hold
    ///   the previous position; a new contact with such a position is dropped.
    pub fn update(&mut self, frame: &Frame, cfg: &EngineConfig) -> &TouchState {
        let t = frame.t;
        let dt = self
            .last_t
            .map_or(Micros::ZERO, |prev| t.saturating_sub(prev));
        // The reference clock never goes backwards: after a regressed timestamp the next `dt`
        // is measured from the latest time seen, not from the regressed one (which would
        // inflate it and distort velocity).
        self.last_t = Some(self.last_t.map_or(t, |prev| prev.max(t)));
        let dt_ms = dt.as_ms_f32();

        // Contacts that lifted last frame leave now.
        self.slots.retain(|s| !s.c.lifted);
        if self.slots.is_empty() {
            self.x_burst.last = None;
        }
        let x_burst = self.x_burst.detect(&self.slots, frame, cfg.x_unit_mm);
        for s in &mut self.slots {
            s.seen = false;
        }

        // Pass 1: fold in reported contacts.
        for (idx, contact) in frame.contacts.iter().enumerate() {
            // The first occurrence of an id wins, even when it is dropped below. Frames hold at
            // most MAX_CONTACTS entries, so this quadratic scan is cheap and allocation-free.
            if frame.contacts[..idx].iter().any(|c| c.id == contact.id) {
                continue;
            }
            let pos = sane_pos(contact.pos);
            let known = self.slots.iter().position(|s| s.c.id == contact.id);
            let strict = cfg.palm_rejection == PalmRejection::Strict;
            let typing_palm = strict && known.is_some_and(|i| self.slots[i].typing_palm)
                || strict
                    && self.typing
                    && pos.is_some_and(|p| {
                        let landed = known.map_or(p, |i| self.slots[i].c.start_pos);
                        in_typing_band(cfg, landed) && in_typing_band(cfg, p)
                    });
            let limit = if strict {
                STRICT_PALM_SIZE_MM
            } else {
                PALM_SIZE_MM
            };
            let palm = cfg.palm_rejection != PalmRejection::Off
                && (!contact.confidence || oversized(contact.size, limit) || typing_palm);
            let class = if palm {
                ContactClass::Palm
            } else {
                ContactClass::Finger
            };
            let lifting = contact.phase == ContactPhase::Up;

            match known {
                Some(i) => {
                    let s = &mut self.slots[i];
                    s.seen = true;
                    s.c.class = class;
                    s.c.pressure = contact.pressure;
                    s.typing_palm = typing_palm;
                    let reanchor = !palm && !s.was_touching;
                    let raw = pos.unwrap_or(s.raw);
                    if reanchor {
                        s.offset = Vec2::ZERO;
                        s.held = None;
                        s.step_speed = 0.0;
                        s.repeat_ms = 0.0;
                    } else if x_burst {
                        let extra = 1.0 - 1.0 / X_BURST_FACTOR as f32;
                        s.offset.x += (raw.x - s.raw.x) * extra;
                    }
                    let repeated = raw == s.raw;
                    s.raw = raw;
                    let p = if reanchor {
                        raw
                    } else {
                        accept(s, dt_ms, lifting, repeated)
                    };
                    fold(s, reanchor, p, t, dt_ms);
                    if reanchor {
                        s.thumb = Thumbness::Open;
                        s.thumb_anchor = s.c.start_pos;
                    }
                    if lifting {
                        s.c.lifted = true;
                    }
                }
                None => {
                    if lifting {
                        continue;
                    }
                    let Some(p) = pos else { continue };
                    self.slots.push(Slot {
                        c: TrackedContact {
                            id: contact.id,
                            down_at: t,
                            start_pos: p,
                            pos: p,
                            prev_pos: p,
                            velocity: Vec2::ZERO,
                            total_travel_mm: 0.0,
                            class,
                            settled: false,
                            lifted: false,
                            pressure: contact.pressure,
                        },
                        typing_palm,
                        seen: true,
                        was_touching: false,
                        was_finger: false,
                        alone: false,
                        thumb_anchor: p,
                        thumb: Thumbness::Open,
                        vel_anchor: p,
                        vel_elapsed_ms: 0.0,
                        raw: p,
                        offset: Vec2::ZERO,
                        step_speed: 0.0,
                        held: None,
                        repeat_ms: 0.0,
                    });
                }
            }
        }

        // Pass 2: contacts that vanished without a lift report are lifted now.
        for s in &mut self.slots {
            if !s.seen {
                s.c.lifted = true;
            }
            s.c.settled = t.saturating_sub(s.c.down_at) >= cfg.settle;
        }

        // Pass 3: thumb classification from this frame's velocities.
        let latched_before = self
            .slots
            .iter()
            .filter(|s| matches!(s.thumb, Thumbness::Thumb { .. }) && s.was_finger)
            .count();
        let promoted = classify_thumb(&mut self.slots, cfg);
        let relatched = self
            .slots
            .iter()
            .filter(|s| matches!(s.thumb, Thumbness::Thumb { .. }) && s.was_finger)
            .count()
            > latched_before;

        // Pass 4: snapshot. Palms stay out. Thumbs stay in `contacts` but are not fingers, so
        // the finger fields below skip them.
        let Self {
            slots, snapshot, ..
        } = self;
        let prev_count = snapshot.count;
        snapshot.contacts.clear();
        let mut changed = false;
        let mut count = 0usize;
        let mut sum = Vec2::ZERO;
        let mut common = 0usize;
        let mut delta_sum = Vec2::ZERO;
        for s in slots.iter_mut() {
            if s.c.class != ContactClass::Palm {
                snapshot.contacts.push(s.c);
            }
            let finger = is_finger(&s.c);
            if finger != s.was_finger {
                changed = true;
            }
            if finger {
                count += 1;
                sum += s.c.pos;
                if s.was_finger {
                    common += 1;
                    delta_sum += s.c.pos - s.c.prev_pos;
                }
            }
            s.was_finger = finger;
            s.was_touching = is_touching(&s.c);
        }

        let count_u8 = u8::try_from(count).unwrap_or(u8::MAX);
        snapshot.t = t;
        snapshot.dt = dt;
        snapshot.button = frame.button;
        snapshot.count = count_u8;
        snapshot.ids_changed = changed;
        snapshot.thumb_promoted = promoted;
        snapshot.thumb_pending = thumb_pending(slots);
        snapshot.centroid = Vec2::ZERO;
        snapshot.centroid_delta = Vec2::ZERO;
        snapshot.spread_mm = 0.0;
        snapshot.new_touch = false;
        if count > 0 {
            let n = count as f32;
            snapshot.centroid = sum.scale(1.0 / n);
            snapshot.spread_mm = slots
                .iter()
                .filter(|s| is_finger(&s.c))
                .map(|s| s.c.pos.dist(snapshot.centroid))
                .sum::<f32>()
                / n;
            // A new touch: from zero fingers, or a hand landing around a contact that was the
            // only finger and has just been latched as a resting thumb (no finger carried over).
            let fresh = prev_count == 0 || (common == 0 && relatched);
            snapshot.new_touch = fresh;
            snapshot.session_max_count = if fresh {
                count_u8
            } else {
                snapshot.session_max_count.max(count_u8)
            };
        }
        if common > 0 {
            snapshot.centroid_delta = delta_sum.scale(1.0 / common as f32);
        }
        &self.snapshot
    }

    /// Forgets every contact, as after a device reset or settings change.
    pub fn reset(&mut self) {
        self.slots.clear();
        self.last_t = None;
        self.x_burst.last = None;
        let mut contacts = std::mem::take(&mut self.snapshot.contacts);
        contacts.clear();
        self.snapshot = TouchState {
            contacts,
            ..TouchState::default()
        };
    }
}

/// A touching non-palm contact: a finger or a thumb.
fn is_touching(c: &TrackedContact) -> bool {
    !c.lifted && c.class != ContactClass::Palm
}

/// A touching contact that counts toward finger totals: touching and not a thumb.
fn is_finger(c: &TrackedContact) -> bool {
    is_touching(c) && c.class == ContactClass::Finger
}

/// The tracked position for the contact's newest reported one (`Slot::raw`).
///
/// Touchpads now and then report a finger where it is not: at the corner of the pad for one
/// report, at the point between two close fingers, or at a neighbour's position when ids are
/// swapped. A sudden step (`SUDDEN_STEP_MM`, `SUDDEN_RATIO`) is therefore not applied at once. The
/// contact stays put for one report, and the next one tells:
/// - it goes on the same way: the step was a fast start, and both steps are applied now;
/// - it came back: the step never happened, and the contact resumes from there;
/// - it stays there: the contact was relocated without moving. The jump goes into `offset`, so
///   every recognizer sees continuous motion. A contact that is still landing just starts there.
///
/// A motion that starts and stops within a report or two looks like a relocation and is lost.
///
/// A pad that reports faster than it scans sends a position several times. Such a repeat
/// (`repeated`) from a moving contact says nothing for `REPEAT_MAX_MS`: its time is added to the
/// next report's gap instead.
///
/// A lift never confirms a held step.
fn accept(s: &mut Slot, dt_ms: f32, lifting: bool, repeated: bool) -> Vec2 {
    let here = s.c.pos;
    let moving = s.held.is_some() || s.step_speed > 0.0;
    if repeated && moving && !lifting && s.repeat_ms + dt_ms < REPEAT_MAX_MS {
        s.repeat_ms += dt_ms;
        return here;
    }
    let dt = (dt_ms + s.repeat_ms).max(STEP_MIN_DT_MS);
    s.repeat_ms = 0.0;
    let mut target = s.raw - s.offset;
    if let Some(held) = s.held.take() {
        let jump = held.to - here;
        let len = jump.length();
        let next = target - held.to;
        let back = dot(jump, next) < 0.0 && (target - here).length() <= 0.5 * len;
        let goes_on = dot(jump, next) / len / dt >= HELD_CONTINUES * len / held.dt_ms;
        if goes_on && !lifting {
            s.step_speed = next.length() / dt;
            return target;
        }
        if back {
            // The other fingers carried the hand's motion while this one was away. Catching up in
            // one double step would add to it, so it resumes without a delta.
            s.c.pos = target;
            s.step_speed = (target - here).length() / (dt + held.dt_ms);
            return target;
        } else {
            // It may have been a short flick after all, so this touch is no tap.
            s.c.total_travel_mm += len;
            if !s.c.settled && !lifting {
                s.offset = Vec2::ZERO;
                s.step_speed = 0.0;
                s.c.pos = s.raw;
                s.c.start_pos = s.raw;
                s.thumb_anchor = s.raw;
                s.vel_anchor = s.raw;
                return s.raw;
            }
            s.offset += jump;
            target = target - jump;
        }
    }
    let step = target - here;
    let sudden = SUDDEN_STEP_MM * (dt / SUDDEN_STEP_DT_MS).max(1.0);
    if step.length() > sudden.max(SUDDEN_RATIO * s.step_speed * dt) {
        if !lifting {
            s.held = Some(HeldStep {
                to: target,
                dt_ms: dt,
            });
        }
        return here;
    }
    s.step_speed = step.length() / dt;
    target
}

/// Folds one observation into a contact. `reanchor` starts a new lifetime at `pos`.
///
/// Position and travel update on every report. Velocity is sampled only over an interval of at
/// least `VELOCITY_MIN_DT_MS`: the displacement since the last sample divided by the time since
/// it. A shorter report waits, so its displacement is averaged over the longer interval instead
/// of dividing jitter by a tiny `dt`.
fn fold(s: &mut Slot, reanchor: bool, pos: Vec2, t: Micros, dt_ms: f32) {
    let c = &mut s.c;
    if reanchor {
        c.down_at = t;
        c.start_pos = pos;
        c.pos = pos;
        c.prev_pos = pos;
        c.velocity = Vec2::ZERO;
        c.total_travel_mm = 0.0;
        s.vel_anchor = pos;
        s.vel_elapsed_ms = 0.0;
        return;
    }
    let delta = pos - c.pos;
    c.prev_pos = c.pos;
    c.pos = pos;
    c.total_travel_mm += delta.length();
    // A zero or backwards step adds no time, so velocity is unchanged until time accrues.
    s.vel_elapsed_ms += dt_ms;
    // While a step is held its time accrues, and the sample waits for the verdict.
    if s.vel_elapsed_ms >= VELOCITY_MIN_DT_MS && s.held.is_none() {
        let instant = (pos - s.vel_anchor).scale(1.0 / s.vel_elapsed_ms);
        c.velocity = instant.scale(VELOCITY_ALPHA) + c.velocity.scale(1.0 - VELOCITY_ALPHA);
        s.vel_anchor = pos;
        s.vel_elapsed_ms = 0.0;
    }
}

/// Touching non-thumb contacts other than one candidate: their count, the sum of their
/// displacement since landing, and the largest (lowest on the pad) y among them.
struct OtherFingers {
    n: usize,
    disp_sum: Vec2,
    max_y: f32,
    /// None of them has settled: they are landing now.
    all_unsettled: bool,
}

fn other_fingers(slots: &[Slot], skip: usize) -> OtherFingers {
    let mut o = OtherFingers {
        n: 0,
        disp_sum: Vec2::ZERO,
        max_y: f32::NEG_INFINITY,
        all_unsettled: true,
    };
    for (j, s) in slots.iter().enumerate() {
        let fingerlike = !matches!(s.thumb, Thumbness::Thumb { .. });
        if j == skip || !is_touching(&s.c) || !fingerlike {
            continue;
        }
        o.n += 1;
        o.disp_sum += s.c.pos - s.c.start_pos;
        o.max_y = o.max_y.max(s.c.pos.y);
        o.all_unsettled &= !s.c.settled;
    }
    o
}

/// True when `pos` is on the pad and inside the band of `thumb_zone_mm` above the bottom edge.
/// A position below the pad is not in the zone, even though its distance to the edge is negative
/// (y grows downward). The bounds match `recognizers/edge.rs` `in_zone`.
fn in_thumb_zone(cfg: &EngineConfig, pos: Vec2) -> bool {
    let bottom = cfg.pad_size_mm.y;
    (0.0..=bottom).contains(&pos.y) && bottom - pos.y <= cfg.thumb_zone_mm
}

/// Promotion threshold for a resting thumb, mm of net displacement. The lower of
/// `THUMB_PROMOTE_MM` and `PROMOTE_DRAG_START_FRACTION * drag_start_mm`. Every value is below
/// `drag_start_mm`. That alone does not stop a drag from beginning before promotion when the
/// fingers move unevenly (review SEM-01), so the drag recognizer also waits, while a thumb is
/// pending, until every finger has moved this far and the thumb has stayed behind. A non-finite `drag_start_mm` falls back to `THUMB_PROMOTE_MM` (`f32::min` ignores NaN).
pub(crate) fn promote_threshold_mm(cfg: &EngineConfig) -> f32 {
    THUMB_PROMOTE_MM.min(PROMOTE_DRAG_START_FRACTION * cfg.drag_start_mm)
}

/// Latches or promotes thumbs for this frame. Each contact lifetime is decided at most once per
/// transition (see `Thumbness`), so the class is stable from frame to frame.
///
/// Displacement is measured from the contact's `thumb_anchor`: where it landed, or where it was
/// left alone on the pad.
///
/// - Landing: an unsettled lowest contact in the thumb zone becomes a resting thumb when at
///   least `RESTING_THUMB_MIN_OTHERS` other fingers touch and it sits `THUMB_MIN_GAP_MM` below
///   the lowest of them.
/// - Pinch: an open lowest contact in the zone that moves against the others at pinch speed, or
///   whose net displacement already points against theirs by `PINCH_MIN_TRAVEL_MM` (a slow
///   pinch), is a thumb that is never promoted (`PINCH_THUMB_MIN_COUNT` touching contacts).
/// - Promotion: a resting thumb whose net displacement from its anchor exceeds
///   `promote_threshold_mm` becomes a finger when the other fingers have moved with it. Moving
///   against them keeps it a pinch thumb. Jitter never promotes.
fn classify_thumb(slots: &mut [Slot], cfg: &EngineConfig) -> bool {
    let mut count = 0usize;
    let mut lowest: Option<usize> = None;
    let mut velocity_sum = Vec2::ZERO;
    for (i, s) in slots.iter().enumerate() {
        if !is_touching(&s.c) {
            continue;
        }
        count += 1;
        velocity_sum += s.c.velocity;
        match lowest {
            Some(j) if s.c.pos.y <= slots[j].c.pos.y => {}
            _ => lowest = Some(i),
        }
    }
    let promote_mm = promote_threshold_mm(cfg);
    if count > 1 {
        // A contact that was alone on the pad starts the next touch undecided: a thumb that
        // rested (or was promoted, or pinched) in the last gesture is judged again on the frame
        // a hand joins it. While it is alone its class stays, so a resting thumb left behind
        // is not a finger and the touch it rested in ends when the fingers lift.
        for s in slots.iter_mut() {
            if s.alone && is_touching(&s.c) {
                s.thumb = Thumbness::Open;
            }
        }
    }
    if let (Some(i), Ok(count)) = (lowest, u8::try_from(count)) {
        if slots[i].thumb == Thumbness::Open && in_thumb_zone(cfg, slots[i].c.pos) {
            let cand = slots[i].c;
            let others = other_fingers(slots, i);
            // Landing together with the hand, or already resting when the hand lands (thumb
            // first, review SEM-02): a still contact that was there before every other finger.
            let cand_disp = cand.pos - slots[i].thumb_anchor;
            let resting =
                !cand.settled || (others.all_unsettled && cand_disp.length() <= promote_mm);
            if resting
                && others.n >= RESTING_THUMB_MIN_OTHERS
                && cand.pos.y - others.max_y >= THUMB_MIN_GAP_MM
            {
                slots[i].thumb = Thumbness::Thumb { promotable: true };
            } else if count >= PINCH_THUMB_MIN_COUNT {
                let others_v = (velocity_sum - cand.velocity).scale(1.0 / f32::from(count - 1));
                let moving_against = cand.velocity.length() >= PINCH_MIN_SPEED
                    && others_v.length() >= PINCH_MIN_SPEED
                    && dot(cand.velocity, others_v) < 0.0;
                // A slow pinch (review F-2): below pinch speed on every frame, but the net
                // displacements already point against each other.
                let others_disp = if others.n == 0 {
                    Vec2::ZERO
                } else {
                    others.disp_sum.scale(1.0 / others.n as f32)
                };
                let moved_against = cand_disp.length() >= PINCH_MIN_TRAVEL_MM
                    && others_disp.length() >= PINCH_MIN_TRAVEL_MM
                    && dot(cand_disp, others_disp) < 0.0;
                if moving_against || moved_against {
                    slots[i].thumb = Thumbness::Thumb { promotable: false };
                }
            }
        }
    }

    let mut promoted = false;
    for i in 0..slots.len() {
        let s = slots[i];
        if s.thumb != (Thumbness::Thumb { promotable: true }) || !is_touching(&s.c) {
            continue;
        }
        let disp = s.c.pos - s.thumb_anchor;
        if disp.length() <= promote_mm {
            continue;
        }
        let others = other_fingers(slots, i);
        if others.n == 0 {
            continue;
        }
        let others_disp = others.disp_sum.scale(1.0 / others.n as f32);
        if others_disp.length() < promote_mm {
            // The fingers have not moved enough to show which way the hand is going.
            continue;
        }
        slots[i].thumb = if dot(disp, others_disp) > 0.0 {
            promoted = true;
            Thumbness::Finger
        } else {
            Thumbness::Thumb { promotable: false }
        };
    }

    for s in slots.iter_mut() {
        let alone = count == 1 && is_touching(&s.c);
        if alone && !s.alone {
            // Left alone on the pad: a later hand judges it from here.
            s.thumb_anchor = s.c.pos;
        }
        s.alone = alone;
        if s.c.class != ContactClass::Palm {
            s.c.class = if matches!(s.thumb, Thumbness::Thumb { .. }) {
                ContactClass::Thumb
            } else {
                ContactClass::Finger
            };
        }
    }
    promoted
}

/// A promotable resting thumb is touching.
fn thumb_pending(slots: &[Slot]) -> bool {
    slots
        .iter()
        .any(|s| s.thumb == (Thumbness::Thumb { promotable: true }) && is_touching(&s.c))
}

fn dot(a: Vec2, b: Vec2) -> f32 {
    a.x * b.x + a.y * b.y
}

/// Position in mm if it is finite and within the sanity bound.
fn sane_pos(p: Vec2) -> Option<Vec2> {
    let ok =
        p.x.is_finite() && p.y.is_finite() && p.x.abs() <= SANE_POS_MM && p.y.abs() <= SANE_POS_MM;
    ok.then_some(p)
}

/// Whether `pos` is in the band at the top or a side edge where a typing hand may touch the pad.
fn in_typing_band(cfg: &EngineConfig, pos: Vec2) -> bool {
    pos.y <= TYPING_EDGE_MM
        || pos.x <= TYPING_EDGE_MM
        || pos.x >= cfg.pad_size_mm.x - TYPING_EDGE_MM
}

/// True when a reported size is finite and larger than `limit` on either axis.
fn oversized(size: Option<Vec2>, limit: f32) -> bool {
    size.is_some_and(|s| s.x.is_finite() && s.y.is_finite() && (s.x > limit || s.y > limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mp_config::Settings;
    use mp_core::{Contact, Contacts, DeviceId, DeviceInfo};

    fn cfg() -> EngineConfig {
        EngineConfig::compile(&Settings::default(), &DeviceInfo::mock())
    }

    /// Contact in the Move phase.
    fn mv(id: u32, x: f32, y: f32) -> Contact {
        Contact {
            id,
            pos: Vec2::new(x, y),
            phase: ContactPhase::Move,
            confidence: true,
            size: None,
            pressure: None,
        }
    }

    fn down(id: u32, x: f32, y: f32) -> Contact {
        Contact {
            phase: ContactPhase::Down,
            ..mv(id, x, y)
        }
    }

    fn up(id: u32, x: f32, y: f32) -> Contact {
        Contact {
            phase: ContactPhase::Up,
            ..mv(id, x, y)
        }
    }

    fn frame_us(t_us: u64, contacts: &[Contact]) -> Frame {
        let mut v = Contacts::new();
        for c in contacts {
            v.push(*c);
        }
        Frame {
            device: DeviceId(1),
            t: Micros(t_us),
            contacts: v,
            button: false,
        }
    }

    fn frame(t_ms: u64, contacts: &[Contact]) -> Frame {
        frame_us(t_ms * 1000, contacts)
    }

    fn approx(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-4, "expected {b}, got {a}");
    }

    fn approx_v(a: Vec2, b: Vec2) {
        approx(a.x, b.x);
        approx(a.y, b.y);
    }

    fn find(state: &TouchState, id: u32) -> TrackedContact {
        *state
            .contacts
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("id {id} missing"))
    }

    #[test]
    fn new_contact_starts_lifetime_at_frame_time_and_position() {
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(16, &[down(7, 30.0, 40.0)]), &cfg());
        let c = find(s, 7);
        assert_eq!(c.down_at, Micros::from_ms(16));
        assert_eq!(c.start_pos, Vec2::new(30.0, 40.0));
        assert_eq!(c.pos, c.start_pos);
        assert_eq!(c.prev_pos, c.start_pos);
        assert_eq!(c.velocity, Vec2::ZERO);
        assert_eq!(c.total_travel_mm, 0.0);
        assert_eq!(c.class, ContactClass::Finger);
        assert!(!c.lifted);
    }

    #[test]
    fn contact_settles_once_down_for_settle_duration() {
        let cfg = cfg();
        assert_eq!(cfg.settle, Micros::from_ms(40));
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        for ms in [8, 16, 24, 32] {
            let s = tr.update(&frame(ms, &[mv(1, 10.0, 10.0)]), &cfg);
            assert!(!find(s, 1).settled, "settled too early at {ms} ms");
        }
        let s = tr.update(&frame(40, &[mv(1, 10.0, 10.0)]), &cfg);
        assert!(
            find(s, 1).settled,
            "must settle exactly at the settle duration"
        );
    }

    #[test]
    fn velocity_is_ema_of_instantaneous_speed() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 0.0, 0.0)]), &cfg);
        // 0.8 mm per 8 ms = 0.1 mm/ms.
        let s = tr.update(&frame(8, &[mv(1, 0.8, 0.0)]), &cfg);
        approx(find(s, 1).velocity.x, 0.4 * 0.1);
        let s = tr.update(&frame(16, &[mv(1, 1.6, 0.0)]), &cfg);
        approx(find(s, 1).velocity.x, 0.4 * 0.1 + 0.6 * 0.04);
    }

    #[test]
    fn velocity_converges_to_steady_speed() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 0.0, 0.0)]), &cfg);
        let mut x = 0.0;
        let mut last = Vec2::ZERO;
        for i in 1..=60u64 {
            x += 0.8;
            last = find(tr.update(&frame(i * 8, &[mv(1, x, 0.0)]), &cfg), 1).velocity;
        }
        approx(last.x, 0.1);
        approx(last.y, 0.0);
    }

    #[test]
    fn zero_dt_moves_position_but_keeps_velocity() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 0.0, 0.0)]), &cfg);
        let before = find(tr.update(&frame(8, &[mv(1, 0.8, 0.0)]), &cfg), 1).velocity;
        let s = tr.update(&frame(8, &[mv(1, 1.6, 0.0)]), &cfg);
        let c = find(s, 1);
        assert_eq!(s.dt, Micros::ZERO);
        assert_eq!(c.velocity, before, "velocity must not change with zero dt");
        assert!(c.velocity.x.is_finite());
        approx(c.pos.x, 1.6);
    }

    #[test]
    fn sub_floor_frame_keeps_velocity_and_moves_position() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 0.0, 0.0)]), &cfg);
        let before = find(tr.update(&frame(8, &[mv(1, 0.8, 0.0)]), &cfg), 1).velocity;
        // 100 us later a 0.02 mm step back. Divided by 0.1 ms it would read as -0.2 mm/ms.
        let c = find(tr.update(&frame_us(8_100, &[mv(1, 0.78, 0.0)]), &cfg), 1);
        assert_eq!(c.velocity, before, "a 0.1 ms gap must not update velocity");
        approx(c.pos.x, 0.78);
    }

    #[test]
    fn sub_floor_gap_is_folded_into_the_next_velocity_sample() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 0.0, 0.0)]), &cfg);
        // v = 0.4 * 0.1 mm/ms after the first 8 ms frame.
        let v0 = find(tr.update(&frame(8, &[mv(1, 0.8, 0.0)]), &cfg), 1).velocity;
        tr.update(&frame_us(8_100, &[mv(1, 0.78, 0.0)]), &cfg);
        // Next report 8 ms after the sub-floor frame: 0.78 mm over the accumulated 8.1 ms, not
        // 0.8 mm over 8 ms.
        let v = find(tr.update(&frame_us(16_100, &[mv(1, 1.58, 0.0)]), &cfg), 1).velocity;
        approx(v.x, 0.4 * (0.78 / 8.1) + 0.6 * v0.x);
    }

    #[test]
    fn sub_floor_jitter_on_the_lowest_finger_does_not_latch_a_pinch_thumb() {
        // Review E-02: three fingers hold, move together for three 8 ms frames, then the lowest
        // reports a 0.02 mm step 100 us later. The step must not read as a pinch against the others.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let rest = [(30.0, 50.0), (45.0, 45.0), (60.0, 45.0)];
        let at = |dx: f32, lowest_dx: f32| {
            [
                mv(1, rest[0].0 + dx + lowest_dx, rest[0].1),
                mv(2, rest[1].0 + dx, rest[1].1),
                mv(3, rest[2].0 + dx, rest[2].1),
            ]
        };
        tr.update(
            &frame(
                0,
                &[
                    down(1, 30.0, 50.0),
                    down(2, 45.0, 45.0),
                    down(3, 60.0, 45.0),
                ],
            ),
            &cfg,
        );
        for t in (8..=48).step_by(8) {
            tr.update(&frame(t, &at(0.0, 0.0)), &cfg);
        }
        for i in 1..=3u64 {
            tr.update(&frame(48 + 8 * i, &at(0.4 * i as f32, 0.0)), &cfg);
        }
        let s = tr.update(&frame_us(72_100, &at(1.2, -0.02)), &cfg);
        assert_eq!(find(s, 1).class, ContactClass::Finger);
        assert_eq!(s.count, 3);
        assert!(!s.thumb_pending);
    }

    #[test]
    fn contact_below_the_pad_is_not_in_the_thumb_zone() {
        // The mock pad is 65 mm tall. A lowest contact at y = 70 is off the pad, not a thumb
        // resting in the zone above the bottom edge (edge.rs bounds the same test).
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 30.0, 70.0),
                    down(2, 45.0, 45.0),
                    down(3, 60.0, 45.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 1).class, ContactClass::Finger);
        assert_eq!(s.count, 3);
    }

    #[test]
    fn prev_pos_tracks_previous_frame_position() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 5.0, 5.0)]), &cfg);
        let s = tr.update(&frame(8, &[mv(1, 6.0, 5.5)]), &cfg);
        let c = find(s, 1);
        assert_eq!(c.prev_pos, Vec2::new(5.0, 5.0));
        assert_eq!(c.pos, Vec2::new(6.0, 5.5));
    }

    #[test]
    fn total_travel_sums_absolute_motion_not_net_displacement() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        tr.update(&frame(8, &[mv(1, 12.0, 10.0)]), &cfg);
        let s = tr.update(&frame(16, &[mv(1, 10.0, 10.0)]), &cfg);
        let c = find(s, 1);
        approx(c.total_travel_mm, 4.0);
        assert_eq!(c.pos, c.start_pos, "net displacement is zero");
    }

    #[test]
    fn lift_marks_contact_then_removes_it_next_frame() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0), down(2, 20.0, 10.0)]), &cfg);
        let s = tr.update(&frame(8, &[up(1, 11.0, 10.0), mv(2, 20.0, 10.0)]), &cfg);
        assert_eq!(s.count, 1);
        let lifted = find(s, 1);
        assert!(lifted.lifted);
        assert_eq!(
            lifted.pos,
            Vec2::new(11.0, 10.0),
            "lift position is the reported one"
        );
        assert_eq!(s.touching().count(), 1);
        let s = tr.update(&frame(16, &[mv(2, 20.0, 10.0)]), &cfg);
        assert_eq!(
            s.contacts.len(),
            1,
            "lifted contact is removed on the next frame"
        );
        assert_eq!(s.count, 1);
    }

    #[test]
    fn silent_contact_without_up_is_treated_as_lifted() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0), down(2, 20.0, 10.0)]), &cfg);
        let s = tr.update(&frame(8, &[mv(2, 20.0, 10.0)]), &cfg);
        assert_eq!(s.count, 1);
        assert!(find(s, 1).lifted);
        assert!(s.ids_changed);
        let s = tr.update(&frame(16, &[mv(2, 20.0, 10.0)]), &cfg);
        assert!(s.contacts.iter().all(|c| c.id != 1));
    }

    #[test]
    fn id_reuse_after_lift_starts_a_new_lifetime() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(3, 10.0, 10.0)]), &cfg);
        tr.update(&frame(100, &[mv(3, 10.0, 10.0)]), &cfg);
        tr.update(&frame(108, &[up(3, 10.0, 10.0)]), &cfg);
        let s = tr.update(&frame(116, &[down(3, 40.0, 40.0)]), &cfg);
        let c = find(s, 3);
        assert_eq!(c.down_at, Micros::from_ms(116));
        assert_eq!(c.start_pos, Vec2::new(40.0, 40.0));
        assert!(!c.settled);
        assert_eq!(c.total_travel_mm, 0.0);
    }

    #[test]
    fn up_for_unknown_id_is_ignored() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[up(9, 1.0, 1.0)]), &cfg);
        assert!(s.contacts.is_empty());
        assert_eq!(s.count, 0);
        assert!(!s.ids_changed);
    }

    #[test]
    fn low_confidence_contact_is_palm_hidden_from_snapshot_and_count() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            ..down(2, 60.0, 50.0)
        };
        let s = tr.update(&frame(0, &[down(1, 10.0, 10.0), palm]), &cfg);
        assert_eq!(s.count, 1);
        assert_eq!(s.contacts.len(), 1);
        assert!(s.contacts.iter().all(|c| c.id != 2));
        assert!(s.ids_changed, "first frame with a finger");
        let palm_still = Contact {
            confidence: false,
            ..mv(2, 60.0, 50.0)
        };
        let s = tr.update(&frame(8, &[mv(1, 10.0, 10.0), palm_still]), &cfg);
        assert_eq!(s.count, 1, "palm stays out of the count");
        assert!(
            !s.ids_changed,
            "a palm appearing does not change the finger set"
        );
    }

    #[test]
    fn oversized_contact_is_palm_at_threshold_boundary() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let big = Contact {
            size: Some(Vec2::new(16.0, 5.0)),
            ..down(1, 10.0, 10.0)
        };
        let edge = Contact {
            size: Some(Vec2::new(15.0, 15.0)),
            ..down(2, 40.0, 10.0)
        };
        let s = tr.update(&frame(0, &[big, edge]), &cfg);
        assert_eq!(s.count, 1, "15 mm is not over the threshold, 16 mm is");
        assert!(s.contacts.iter().all(|c| c.id == 2));
    }

    #[test]
    fn palm_rejection_off_counts_palms_as_fingers() {
        let mut cfg = cfg();
        cfg.palm_rejection = PalmRejection::Off;
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            size: Some(Vec2::new(30.0, 30.0)),
            ..down(2, 60.0, 50.0)
        };
        let s = tr.update(&frame(0, &[down(1, 10.0, 10.0), palm]), &cfg);
        assert_eq!(s.count, 2);
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    fn strict() -> EngineConfig {
        EngineConfig {
            palm_rejection: PalmRejection::Strict,
            ..cfg()
        }
    }

    #[test]
    fn strict_palm_rejection_takes_a_smaller_contact_for_a_palm() {
        for (size, normal, strictly) in [(11.0, 1, 1), (13.0, 1, 0), (16.0, 0, 0)] {
            let c = Contact {
                size: Some(Vec2::new(size, size)),
                ..down(1, 50.0, 30.0)
            };
            let count = |cfg| ContactTracker::new().update(&frame(0, &[c]), &cfg).count;
            assert_eq!(count(cfg()), normal, "{size} mm, normal");
            assert_eq!(count(strict()), strictly, "{size} mm, strict");
        }
        let unsure = Contact {
            confidence: false,
            ..down(1, 50.0, 30.0)
        };
        let s = ContactTracker::new()
            .update(&frame(0, &[unsure]), &strict())
            .count;
        assert_eq!(s, 0);
    }

    #[test]
    fn strict_ignores_the_top_and_side_edges_while_the_user_types() {
        let at = |cfg: &EngineConfig, typing, x, y| {
            let mut tr = ContactTracker::new();
            tr.set_typing(typing);
            tr.update(&frame(0, &[down(1, x, y)]), cfg).count
        };
        for (x, y, edge) in [
            (50.0, 1.0, true),
            (1.0, 30.0, true),
            (99.0, 30.0, true),
            (50.0, 30.0, false),
            (50.0, 64.0, false),
        ] {
            assert_eq!(at(&strict(), true, x, y), u8::from(!edge), "{x}, {y}");
            assert_eq!(at(&strict(), false, x, y), 1, "{x}, {y}: not typing");
            assert_eq!(at(&cfg(), true, x, y), 1, "{x}, {y}: normal");
        }
    }

    #[test]
    fn a_hand_resting_at_the_edge_is_a_palm_from_the_first_key_until_it_lifts() {
        let mut tr = ContactTracker::new();
        let cfg = strict();
        assert_eq!(tr.update(&frame(0, &[down(1, 1.0, 30.0)]), &cfg).count, 1);
        tr.set_typing(true);
        assert_eq!(tr.update(&frame(8, &[mv(1, 1.0, 30.0)]), &cfg).count, 0);
        tr.set_typing(false);
        assert_eq!(tr.update(&frame(16, &[mv(1, 20.0, 30.0)]), &cfg).count, 0);
        tr.update(&frame(24, &[]), &cfg);
        assert_eq!(tr.update(&frame(32, &[down(1, 1.0, 30.0)]), &cfg).count, 1);
    }

    #[test]
    fn a_finger_that_came_to_the_edge_from_the_middle_stays_a_finger() {
        let mut tr = ContactTracker::new();
        let cfg = strict();
        tr.update(&frame(0, &[down(1, 10.0, 30.0)]), &cfg);
        tr.set_typing(true);
        for i in 1..=5 {
            let s = tr.update(&frame(8 * i, &[mv(1, 10.0 - 1.8 * i as f32, 30.0)]), &cfg);
            assert_eq!(s.count, 1);
        }
    }

    #[test]
    fn palm_turning_into_finger_reanchors_without_jump_and_restarts_lifetime() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            ..down(5, 20.0, 20.0)
        };
        tr.update(&frame(0, &[palm]), &cfg);
        // Confidence returns 40 ms later, at a far-away position.
        let s = tr.update(&frame(40, &[mv(5, 80.0, 30.0)]), &cfg);
        let c = find(s, 5);
        assert_eq!(s.count, 1);
        assert!(
            s.ids_changed,
            "a palm becoming a finger is a membership change"
        );
        assert_eq!(c.down_at, Micros::from_ms(40));
        assert_eq!(c.start_pos, Vec2::new(80.0, 30.0));
        assert_eq!(c.prev_pos, c.pos, "the jump is not motion");
        assert_eq!(c.velocity, Vec2::ZERO);
        assert_eq!(c.total_travel_mm, 0.0);
        assert!(!c.settled, "re-confirmed contact is quarantined again");
        assert_eq!(s.centroid_delta, Vec2::ZERO);
    }

    #[test]
    fn lowest_contact_in_thumb_zone_is_thumb_with_four_contacts() {
        let cfg = cfg();
        assert_eq!(cfg.pad_size_mm.y, 65.0);
        assert_eq!(cfg.thumb_zone_mm, 15.0);
        let mut tr = ContactTracker::new();
        // Lowest contact is 5 mm from the bottom edge (y = 65).
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 3, "the resting thumb is not a finger");
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        for id in 1..=3 {
            assert_eq!(find(s, id).class, ContactClass::Finger);
        }
    }

    #[test]
    fn resting_thumb_is_excluded_from_fingers_but_still_touching() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 3);
        assert_eq!(s.touching().count(), 4, "the thumb still touches the pad");
        assert_eq!(s.fingers().count(), 3);
        assert!(s.fingers().all(|c| c.class == ContactClass::Finger));
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
    }

    #[test]
    fn thumb_landing_on_three_fingers_keeps_origin_and_finger_ids() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let three = [
            down(1, 10.0, 20.0),
            down(2, 30.0, 30.0),
            down(3, 50.0, 40.0),
        ];
        let s = tr.update(&frame(0, &three), &cfg);
        assert_eq!(s.session_max_count, 3);
        let s = tr.update(
            &frame(
                8,
                &[
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 3, "a thumb does not make a fourth finger");
        assert_eq!(s.session_max_count, 3, "the origin stays three");
        assert!(
            !s.ids_changed,
            "the thumb is not a finger membership change"
        );
    }

    #[test]
    fn thumb_does_not_move_the_finger_centroid_or_delta() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        // Fingers rest; the thumb wobbles 1 mm per frame.
        let s = tr.update(
            &frame(
                8,
                &[
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(3, 50.0, 40.0),
                    mv(4, 71.0, 60.0),
                ],
            ),
            &cfg,
        );
        approx_v(s.centroid, Vec2::new(30.0, 30.0));
        approx_v(s.centroid_delta, Vec2::ZERO);
        assert!(!s.ids_changed);
    }

    #[test]
    fn lowest_contact_outside_thumb_zone_is_not_thumb() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // Lowest contact is 25 mm from the bottom edge.
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 30.0),
                    down(4, 70.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    #[test]
    fn three_contacts_level_at_the_bottom_are_fingers() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // The lowest is 13 mm from the bottom edge (in the zone) but only 6 mm below the next.
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 46.0),
                    down(3, 50.0, 52.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 3);
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    /// Three contacts for `frames` frames: the lowest (id 3) moves by `thumb_v` and the other
    /// two by `others_v` per frame (mm).
    fn run_three(thumb_v: Vec2, others_v: Vec2, frames: u64) -> TouchState {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let mut p = [
            Vec2::new(10.0, 20.0),
            Vec2::new(30.0, 30.0),
            Vec2::new(50.0, 60.0),
        ];
        tr.update(
            &frame(
                0,
                &[
                    down(1, p[0].x, p[0].y),
                    down(2, p[1].x, p[1].y),
                    down(3, p[2].x, p[2].y),
                ],
            ),
            &cfg,
        );
        let mut last = TouchState::default();
        for i in 1..=frames {
            p[0] += others_v;
            p[1] += others_v;
            p[2] += thumb_v;
            let s = tr.update(
                &frame(
                    i * 8,
                    &[
                        mv(1, p[0].x, p[0].y),
                        mv(2, p[1].x, p[1].y),
                        mv(3, p[2].x, p[2].y),
                    ],
                ),
                &cfg,
            );
            last = s.clone();
        }
        last
    }

    #[test]
    fn three_contacts_with_lowest_moving_against_others_is_thumb() {
        // Thumb moves up (-y) while the other two move down (+y).
        let s = run_three(Vec2::new(0.0, -0.5), Vec2::new(0.0, 0.5), 10);
        assert_eq!(find(&s, 3).class, ContactClass::Thumb);
        assert_eq!(find(&s, 1).class, ContactClass::Finger);
    }

    #[test]
    fn three_contacts_moving_together_do_not_make_a_thumb() {
        let s = run_three(Vec2::new(0.0, 0.5), Vec2::new(0.0, 0.5), 10);
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    #[test]
    fn still_lowest_contact_with_two_fingers_is_a_resting_thumb() {
        // The fingers move up; the lowest rests. It is a thumb, not a pinch, and it never moves.
        let s = run_three(Vec2::ZERO, Vec2::new(0.0, -0.5), 10);
        assert_eq!(find(&s, 3).class, ContactClass::Thumb);
        assert_eq!(find(&s, 1).class, ContactClass::Finger);
        assert_eq!(find(&s, 2).class, ContactClass::Finger);
        assert_eq!(s.count, 2);
    }

    /// Four contacts: three fingers at (10,20), (30,30), (50,40) and a lowest at `thumb`.
    fn quad_downs(thumb: (f32, f32)) -> [Contact; 4] {
        [
            down(1, 10.0, 20.0),
            down(2, 30.0, 30.0),
            down(3, 50.0, 40.0),
            down(4, thumb.0, thumb.1),
        ]
    }

    #[test]
    fn four_fingers_landing_level_inside_the_zone_are_all_fingers() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // The lowest is 13 mm from the bottom (in the zone) but only 2 mm below the next one.
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 30.0),
                    down(2, 30.0, 40.0),
                    down(3, 50.0, 50.0),
                    down(4, 70.0, 52.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 4, "a level fourth finger is a finger");
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    #[test]
    fn gap_of_exactly_thumb_min_gap_is_a_thumb() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // The lowest is exactly THUMB_MIN_GAP_MM (10 mm) below the lowest of the others.
        let s = tr.update(&frame(0, &quad_downs((70.0, 60.0))), &cfg);
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
    }

    #[test]
    fn resting_thumb_needs_at_least_two_other_fingers() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // One other finger, 40 mm above the lowest contact, which sits in the zone.
        let s = tr.update(&frame(0, &[down(1, 10.0, 20.0), down(2, 70.0, 60.0)]), &cfg);
        assert_eq!(s.count, 2);
        assert!(s.contacts.iter().all(|c| c.class == ContactClass::Finger));
    }

    #[test]
    fn thumb_resting_before_the_hand_lands_is_latched() {
        // Review SEM-02: the thumb lands alone and settles (40 ms) before three fingers land
        // above it. It is still, and every other finger is landing now: a resting thumb.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(4, 70.0, 60.0)]), &cfg);
        tr.update(&frame(40, &[mv(4, 70.0, 60.0)]), &cfg);
        let s = tr.update(
            &frame(
                48,
                &[
                    mv(4, 70.0, 60.0),
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
        assert_eq!(s.session_max_count, 3, "the hand starts a new touch");
        assert!(s.thumb_pending);
    }

    #[test]
    fn settled_contact_that_moved_is_not_latched_when_the_hand_lands() {
        // A finger that has been moving (pointer) is not a resting thumb when others land.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(4, 70.0, 60.0)]), &cfg);
        tr.update(&frame(40, &[mv(4, 75.0, 60.0)]), &cfg);
        let s = tr.update(
            &frame(
                48,
                &[
                    mv(4, 75.0, 60.0),
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 4);
    }

    #[test]
    fn thumb_lands_before_two_fingers_then_a_third() {
        // Staggered 2 + 1 after a resting thumb: latched when the first two land.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(4, 70.0, 60.0)]), &cfg);
        tr.update(&frame(48, &[mv(4, 70.0, 60.0)]), &cfg);
        tr.update(
            &frame(
                56,
                &[mv(4, 70.0, 60.0), down(1, 10.0, 20.0), down(2, 30.0, 30.0)],
            ),
            &cfg,
        );
        let s = tr.update(
            &frame(
                64,
                &[
                    mv(4, 70.0, 60.0),
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
        assert_eq!(s.session_max_count, 3);
    }

    #[test]
    fn thumb_left_from_the_previous_touch_is_judged_again() {
        // A touch with a resting thumb; the fingers lift, the thumb stays; a new
        // three-finger hand lands above it. The thumb is judged again as the hand joins it, and
        // the new touch latches it as a resting thumb.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(4, 70.0, 60.0)]), &cfg);
        tr.update(&frame(48, &[mv(4, 70.0, 60.0)]), &cfg);
        tr.update(
            &frame(
                56,
                &[
                    mv(4, 70.0, 60.0),
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        // The hand lifts.
        tr.update(&frame(200, &[mv(4, 70.0, 60.0)]), &cfg);
        let s = tr.update(&frame(300, &[mv(4, 70.0, 60.0)]), &cfg);
        assert_eq!(
            s.count, 0,
            "the thumb left behind is not a finger: the touch has ended"
        );
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        let s = tr.update(
            &frame(
                308,
                &[
                    mv(4, 70.0, 60.0),
                    down(5, 10.0, 20.0),
                    down(6, 30.0, 30.0),
                    down(7, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
        assert_eq!(s.session_max_count, 3, "a new touch, not the old session");
    }

    #[test]
    fn thumb_left_behind_is_a_finger_when_one_finger_joins_it() {
        // The thumb from the last touch is judged again when a contact joins it. One finger is
        // not a hand to rest under, so both are fingers: a two-finger touch.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(4, 70.0, 60.0)]), &cfg);
        tr.update(&frame(48, &[mv(4, 70.0, 60.0)]), &cfg);
        let hand = [
            mv(4, 70.0, 60.0),
            down(1, 10.0, 20.0),
            down(2, 30.0, 30.0),
            down(3, 50.0, 40.0),
        ];
        let s = tr.update(&frame(56, &hand), &cfg);
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        let s = tr.update(&frame(200, &[mv(4, 70.0, 60.0)]), &cfg);
        assert_eq!(s.count, 0);
        let s = tr.update(&frame(300, &[mv(4, 70.0, 60.0), down(8, 30.0, 30.0)]), &cfg);
        assert_eq!(find(s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 2);
        assert_eq!(s.session_max_count, 2);
    }

    /// Three fingers at (10,35), (30,45), (50,52) and a thumb at (70,58): in the thumb zone but
    /// less than `THUMB_MIN_GAP_MM` below the fingers, so it is not latched as a resting thumb on
    /// landing. For `frames` frames the thumb moves by `thumb_v` and the fingers by `fingers_v`
    /// per 8 ms frame. Returns the tracker, the thumb's last position, the last frame time (ms)
    /// and the last state.
    fn pinch(
        thumb_v: Vec2,
        fingers_v: Vec2,
        frames: u64,
    ) -> (ContactTracker, Vec2, u64, TouchState) {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let mut f = [
            Vec2::new(10.0, 35.0),
            Vec2::new(30.0, 45.0),
            Vec2::new(50.0, 52.0),
        ];
        let mut th = Vec2::new(70.0, 58.0);
        tr.update(
            &frame(
                0,
                &[
                    down(1, f[0].x, f[0].y),
                    down(2, f[1].x, f[1].y),
                    down(3, f[2].x, f[2].y),
                    down(4, th.x, th.y),
                ],
            ),
            &cfg,
        );
        let mut last = TouchState::default();
        for i in 1..=frames {
            for p in &mut f {
                *p += fingers_v;
            }
            th += thumb_v;
            last = tr
                .update(
                    &frame(
                        i * 8,
                        &[
                            mv(1, f[0].x, f[0].y),
                            mv(2, f[1].x, f[1].y),
                            mv(3, f[2].x, f[2].y),
                            mv(4, th.x, th.y),
                        ],
                    ),
                    &cfg,
                )
                .clone();
        }
        (tr, th, frames * 8, last)
    }

    #[test]
    fn pinch_thumb_left_down_is_still_a_thumb_when_the_hand_lands_again() {
        // Review F-1: a pinch thumb stays down after the fingers lift; a hand lands again above
        // it within the cooldown. The thumb moved during the pinch, but it has been still since
        // it was left alone, so it is judged as a resting thumb from there, not as a fourth
        // finger.
        let cfg = cfg();
        let (mut tr, th, t, s) = pinch(Vec2::new(0.3, 0.0), Vec2::new(-0.3, 0.0), 10);
        assert_eq!(find(&s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
        tr.update(
            &frame(
                t + 8,
                &[
                    up(1, 7.0, 35.0),
                    up(2, 27.0, 45.0),
                    up(3, 47.0, 52.0),
                    mv(4, th.x, th.y),
                ],
            ),
            &cfg,
        );
        for k in 2..=12 {
            tr.update(&frame(t + 8 * k, &[mv(4, th.x, th.y)]), &cfg);
        }
        let hand = |id0: u32| {
            [
                mv(4, th.x, th.y),
                down(id0, 10.0, 20.0),
                down(id0 + 1, 30.0, 30.0),
                down(id0 + 2, 50.0, 38.0),
            ]
        };
        let s = tr.update(&frame(t + 104, &hand(5)), &cfg);
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3, "three fingers and a thumb, not four fingers");
        assert_eq!(s.session_max_count, 3);
    }

    #[test]
    fn pinch_thumb_that_moves_while_alone_is_judged_from_where_it_was_left() {
        // The left-behind thumb slides on its own before the hand lands: it is pointing, not
        // resting, so it is a finger in the new touch.
        let cfg = cfg();
        let (mut tr, th, t, _) = pinch(Vec2::new(0.3, 0.0), Vec2::new(-0.3, 0.0), 10);
        tr.update(
            &frame(
                t + 8,
                &[
                    up(1, 7.0, 35.0),
                    up(2, 27.0, 45.0),
                    up(3, 47.0, 52.0),
                    mv(4, th.x, th.y),
                ],
            ),
            &cfg,
        );
        let moved = th + Vec2::new(5.0, 0.0);
        tr.update(&frame(t + 60, &[mv(4, moved.x, moved.y)]), &cfg);
        let s = tr.update(
            &frame(
                t + 68,
                &[
                    mv(4, moved.x, moved.y),
                    down(5, 10.0, 20.0),
                    down(6, 30.0, 30.0),
                    down(7, 50.0, 38.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 4);
    }

    #[test]
    fn slow_pinch_latches_the_thumb_once_it_has_travelled() {
        // Review F-2: 0.1 mm per 8 ms frame is 12.5 mm/s, below PINCH_MIN_SPEED on every
        // frame. Once the thumb and the fingers have each moved PINCH_MIN_TRAVEL_MM against each
        // other, the thumb is latched, and stays latched.
        let step = 0.1;
        let frames_to_travel = (PINCH_MIN_TRAVEL_MM / step).ceil() as u64;
        let (_, _, _, early) = pinch(Vec2::new(step, 0.0), Vec2::new(-step, 0.0), 5);
        assert_eq!(find(&early, 4).class, ContactClass::Finger, "not yet");
        let (_, _, _, s) = pinch(
            Vec2::new(step, 0.0),
            Vec2::new(-step, 0.0),
            frames_to_travel + 1,
        );
        assert_eq!(find(&s, 4).class, ContactClass::Thumb);
        assert_eq!(s.count, 3);
        let (_, _, _, later) = pinch(Vec2::new(step, 0.0), Vec2::new(-step, 0.0), 60);
        assert_eq!(find(&later, 4).class, ContactClass::Thumb);
    }

    #[test]
    fn slow_four_finger_swipe_never_latches_a_thumb() {
        // Moving together, however far, is a swipe: the lowest contact stays a finger.
        let (_, _, _, s) = pinch(Vec2::new(-0.1, 0.0), Vec2::new(-0.1, 0.0), 60);
        assert_eq!(find(&s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 4);
    }

    #[test]
    fn resting_thumb_is_a_finger_once_it_moves_with_the_others() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let mut x = [10.0_f32, 30.0, 50.0, 70.0];
        let y = [20.0_f32, 30.0, 40.0, 60.0];
        let contacts_at = |x: &[f32; 4], phase_down: bool| -> Vec<Contact> {
            (0..4)
                .map(|i| {
                    let id = i as u32 + 1;
                    if phase_down {
                        down(id, x[i], y[i])
                    } else {
                        mv(id, x[i], y[i])
                    }
                })
                .collect()
        };
        tr.update(&frame(0, &contacts_at(&x, true)), &cfg);
        // All four slide right together at 0.5 mm per report. Until the thumb crosses
        // THUMB_PROMOTE_MM it counts as a thumb.
        let mut promoted_at = None;
        for k in 1..=6u64 {
            for v in &mut x {
                *v += 0.5;
            }
            let s = tr.update(&frame(k * 8, &contacts_at(&x, false)), &cfg);
            if promoted_at.is_none() {
                if find(s, 4).class == ContactClass::Finger {
                    promoted_at = Some(k);
                    assert!(s.ids_changed, "promotion is a membership change");
                    assert_eq!(s.count, 4);
                } else {
                    assert_eq!(s.count, 3, "still a resting thumb at report {k}");
                    assert!(!s.ids_changed);
                }
            }
        }
        assert!(
            promoted_at.is_some(),
            "the swipe promotes the fourth contact"
        );
    }

    #[test]
    fn promoted_contact_is_never_demoted_back_to_thumb() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let mut x = [10.0_f32, 30.0, 50.0, 70.0];
        let y = [20.0_f32, 30.0, 40.0, 60.0];
        let at = |x: &[f32; 4]| -> Vec<Contact> {
            (0..4).map(|i| mv(i as u32 + 1, x[i], y[i])).collect()
        };
        tr.update(&frame(0, &quad_downs((70.0, 60.0))), &cfg);
        for k in 1..=6u64 {
            for v in &mut x {
                *v += 0.5;
            }
            tr.update(&frame(k * 8, &at(&x)), &cfg);
        }
        // Now the promoted contact returns to where it landed, and the others stay put.
        let mut last = TouchState::default();
        for k in 7..=12u64 {
            // 73 mm after six 0.5 mm steps; back to the landing point (70 mm) by report 12.
            x[3] = 73.0 - (k - 6) as f32 * 0.5;
            last = tr.update(&frame(k * 8, &at(&x)), &cfg).clone();
            assert_eq!(find(&last, 4).class, ContactClass::Finger, "report {k}");
            assert_eq!(last.count, 4);
            assert!(!last.ids_changed, "no membership change on the way back");
        }
        assert!(find(&last, 4).total_travel_mm > 0.0);
    }

    #[test]
    fn thumb_jitter_below_promote_threshold_never_changes_membership() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &quad_downs((70.0, 60.0))), &cfg);
        // The thumb wobbles 0.3 mm either side of its landing point for 100 reports. Its path
        // length is large, its net displacement never exceeds the threshold.
        let mut last = TouchState::default();
        for i in 1..=100u64 {
            let jitter = if i % 2 == 0 { 0.3 } else { -0.3 };
            let s = tr.update(
                &frame(
                    i * 8,
                    &[
                        mv(1, 10.0, 20.0),
                        mv(2, 30.0, 30.0),
                        mv(3, 50.0, 40.0),
                        mv(4, 70.0 + jitter, 60.0),
                    ],
                ),
                &cfg,
            );
            assert!(!s.ids_changed, "jitter flickered membership at report {i}");
            assert_eq!(s.count, 3);
            last = s.clone();
        }
        let thumb = find(&last, 4);
        assert_eq!(thumb.class, ContactClass::Thumb);
        assert!(thumb.total_travel_mm > 10.0, "the path is long");
    }

    #[test]
    fn pinch_thumb_moving_against_the_fingers_is_never_promoted() {
        // The thumb moves up 10 mm while the fingers move down 10 mm: a pinch.
        let s = run_three(Vec2::new(0.0, -0.5), Vec2::new(0.0, 0.5), 20);
        assert_eq!(find(&s, 3).class, ContactClass::Thumb);
        assert_eq!(s.count, 2);
    }

    #[test]
    fn promotion_waits_until_the_fingers_move_too() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &quad_downs((70.0, 60.0))), &cfg);
        // The thumb alone slides 2 mm while the fingers stay still: still a thumb.
        let mut x4 = 70.0_f32;
        for k in 1..=4u64 {
            x4 += 0.5;
            let s = tr.update(
                &frame(
                    k * 8,
                    &[
                        mv(1, 10.0, 20.0),
                        mv(2, 30.0, 30.0),
                        mv(3, 50.0, 40.0),
                        mv(4, x4, 60.0),
                    ],
                ),
                &cfg,
            );
            assert_eq!(find(s, 4).class, ContactClass::Thumb, "report {k}");
        }
        // Then the three fingers slide right with it, and the fourth is promoted.
        let mut x = [10.0_f32, 30.0, 50.0];
        let mut promoted = false;
        for k in 5..=12u64 {
            for v in &mut x {
                *v += 0.5;
            }
            let s = tr.update(
                &frame(
                    k * 8,
                    &[
                        mv(1, x[0], 20.0),
                        mv(2, x[1], 30.0),
                        mv(3, x[2], 40.0),
                        mv(4, x4, 60.0),
                    ],
                ),
                &cfg,
            );
            promoted |= find(s, 4).class == ContactClass::Finger;
        }
        assert!(promoted, "a thumb that moves with the hand is promoted");
    }

    #[test]
    fn thumb_latch_is_per_lifetime() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &quad_downs((70.0, 60.0))), &cfg);
        tr.update(
            &frame(
                8,
                &[
                    up(4, 70.0, 60.0),
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(3, 50.0, 40.0),
                ],
            ),
            &cfg,
        );
        // Contact id 4 lands again, level with the fingers: a new lifetime, not a thumb.
        let s = tr.update(
            &frame(
                16,
                &[
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(3, 50.0, 40.0),
                    down(4, 70.0, 40.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(find(s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 4);
    }

    #[test]
    fn promote_threshold_is_below_drag_start_across_the_configurable_range() {
        // mp-config clamps `dragging.start_distance_mm` to 0.5..=10.0. Every step of that range
        // (0.05 mm apart, endpoints included) must keep the invariant, and must survive
        // `normalize` unchanged so it is a value a user can actually set.
        for i in 10..=200u32 {
            let start = i as f32 / 20.0;
            let mut s = Settings::default();
            s.dragging.start_distance_mm = start;
            mp_config::normalize(&mut s);
            assert_eq!(
                s.dragging.start_distance_mm, start,
                "{start} mm is configurable"
            );

            let mut c = cfg();
            c.drag_start_mm = s.dragging.start_distance_mm;
            let promote = promote_threshold_mm(&c);
            assert!(
                promote <= PROMOTE_DRAG_START_FRACTION * start,
                "drag start {start} mm: promotion at {promote} mm is not half of it"
            );
            assert!(
                promote < start,
                "drag start {start} mm: a four-finger swipe must promote its fourth contact \
                 before a three-finger drag arms"
            );
        }
    }

    #[test]
    fn promote_threshold_is_the_ceiling_at_the_default_drag_start() {
        assert_eq!(promote_threshold_mm(&cfg()), THUMB_PROMOTE_MM);
    }

    #[test]
    fn non_finite_drag_start_keeps_the_promote_ceiling() {
        let mut c = cfg();
        for bad in [f32::NAN, f32::INFINITY] {
            c.drag_start_mm = bad;
            assert_eq!(
                promote_threshold_mm(&c),
                THUMB_PROMOTE_MM,
                "drag start {bad}"
            );
        }
    }

    #[test]
    fn small_drag_start_promotes_a_resting_thumb_before_a_drag_could_arm() {
        let mut c = cfg();
        c.drag_start_mm = 0.5;
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &quad_downs((70.0, 60.0))), &c);
        // All four slide right 0.3 mm per report. A three-finger drag arms at 0.5 mm of travel,
        // so the fourth contact must be a finger by then. At 0.3 mm it is past the 0.25 mm
        // threshold for a 0.5 mm drag start, but still short of the 1 mm ceiling.
        let mut x = [10.0_f32, 30.0, 50.0, 70.0];
        for v in &mut x {
            *v += 0.3;
        }
        let s = tr.update(
            &frame(
                8,
                &[
                    mv(1, x[0], 20.0),
                    mv(2, x[1], 30.0),
                    mv(3, x[2], 40.0),
                    mv(4, x[3], 60.0),
                ],
            ),
            &c,
        );
        assert_eq!(find(s, 4).class, ContactClass::Finger);
        assert_eq!(s.count, 4);
        assert!(s.ids_changed, "promotion is a membership change");
    }

    #[test]
    fn ids_changed_tracks_membership_of_touching_fingers() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[down(1, 10.0, 10.0), down(2, 30.0, 10.0)]), &cfg);
        assert!(s.ids_changed);
        let s = tr.update(&frame(8, &[mv(1, 10.0, 10.0), mv(2, 30.0, 10.0)]), &cfg);
        assert!(!s.ids_changed);
        let s = tr.update(&frame(16, &[up(1, 10.0, 10.0), mv(2, 30.0, 10.0)]), &cfg);
        assert!(s.ids_changed, "the lift frame changes the touching set");
        let s = tr.update(&frame(24, &[mv(2, 30.0, 10.0)]), &cfg);
        assert!(!s.ids_changed);
        let s = tr.update(&frame(32, &[down(4, 50.0, 10.0), mv(2, 30.0, 10.0)]), &cfg);
        assert!(s.ids_changed);
    }

    #[test]
    fn session_max_count_keeps_largest_count_until_new_touch() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        assert_eq!(s.session_max_count, 1);
        tr.update(&frame(8, &[down(2, 30.0, 10.0), mv(1, 10.0, 10.0)]), &cfg);
        let s = tr.update(
            &frame(
                16,
                &[down(3, 50.0, 10.0), mv(1, 10.0, 10.0), mv(2, 30.0, 10.0)],
            ),
            &cfg,
        );
        assert_eq!(s.session_max_count, 3);
        let s = tr.update(&frame(24, &[mv(1, 10.0, 10.0), mv(2, 30.0, 10.0)]), &cfg);
        assert_eq!(
            s.session_max_count, 3,
            "dropping fingers keeps the session maximum"
        );
        let s = tr.update(&frame(32, &[up(1, 10.0, 10.0), up(2, 30.0, 10.0)]), &cfg);
        assert_eq!(s.count, 0);
        assert_eq!(
            s.session_max_count, 3,
            "release frame still reports the gesture's count"
        );
        let s = tr.update(&frame(40, &[]), &cfg);
        assert_eq!(s.session_max_count, 3);
        let s = tr.update(&frame(48, &[down(9, 10.0, 10.0)]), &cfg);
        assert_eq!(s.session_max_count, 1, "a new touch restarts the session");
    }

    #[test]
    fn centroid_and_spread_use_touching_non_palm_contacts() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            ..down(3, 90.0, 60.0)
        };
        let s = tr.update(
            &frame(0, &[down(1, 10.0, 10.0), down(2, 20.0, 10.0), palm]),
            &cfg,
        );
        approx_v(s.centroid, Vec2::new(15.0, 10.0));
        approx(s.spread_mm, 5.0);
    }

    #[test]
    fn single_contact_has_zero_spread_and_centroid_at_itself() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[down(1, 12.0, 34.0)]), &cfg);
        approx_v(s.centroid, Vec2::new(12.0, 34.0));
        assert_eq!(s.spread_mm, 0.0);
        assert_eq!(s.centroid_delta, Vec2::ZERO, "no previous frame");
    }

    #[test]
    fn centroid_delta_uses_common_contacts_and_ignores_landing_fingers() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0), down(2, 20.0, 10.0)]), &cfg);
        let s = tr.update(&frame(8, &[mv(1, 12.0, 10.0), mv(2, 22.0, 10.0)]), &cfg);
        approx_v(s.centroid_delta, Vec2::new(2.0, 0.0));
        // A third finger lands far away; the delta of the common pair is unchanged.
        let s = tr.update(
            &frame(
                16,
                &[mv(1, 14.0, 10.0), mv(2, 24.0, 10.0), down(3, 80.0, 30.0)],
            ),
            &cfg,
        );
        approx_v(s.centroid_delta, Vec2::new(2.0, 0.0));
        // Contact 1 lifts. Common contacts are now 2 (moved 2 mm) and 3 (still): mean 1 mm.
        let s = tr.update(
            &frame(
                24,
                &[up(1, 14.0, 10.0), mv(2, 26.0, 10.0), mv(3, 80.0, 30.0)],
            ),
            &cfg,
        );
        approx_v(s.centroid_delta, Vec2::new(1.0, 0.0));
    }

    #[test]
    fn centroid_delta_is_zero_when_no_contact_carries_over() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        let s = tr.update(&frame(8, &[up(1, 10.0, 10.0)]), &cfg);
        assert_eq!(s.centroid_delta, Vec2::ZERO);
        let s = tr.update(&frame(16, &[down(2, 60.0, 60.0)]), &cfg);
        assert_eq!(s.centroid_delta, Vec2::ZERO);
    }

    #[test]
    fn duplicate_ids_in_one_frame_keep_the_first() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[down(1, 10.0, 10.0), down(1, 50.0, 50.0)]), &cfg);
        assert_eq!(s.count, 1);
        assert_eq!(find(s, 1).pos, Vec2::new(10.0, 10.0));
        let s = tr.update(&frame(8, &[mv(1, 11.0, 10.0), up(1, 60.0, 60.0)]), &cfg);
        assert_eq!(
            find(s, 1).pos,
            Vec2::new(11.0, 10.0),
            "a later Up with the same id is ignored"
        );
        assert!(!find(s, 1).lifted);
    }

    #[test]
    fn non_finite_position_holds_previous_position() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        tr.update(&frame(8, &[mv(1, 10.5, 10.0)]), &cfg);
        let s = tr.update(&frame(16, &[mv(1, f32::NAN, 10.0)]), &cfg);
        let c = find(s, 1);
        assert_eq!(c.pos, Vec2::new(10.5, 10.0));
        assert!(c.velocity.x.is_finite() && c.velocity.y.is_finite());
        assert!(!c.lifted);
        let s = tr.update(&frame(24, &[mv(1, f32::INFINITY, f32::INFINITY)]), &cfg);
        assert_eq!(find(s, 1).pos, Vec2::new(10.5, 10.0));
    }

    #[test]
    fn out_of_range_position_is_rejected_and_new_contact_is_dropped() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(
            &frame(0, &[down(1, 1.0e7, 10.0), down(2, 10.0, 10.0)]),
            &cfg,
        );
        assert_eq!(
            s.count, 1,
            "an unanchored contact with a corrupt position is dropped"
        );
        assert_eq!(s.contacts[0].id, 2);
    }

    #[test]
    fn non_finite_size_is_treated_as_unreported() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let c = Contact {
            size: Some(Vec2::new(f32::NAN, f32::NAN)),
            ..down(1, 10.0, 10.0)
        };
        let s = tr.update(&frame(0, &[c]), &cfg);
        assert_eq!(s.count, 1);
    }

    #[test]
    fn non_monotonic_time_gives_zero_dt_and_finite_velocity() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame_us(100_000, &[down(1, 10.0, 10.0)]), &cfg);
        tr.update(&frame_us(108_000, &[mv(1, 10.8, 10.0)]), &cfg);
        let s = tr.update(&frame_us(50_000, &[mv(1, 11.6, 10.0)]), &cfg);
        assert_eq!(s.dt, Micros::ZERO);
        assert!(find(s, 1).velocity.x.is_finite());
        // Still behind the latest time seen: zero, not 8 ms from the regressed timestamp.
        let s = tr.update(&frame_us(58_000, &[mv(1, 12.4, 10.0)]), &cfg);
        assert_eq!(s.dt, Micros::ZERO);
        // Measured from the latest time seen once the clock passes it.
        let s = tr.update(&frame_us(116_000, &[mv(1, 13.2, 10.0)]), &cfg);
        assert_eq!(s.dt, Micros::from_ms(8));
    }

    #[test]
    fn dt_is_zero_on_first_frame_then_frame_interval() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(20, &[down(1, 1.0, 1.0)]), &cfg);
        assert_eq!(s.dt, Micros::ZERO);
        assert_eq!(s.t, Micros::from_ms(20));
        let s = tr.update(&frame(28, &[mv(1, 1.0, 1.0)]), &cfg);
        assert_eq!(s.dt, Micros::from_ms(8));
    }

    #[test]
    fn button_is_passed_through() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let mut f = frame(0, &[]);
        f.button = true;
        assert!(tr.update(&f, &cfg).button);
        assert!(!tr.update(&frame(8, &[]), &cfg).button);
    }

    #[test]
    fn empty_frames_produce_empty_state() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let s = tr.update(&frame(0, &[]), &cfg);
        assert_eq!(s.count, 0);
        assert!(s.contacts.is_empty());
        assert!(!s.ids_changed);
        assert_eq!(s.centroid, Vec2::ZERO);
        assert_eq!(s.spread_mm, 0.0);
    }

    #[test]
    fn ten_contacts_churn_without_reallocating() {
        // Ten fingers move, lift together, and land again with fresh ids, repeatedly. Each
        // frame carries at most MAX_CONTACTS entries, so lifts and landings go in separate frames.
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let slot_cap = tr.slots.capacity();
        let snap_cap = tr.snapshot.contacts.capacity();
        let x = |i: usize| 5.0 + i as f32 * 9.0;
        let mut next_id = 0u32;
        let mut ids: Vec<u32> = (0..10)
            .map(|_| {
                next_id += 1;
                next_id - 1
            })
            .collect();
        let land = |ids: &[u32]| -> Vec<Contact> {
            ids.iter()
                .enumerate()
                .map(|(i, id)| down(*id, x(i), 30.0))
                .collect()
        };
        tr.update(&frame(0, &land(&ids)), &cfg);
        for step in 1..=300u64 {
            let t = step * 8;
            let contacts: Vec<Contact> = match step % 10 {
                0 => ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| up(*id, x(i), 30.0))
                    .collect(),
                1 if step > 1 => {
                    ids = (0..10)
                        .map(|_| {
                            next_id += 1;
                            next_id - 1
                        })
                        .collect();
                    land(&ids)
                }
                _ => ids
                    .iter()
                    .enumerate()
                    .map(|(i, id)| mv(*id, x(i), 30.0 + step as f32 * 0.01))
                    .collect(),
            };
            let s = tr.update(&frame(t, &contacts), &cfg);
            assert!(s.count <= 10);
        }
        assert_eq!(tr.slots.capacity(), slot_cap, "slot storage must not grow");
        assert_eq!(
            tr.snapshot.contacts.capacity(),
            snap_cap,
            "snapshot storage must not grow"
        );
    }

    #[test]
    fn reset_clears_state_and_next_frame_reports_membership_change() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0), down(2, 20.0, 10.0)]), &cfg);
        tr.update(&frame(8, &[mv(1, 10.0, 10.0), mv(2, 20.0, 10.0)]), &cfg);
        tr.reset();
        let s = tr.update(&frame(16, &[mv(1, 10.0, 10.0), mv(2, 20.0, 10.0)]), &cfg);
        assert!(s.ids_changed);
        assert_eq!(s.session_max_count, 2);
        assert_eq!(s.dt, Micros::ZERO, "no previous frame after reset");
        tr.reset();
        let s = tr.update(&frame(24, &[]), &cfg);
        assert_eq!(s.session_max_count, 0);
    }

    #[test]
    fn longest_settled_delta_ignores_unsettled_contacts() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &cfg);
        let s = tr.update(&frame(8, &[down(2, 30.0, 10.0), mv(1, 10.5, 10.0)]), &cfg);
        // Contact 1 moved, but neither contact has settled yet.
        assert!(!find(s, 2).settled);
        assert!(!find(s, 1).settled);
        approx_v(s.longest_settled_delta(), Vec2::ZERO);
        // Contact 1 settles at 40 ms and is still; contact 2 settles and moves 4 mm.
        let s = tr.update(&frame(48, &[mv(1, 10.5, 10.0), mv(2, 34.0, 10.0)]), &cfg);
        assert!(find(s, 2).settled);
        approx_v(s.longest_settled_delta(), Vec2::new(4.0, 0.0));
    }

    #[test]
    fn duplicate_id_first_occurrence_wins_even_when_it_is_dropped() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        // The first id 4 has a corrupt position and is dropped. The second must not revive it.
        let s = tr.update(
            &frame(0, &[down(4, 1.0e7, 10.0), down(4, 10.0, 10.0)]),
            &cfg,
        );
        assert!(
            s.contacts.is_empty(),
            "a dropped first occurrence still claims its id"
        );
        assert_eq!(s.count, 0);
        // An Up followed by a Down for an unknown id in one frame: the Up wins.
        let s = tr.update(&frame(8, &[up(5, 10.0, 10.0), down(5, 20.0, 20.0)]), &cfg);
        assert!(
            s.contacts.is_empty(),
            "the Up is the first occurrence, so nothing is created"
        );
        assert_eq!(s.count, 0);
    }

    #[test]
    fn thumb_is_the_lowest_non_palm_contact_even_when_a_palm_is_lower() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            ..down(5, 90.0, 64.0)
        };
        let s = tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                    palm,
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 3, "the thumb is not a finger");
        assert_eq!(
            find(s, 4).class,
            ContactClass::Thumb,
            "the palm at y = 64 mm must not shadow the lowest finger"
        );
    }

    #[test]
    fn thumb_latch_survives_a_finger_lifting() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(
            &frame(
                0,
                &[
                    down(1, 10.0, 20.0),
                    down(2, 30.0, 30.0),
                    down(3, 50.0, 40.0),
                    down(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        let s = tr.update(
            &frame(
                8,
                &[
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(3, 50.0, 40.0),
                    mv(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(
            find(s, 4).class,
            ContactClass::Thumb,
            "four contacts: resting thumb"
        );
        // Finger 3 lifts. The latch holds: the thumb does not become a finger, and the two
        // remaining fingers are the whole count.
        let s = tr.update(
            &frame(
                16,
                &[
                    up(3, 50.0, 40.0),
                    mv(1, 10.0, 20.0),
                    mv(2, 30.0, 30.0),
                    mv(4, 70.0, 60.0),
                ],
            ),
            &cfg,
        );
        assert_eq!(s.count, 2);
        assert_eq!(find(s, 4).class, ContactClass::Thumb);
    }

    #[test]
    fn huge_timestamp_gap_keeps_velocity_finite() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame_us(0, &[down(1, 0.0, 0.0)]), &cfg);
        let s = tr.update(&frame_us(u64::MAX, &[mv(1, 1.0, 0.0)]), &cfg);
        assert_eq!(s.dt, Micros(u64::MAX));
        let v = find(s, 1).velocity;
        assert!(v.x.is_finite() && v.y.is_finite());
        assert!(
            v.x >= 0.0 && v.x < 1e-6,
            "a 1 mm move over an enormous gap is effectively stationary, got {}",
            v.x
        );
    }

    #[test]
    fn lifting_palm_is_not_a_finger_membership_change() {
        let cfg = cfg();
        let mut tr = ContactTracker::new();
        let palm = Contact {
            confidence: false,
            ..down(2, 60.0, 50.0)
        };
        tr.update(&frame(0, &[down(1, 10.0, 10.0), palm]), &cfg);
        let palm_up = Contact {
            confidence: false,
            ..up(2, 60.0, 50.0)
        };
        let s = tr.update(&frame(8, &[mv(1, 10.0, 10.0), palm_up]), &cfg);
        assert_eq!(s.count, 1);
        assert!(
            !s.ids_changed,
            "a palm lifting does not change the finger set"
        );
    }

    // --- Jumps that are not motion (`accept`, `XBurst`) ---

    /// Runs three settled fingers through per-frame positions given as offsets from their start,
    /// and returns the sum of the longest deltas, which is what a drag moves the cursor by.
    fn drag_path(offsets: &[[(f32, f32); 3]]) -> (Vec2, Vec<Vec2>) {
        let c = cfg();
        let mut tr = ContactTracker::new();
        let base = [(30.0, 30.0), (45.0, 28.0), (60.0, 30.0)];
        let at = |o: &[(f32, f32); 3]| -> Vec<Contact> {
            (0..3)
                .map(|i| mv(i as u32, base[i].0 + o[i].0, base[i].1 + o[i].1))
                .collect()
        };
        let mut t = 0;
        for _ in 0..8 {
            tr.update(&frame(t, &at(&[(0.0, 0.0); 3])), &c);
            t += 8;
        }
        let mut sum = Vec2::ZERO;
        let mut steps = Vec::new();
        for o in offsets {
            let d = tr.update(&frame(t, &at(o)), &c).longest_settled_delta();
            sum += d;
            steps.push(d);
            t += 8;
        }
        (sum, steps)
    }

    fn all(x: f32) -> [(f32, f32); 3] {
        [(x, 0.0); 3]
    }

    #[test]
    fn one_report_at_the_pad_corner_moves_nothing() {
        // Issue #102: the middle finger is at (0, 0) for one report.
        let mut path: Vec<_> = (1..=10).map(|i| all(0.3 * i as f32)).collect();
        path[4][1] = (-45.0, -28.0);
        let (sum, steps) = drag_path(&path);
        approx_v(sum, Vec2::new(3.0, 0.0));
        assert!(steps.iter().all(|d| d.length() < 0.7), "{steps:?}");
    }

    #[test]
    fn relocated_fingers_carry_on_without_the_jump() {
        // Issues #77, #108: the whole hand is suddenly 12 mm further and stays there.
        let mut path: Vec<_> = (1..=20).map(|i| all(0.3 * i as f32)).collect();
        for o in &mut path[8..] {
            for f in o.iter_mut() {
                f.0 += 12.0;
            }
        }
        let (sum, steps) = drag_path(&path);
        assert!((sum.x - 6.0).abs() < 0.4, "{sum:?}");
        assert!(steps.iter().all(|d| d.length() < 0.7), "{steps:?}");
    }

    #[test]
    fn swapped_ids_do_not_shake_the_cursor() {
        // Issue #39: two contacts keep exchanging positions, 15 mm apart.
        let path: Vec<_> = (1..=20)
            .map(|i| {
                let x = 0.3 * i as f32;
                if i % 2 == 0 {
                    [(x + 15.0, -2.0), (x - 15.0, 2.0), (x, 0.0)]
                } else {
                    all(x)
                }
            })
            .collect();
        let (sum, steps) = drag_path(&path);
        approx_v(sum, Vec2::new(6.0, 0.0));
        assert!(steps.iter().all(|d| d.length() < 0.4), "{steps:?}");
    }

    #[test]
    fn a_fast_flick_loses_no_motion() {
        // From rest to 1 m/s within one report, held, and back: every millimetre arrives.
        let mut x = 0.0;
        let path: Vec<_> = [3.0, 8.0, 8.0, 8.0, 5.0, 2.0, 0.5, 0.0]
            .iter()
            .map(|d| {
                x += d;
                all(x)
            })
            .collect();
        let (sum, steps) = drag_path(&path);
        approx_v(sum, Vec2::new(34.5, 0.0));
        approx(steps[0].x, 0.0);
        approx(steps[1].x, 11.0);
    }

    #[test]
    fn horizontal_motion_multiplied_by_eight_is_divided_back() {
        // Issues #68, #77, #108. Mock pad: 0.1 mm per unit. Steps of 3 units, then three reports
        // of 24, then 3 again.
        let mut x = 0.0;
        let path: Vec<_> = [3, 3, 3, 24, 24, 24, 3, 3]
            .iter()
            .map(|u| {
                x += 0.1 * *u as f32;
                all(x)
            })
            .collect();
        let (sum, steps) = drag_path(&path);
        assert!((sum.x - 2.4).abs() < 0.01, "{sum:?}");
        assert!(steps.iter().all(|d| (d.x - 0.3).abs() < 0.01), "{steps:?}");
    }

    #[test]
    fn a_coarse_sensor_is_not_mistaken_for_multiplied_motion() {
        // Every step is a multiple of eight units, so nothing says it is an error.
        let mut x = 0.0;
        let path: Vec<_> = [8, 8, 40, 48, 48]
            .iter()
            .map(|u| {
                x += 0.1 * *u as f32;
                all(x)
            })
            .collect();
        approx_v(drag_path(&path).0, Vec2::new(15.2, 0.0));
    }

    #[test]
    fn a_landing_contact_starts_where_it_is_finally_reported() {
        let c = cfg();
        let mut tr = ContactTracker::new();
        tr.update(&frame(0, &[down(1, 10.0, 10.0)]), &c);
        tr.update(&frame(8, &[mv(1, 50.0, 30.0)]), &c);
        let s = tr.update(&frame(16, &[mv(1, 50.1, 30.0)]), &c);
        let f = find(s, 1);
        approx_v(f.pos, Vec2::new(50.1, 30.0));
        approx_v(f.start_pos, f.pos);
        assert!(f.total_travel_mm > 40.0, "not a tap");
    }

    #[test]
    fn a_pad_that_repeats_every_position_loses_no_motion() {
        // 1 to 6 mm per sensor scan, each reported two or three times, 8 ms apart.
        for times in [2, 3] {
            for step in [1.0, 2.4, 2.6, 4.0, 6.0] {
                let path: Vec<_> = (0..8 * times)
                    .map(|i| all(step * (i / times + 1) as f32))
                    .collect();
                let (sum, _) = drag_path(&path);
                let whole = 8.0 * step;
                assert!((sum.x - whole).abs() < 0.01, "{times} x {step}: {sum:?}");
            }
        }
    }

    #[test]
    fn a_repeat_does_not_make_the_next_step_look_multiplied() {
        // Mock pad: 0.1 mm per unit. The 16 follows a 13, not the repeated position's 0.
        let mut x = 0.0;
        let path: Vec<_> = [3, 7, 11, 13, 16, 13, 11, 7, 3]
            .iter()
            .flat_map(|u| {
                x += 0.1 * *u as f32;
                [all(x); 2]
            })
            .collect();
        approx_v(drag_path(&path).0, Vec2::new(8.4, 0.0));
    }

    #[test]
    fn a_wrong_position_sent_twice_moves_nothing() {
        let mut path: Vec<_> = (0..24).map(|i| all(0.6 * (i / 2 + 1) as f32)).collect();
        path[10][1] = (-45.0, -28.0);
        path[11][1] = (-45.0, -28.0);
        let (sum, steps) = drag_path(&path);
        assert!((sum.x - 7.2).abs() < 0.7, "{sum:?}");
        assert!(steps.iter().all(|d| d.length() < 1.3), "{steps:?}");
    }

    #[test]
    fn a_flick_that_stops_dead_is_no_tap_however_long_it_rests() {
        let c = cfg();
        for rest in 1..=8 {
            let mut tr = ContactTracker::new();
            tr.update(&frame(0, &[down(1, 40.0, 30.0)]), &c);
            for i in 0..rest {
                tr.update(&frame(8 + 8 * i, &[mv(1, 44.0, 30.0)]), &c);
            }
            let s = tr.update(&frame(8 + 8 * rest, &[up(1, 44.0, 30.0)]), &c);
            let travel = find(s, 1).total_travel_mm;
            assert!(travel > 3.9, "{rest}: {travel}");
        }
    }

    #[test]
    fn a_jump_on_the_lift_report_is_not_motion() {
        let c = cfg();
        let mut tr = ContactTracker::new();
        for t in 0..8 {
            tr.update(&frame(t * 8, &[mv(1, 40.0, 30.0)]), &c);
        }
        let s = tr.update(&frame(64, &[up(1, 0.0, 0.0)]), &c);
        approx_v(find(s, 1).pos, Vec2::new(40.0, 30.0));
        approx(find(s, 1).total_travel_mm, 0.0);
    }
}
