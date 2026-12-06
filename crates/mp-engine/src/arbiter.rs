//! Exclusive ownership between recognizers. GESTURE_ENGINE.md §5.

use mp_core::Micros;

use crate::config::EngineConfig;
use crate::event::GestureEvent;
use crate::recognizers::{self, Recognizer};
use crate::tracker::TouchState;

pub struct Arbiter {
    recognizers: Vec<Box<dyn Recognizer>>,
    /// Index into `recognizers` of the current owner.
    owner: Option<usize>,
    /// (finger count, until) — discrete gestures of this count are ignored until `until`.
    cooldown: Option<(u8, Micros)>,
}

impl Arbiter {
    pub fn new(cfg: &EngineConfig) -> Self {
        Arbiter {
            recognizers: recognizers::build(cfg),
            owner: None,
            cooldown: None,
        }
    }

    /// Rebuild after a settings change; cancels the owner first (stuck-button guard).
    pub fn rebuild(&mut self, cfg: &EngineConfig, now: Micros, out: &mut Vec<GestureEvent>) {
        self.cancel_owner(now, out);
        *self = Arbiter::new(cfg);
    }

    pub fn update(&mut self, s: &TouchState, cfg: &EngineConfig, out: &mut Vec<GestureEvent>) {
        let _ = (s, cfg, out, self.cooldown);
        todo!("[P1] Arbiter::update — owner gets updates; else collect Begin, highest priority wins, reset others")
    }

    pub fn tick(&mut self, now: Micros, cfg: &EngineConfig, out: &mut Vec<GestureEvent>) {
        let _ = (now, cfg, out);
        todo!("[P1] Arbiter::tick — forward to recognizers whose deadline passed")
    }

    pub fn next_deadline(&self) -> Option<Micros> {
        let rec = self
            .recognizers
            .iter()
            .filter_map(|r| r.next_deadline())
            .min();
        let cool = self.cooldown.map(|(_, until)| until);
        rec.into_iter().chain(cool).min()
    }

    pub fn cancel_owner(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        if let Some(i) = self.owner.take() {
            out.extend(self.recognizers[i].cancel(now));
        }
        for r in &mut self.recognizers {
            r.reset();
        }
        self.cooldown = None;
    }

    pub fn recognizer_count(&self) -> usize {
        self.recognizers.len()
    }
}
