//! Pure gesture engine. Frames + ticks in, `GestureEvent`s out. docs/GESTURE_ENGINE.md.

pub mod arbiter;
pub mod config;
pub mod event;
pub mod recognizers;
pub mod testkit;
pub mod tracker;

pub use config::EngineConfig;
pub use event::{
    ClickKind, EventBuf, GestureEvent, GestureKind, Phase, RotateDir, MAX_EVENTS_PER_CALL,
};

use mp_core::{Frame, Micros};

use crate::arbiter::Arbiter;
use crate::tracker::ContactTracker;

pub struct Engine {
    cfg: EngineConfig,
    tracker: ContactTracker,
    arbiter: Arbiter,
}

impl Engine {
    pub fn new(cfg: EngineConfig) -> Self {
        let arbiter = Arbiter::new(&cfg);
        Engine {
            cfg,
            tracker: ContactTracker::new(),
            arbiter,
        }
    }

    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    /// Swap configuration. Any active gesture is cancelled (emits Cancel events into `out`).
    pub fn set_config(&mut self, cfg: EngineConfig, now: Micros, out: &mut Vec<GestureEvent>) {
        self.arbiter.rebuild(&cfg, now, out);
        self.tracker.reset();
        self.cfg = cfg;
    }

    /// Feeds one frame. Events are appended to `out`, which the caller owns and reuses: `clear()` it
    /// between calls. Once it has grown to its working size, this allocates nothing.
    pub fn on_frame(&mut self, frame: &Frame, out: &mut Vec<GestureEvent>) {
        let state = self.tracker.update(frame, &self.cfg);
        self.arbiter.update(state, &self.cfg, out);
    }

    /// Delivers a deadline (release delay, tap timeout, momentum). Events are appended to `out`, as
    /// for `on_frame`.
    pub fn on_tick(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        self.arbiter.tick(now, &self.cfg, out);
    }

    pub fn next_deadline(&self) -> Option<Micros> {
        self.arbiter.next_deadline()
    }

    /// Device lost / engine paused: cancel everything and release held buttons.
    pub fn reset(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        self.arbiter.cancel_owner(now, out);
        self.tracker.reset();
    }
}
