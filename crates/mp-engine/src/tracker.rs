//! Per-contact state, velocity, finger/thumb/palm classification. GESTURE_ENGINE.md §3.

use mp_core::{Frame, Micros, Vec2};

use crate::config::EngineConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContactClass {
    Finger,
    Thumb,
    Palm,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TrackedContact {
    pub id: u32,
    pub down_at: Micros,
    pub start_pos: Vec2,
    pub pos: Vec2,
    pub prev_pos: Vec2,
    /// mm per ms, exponential moving average (α = 0.4).
    pub velocity: Vec2,
    pub total_travel_mm: f32,
    pub class: ContactClass,
    /// Down for at least `EngineConfig::settle` (reference "quarantine").
    pub settled: bool,
    /// True on the frame this contact lifted; it is removed on the next frame.
    pub lifted: bool,
}

/// Snapshot recognizers consume. Palms are excluded from `contacts`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TouchState {
    pub t: Micros,
    pub dt: Micros,
    pub contacts: Vec<TrackedContact>,
    /// Number of non-palm contacts touching (excludes `lifted`).
    pub count: u8,
    /// True when the set of touching ids differs from the previous frame.
    pub ids_changed: bool,
    /// Largest finger count seen since all fingers were last lifted (reference "originalFingersCount").
    pub session_max_count: u8,
    pub centroid: Vec2,
    pub centroid_delta: Vec2,
    /// Mean distance of contacts to the centroid, mm.
    pub spread_mm: f32,
    pub button: bool,
}

impl TouchState {
    pub fn touching(&self) -> impl Iterator<Item = &TrackedContact> {
        self.contacts.iter().filter(|c| !c.lifted)
    }

    /// Longest per-finger displacement since last frame among settled contacts
    /// (reference `DistanceManager.GetLongestDist2D`).
    pub fn longest_settled_delta(&self) -> Vec2 {
        self.touching()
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

#[derive(Default)]
pub struct ContactTracker {
    contacts: Vec<TrackedContact>,
    last_t: Option<Micros>,
    session_max_count: u8,
}

impl ContactTracker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Fold a frame into the tracker and return the snapshot for recognizers.
    pub fn update(&mut self, frame: &Frame, cfg: &EngineConfig) -> TouchState {
        let _ = (
            frame,
            cfg,
            &mut self.contacts,
            self.last_t,
            self.session_max_count,
        );
        todo!("[P1] ContactTracker::update — GESTURE_ENGINE.md §3")
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
