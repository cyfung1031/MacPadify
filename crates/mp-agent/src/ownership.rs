//! Global ownership of continuous output across devices (review INT-01).
//!
//! Every device has its own assembler and engine, but there is one OS pointer and one mapper.
//! Continuous gestures (drag, pointer, scroll, pinch) hold shared state there: a pressed button,
//! smoothing history, sub-pixel remainders. So at most one device may run a continuous gesture
//! at a time. The first device whose `Begin` arrives owns it until its own `End` or `Cancel`;
//! continuous events of any other device are dropped meanwhile, so it can neither move nor
//! release the owner's gesture. A scroll that only coasts is no gesture of a hand any more: another
//! device's `Begin` takes over from it. Discrete gestures (taps, swipes) are never filtered.

use mp_core::DeviceId;
use mp_engine::{GestureEvent, GestureKind, Phase};

#[derive(Debug, Default)]
pub struct ContinuousOwner {
    owner: Option<DeviceId>,
    /// The owner's fingers have lifted and its scroll coasts.
    coasting: bool,
}

impl ContinuousOwner {
    /// Whether `ev` from `source` may reach the mapper. Updates ownership.
    pub fn admit(&mut self, source: DeviceId, ev: &GestureEvent) -> bool {
        if !is_continuous(&ev.kind) {
            return true;
        }
        match (ev.phase, self.owner) {
            (Phase::Begin, owner)
                if owner.is_none() || (self.coasting && owner != Some(source)) =>
            {
                self.owner = Some(source);
                self.coasting = false;
                true
            }
            (_, Some(o)) if o != source => {
                log::debug!(
                    "continuous {:?} of {source:?} dropped: {o:?} owns",
                    ev.phase
                );
                false
            }
            (Phase::End | Phase::Cancel, Some(_)) => {
                self.clear();
                true
            }
            (Phase::Begin | Phase::Change | Phase::Discrete, Some(_)) => {
                self.coasting = matches!(ev.kind, GestureKind::Scroll { momentum: true, .. });
                true
            }
            // No owner: a Change/End/Cancel of a gesture that never began here (or that lost
            // the race for ownership). The mapper ignores these without a held button; letting
            // them through keeps its own stuck-button guards in charge.
            (_, None) => true,
        }
    }

    /// The device currently owning continuous output.
    pub fn owner(&self) -> Option<DeviceId> {
        self.owner
    }

    /// Forget the owner (everything was released).
    pub fn clear(&mut self) {
        *self = ContinuousOwner::default();
    }
}

fn is_continuous(kind: &GestureKind) -> bool {
    matches!(
        kind,
        GestureKind::Drag { .. }
            | GestureKind::PointerMove { .. }
            | GestureKind::Scroll { .. }
            | GestureKind::Pinch { .. }
            | GestureKind::Follow { .. }
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use mp_actions::{ActionMapper, MapContext};
    use mp_config::Settings;
    use mp_core::{Button, Micros, OutputCommand, Vec2};

    use super::*;

    fn drag(phase: Phase, ms: u64, dx: f32) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(ms),
            phase,
            kind: GestureKind::Drag {
                delta: Vec2::new(dx, 0.0),
            },
        }
    }

    /// Feeds tagged events through the owner filter and one shared mapper.
    fn run(owner: &mut ContinuousOwner, events: &[(u64, GestureEvent)]) -> Vec<OutputCommand> {
        let mut s = Settings::default();
        s.dragging.cursor_acceleration = 0.0;
        let mut m = ActionMapper::new(Arc::new(s));
        let ctx = MapContext {
            dpi: 25.4,
            ..Default::default()
        };
        events
            .iter()
            .filter(|(d, ev)| owner.admit(DeviceId(*d), ev))
            .flat_map(|(_, ev)| m.map(ev, &ctx).commands)
            .collect()
    }

    fn presses(cmds: &[OutputCommand]) -> Vec<bool> {
        cmds.iter()
            .filter_map(|c| match c {
                OutputCommand::Button {
                    button: Button::Primary,
                    down,
                } => Some(*down),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn second_device_cannot_move_or_release_the_owners_drag() {
        let mut owner = ContinuousOwner::default();
        let (a, b) = (1, 2);
        let out = run(
            &mut owner,
            &[
                (a, drag(Phase::Begin, 0, 0.0)),
                (b, drag(Phase::Begin, 5, 0.0)),
                (b, drag(Phase::Change, 10, 50.0)),
                (b, drag(Phase::End, 15, 0.0)),
                (a, drag(Phase::Change, 20, 3.0)),
                (a, drag(Phase::End, 30, 0.0)),
            ],
        );
        assert_eq!(presses(&out), vec![true, false], "exactly one down/up, A's");
        assert_eq!(
            out.last(),
            Some(&OutputCommand::Button {
                button: Button::Primary,
                down: false
            })
        );
        let moved: i32 = out
            .iter()
            .map(|c| match c {
                OutputCommand::Move { dx, .. } => *dx,
                _ => 0,
            })
            .sum();
        assert_eq!(moved, 3, "only A's motion");
        assert_eq!(owner.owner(), None);
    }

    #[test]
    fn owner_cancel_frees_ownership_and_other_device_can_begin() {
        let mut owner = ContinuousOwner::default();
        let out = run(
            &mut owner,
            &[
                (1, drag(Phase::Begin, 0, 0.0)),
                (2, drag(Phase::Begin, 1, 0.0)),
                (1, drag(Phase::Cancel, 2, 0.0)),
                (2, drag(Phase::Change, 3, 1.0)),
                (2, drag(Phase::Begin, 4, 0.0)),
                (2, drag(Phase::End, 5, 0.0)),
            ],
        );
        assert_eq!(presses(&out), vec![true, false, true, false]);
        assert_eq!(owner.owner(), None);
    }

    /// The first touchpad's scroll coasts for a second; the second one works meanwhile, and the
    /// rest of the coasting goes nowhere.
    #[test]
    fn a_coasting_scroll_gives_way_to_another_device() {
        let scroll = |phase, ms, dy, momentum| GestureEvent {
            t: Micros::from_ms(ms),
            phase,
            kind: GestureKind::Scroll {
                delta: Vec2::new(0.0, dy),
                momentum,
            },
        };
        let mut owner = ContinuousOwner::default();
        let mut events = vec![
            (1, scroll(Phase::Begin, 0, 0.0, false)),
            (2, drag(Phase::Begin, 1, 0.0)),
            (1, scroll(Phase::Change, 8, 9.0, false)),
            (1, scroll(Phase::Change, 16, 9.0, true)),
            (2, drag(Phase::Begin, 20, 0.0)),
            (1, scroll(Phase::Change, 24, 9.0, true)),
            (2, drag(Phase::Change, 30, 5.0)),
            (2, drag(Phase::End, 40, 0.0)),
            (1, scroll(Phase::Change, 48, 9.0, true)),
        ];
        let out = run(&mut owner, &events);
        assert_eq!(presses(&out), vec![true, false]);
        let wheels = |out: &[OutputCommand]| {
            out.iter()
                .filter(|c| matches!(c, OutputCommand::Wheel { .. }))
                .count()
        };
        assert_eq!(wheels(&out), 2, "{out:?}");
        assert_eq!(owner.owner(), None);
        // Fingers on the pad are not taken over from.
        events.remove(3);
        let out = run(&mut ContinuousOwner::default(), &events[..4]);
        assert!(presses(&out).is_empty());
    }

    #[test]
    fn discrete_events_pass_from_any_device() {
        let mut owner = ContinuousOwner::default();
        assert!(owner.admit(DeviceId(1), &drag(Phase::Begin, 0, 0.0)));
        let tap = GestureEvent {
            t: Micros(1),
            phase: Phase::Discrete,
            kind: GestureKind::Tap { fingers: 3 },
        };
        assert!(owner.admit(DeviceId(2), &tap));
        assert_eq!(owner.owner(), Some(DeviceId(1)));
    }
}
