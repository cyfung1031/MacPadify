//! Three-finger drag. State machine: GESTURE_ENGINE.md §4.1.
//! Background: references/threefingerdragonwindows.md §4, references/libinput-three-finger-drag.md.

use mp_core::{Micros, Vec2};

use super::{Proposal, Recognizer, RecognizerId};
use crate::config::EngineConfig;
use crate::event::{GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DragState {
    Idle,
    /// Three settled fingers down, accumulating travel toward `drag_start_mm`.
    Arming {
        travel_mm: f32,
    },
    Dragging,
    /// Fingers dropped below two; button stays down until `deadline`.
    Releasing {
        deadline: Micros,
    },
}

pub struct ThreeFingerDragRecognizer {
    state: DragState,
    /// Rolling buffer for `dragging.smoothing_frames` (applied in mp-actions, kept here for max-jump).
    last_delta: Vec2,
}

impl ThreeFingerDragRecognizer {
    pub fn new() -> Self {
        ThreeFingerDragRecognizer {
            state: DragState::Idle,
            last_delta: Vec2::ZERO,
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

    /// Keeps ownership while 0–3 fingers touch: 2 = continue_with_two, 0/1 = Releasing.
    fn accepts_count(&self, n: u8) -> bool {
        n <= 3
    }

    /// Transitions:
    /// - Idle/Arming: `s.count == 3 && s.session_max_count == 3` and all settled → accumulate
    ///   `s.longest_settled_delta()`; when ≥ `cfg.drag_start_mm` → `Begin([Drag Begin])`.
    ///   Any other count → `Fail` (until all fingers lift; the arbiter resets us).
    /// - Dragging: 3 fingers, or 2 when `cfg.drag_continue_with_two` → `Continue([Drag Change])`
    ///   with the longest settled delta, skipping deltas > `cfg.drag_max_jump_mm` (if non-zero)
    ///   and frames where `s.ids_changed`. Fewer fingers → `Releasing{ now + release_delay }`
    ///   (`Continue(vec![])`). `session_max_count > 3` (4th finger) → `End`.
    /// - Releasing: 3 fingers return → Dragging (no new Begin). Deadline via `tick` → `End`.
    fn update(&mut self, s: &TouchState, cfg: &EngineConfig) -> Proposal {
        let _ = (s, cfg, self.last_delta);
        todo!("[P1] ThreeFingerDragRecognizer::update — GESTURE_ENGINE.md §4.1")
    }

    fn tick(&mut self, now: Micros, _cfg: &EngineConfig) -> Proposal {
        match self.state {
            DragState::Releasing { deadline } if now >= deadline => {
                self.state = DragState::Idle;
                Proposal::End(vec![Self::event(now, Phase::End, Vec2::ZERO)])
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
        self.last_delta = Vec2::ZERO;
    }

    /// Stuck-button guard: anything but Idle/Arming holds the button.
    fn cancel(&mut self, now: Micros) -> Vec<GestureEvent> {
        let holding = matches!(
            self.state,
            DragState::Dragging | DragState::Releasing { .. }
        );
        self.reset();
        if holding {
            vec![Self::event(now, Phase::Cancel, Vec2::ZERO)]
        } else {
            Vec::new()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_deadline_ends_drag() {
        let mut r = ThreeFingerDragRecognizer::new();
        r.state = DragState::Releasing {
            deadline: Micros(1000),
        };
        let cfg = EngineConfig::compile(
            &mp_config::Settings::default(),
            &mp_core::DeviceInfo::mock(),
        );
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
}
