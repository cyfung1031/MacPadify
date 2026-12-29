//! Physical clicks that need to know about the fingers: three fingers → middle click, the
//! bottom-left corner → secondary click, a deep press → force click. GESTURE_ENGINE.md §4.6.
//!
//! This is not a [`Recognizer`](super::Recognizer): a click goes on beside whatever owns the
//! touch (the pointer finger presses the corner), and one touch may click many times.
//!
//! Windows makes its own click of every press. For the first two that click has to be swallowed,
//! and it reaches the mouse hook at about the same time as the report that shows the press. So
//! the decision is taken one report earlier: [`ClickRecognizer::claims`] says what a press *would*
//! be, the hook goes by that, and the press itself follows the same claim. Both can then never
//! disagree about one press.

use mp_core::Vec2;

use crate::config::EngineConfig;
use crate::event::{ClickKind, GestureEvent, GestureKind, Phase};
use crate::tracker::TouchState;

/// The secondary-click corner, as a part of the pad's width and of its height.
const CORNER: f32 = 0.25;
/// A force click presses this many times harder than the click itself did…
const FORCE_RATIO: f32 = 1.5;
/// …and at least this much harder, as a part of the pad's whole range.
const FORCE_MIN_RISE: f32 = 0.08;

/// Watches the pad's button. Fed every frame, whoever owns the touch.
#[derive(Debug, Default)]
pub struct ClickRecognizer {
    /// What the next press is, or the one in progress was, when it is not Windows' own click.
    claim: Option<ClickKind>,
    down: bool,
    /// Pressure when the button went down; `None` once the force click fired, or without pressure.
    pressed_at: Option<f32>,
}

impl ClickRecognizer {
    /// A recognizer with the button up.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether MacPadify takes the next press, or took the one in progress.
    pub fn claims(&self) -> bool {
        self.claim.is_some()
    }

    /// Judges one frame. `free` is false while another gesture has a use of its own for the
    /// button (a drag).
    pub fn update(
        &mut self,
        s: &TouchState,
        cfg: &EngineConfig,
        free: bool,
        out: &mut Vec<GestureEvent>,
    ) {
        let mut click = |kind| {
            out.push(GestureEvent {
                t: s.t,
                phase: Phase::Discrete,
                kind: GestureKind::Click { kind },
            });
        };
        if s.button {
            let pressure = pressure(s);
            if !self.down {
                self.down = true;
                if let Some(kind) = self.claim {
                    click(kind);
                } else if cfg.force_click_look_up && free && s.count == 1 {
                    self.pressed_at = pressure;
                }
            } else if let (Some(from), Some(now)) = (self.pressed_at, pressure) {
                if now >= (from * FORCE_RATIO).max(from + FORCE_MIN_RISE) {
                    self.pressed_at = None;
                    click(ClickKind::Force);
                }
            }
            return;
        }
        self.down = false;
        self.pressed_at = None;
        self.claim = free.then(|| claim(s, cfg)).flatten();
    }

    /// Forgets the press and the claim.
    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

/// What a press with these fingers would be, if not Windows' own click.
fn claim(s: &TouchState, cfg: &EngineConfig) -> Option<ClickKind> {
    if cfg.middle_click_three && s.count == 3 {
        return Some(ClickKind::Middle);
    }
    let corner = cfg.secondary_click_bottom_left
        && (1..=2).contains(&s.touching().count())
        && s.touching().any(|c| in_corner(c.pos, cfg.pad_size_mm));
    corner.then_some(ClickKind::Secondary)
}

/// Whether `pos` is in the bottom-left corner of a pad of size `pad`.
fn in_corner(pos: Vec2, pad: Vec2) -> bool {
    pos.x <= pad.x * CORNER && pos.y >= pad.y * (1.0 - CORNER)
}

/// The hardest press of any finger, 0‥1, when the pad reports it.
fn pressure(s: &TouchState) -> Option<f32> {
    s.fingers().filter_map(|c| c.pressure).reduce(f32::max)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::recognizers::testing::*;
    use crate::testkit::Script;

    fn kinds(cfg: &EngineConfig, script: Script) -> Vec<GestureKind> {
        play(cfg, script).iter().map(|e| e.kind).collect()
    }

    const MIDDLE: GestureKind = GestureKind::Click {
        kind: ClickKind::Middle,
    };
    const SECONDARY: GestureKind = GestureKind::Click {
        kind: ClickKind::Secondary,
    };

    #[test]
    fn every_press_with_three_fingers_is_a_middle_click() {
        let c = EngineConfig {
            middle_click_three: true,
            ..nothing()
        };
        let three = || Script::new().down(&[v(30.0, 30.0), v(45.0, 28.0), v(60.0, 30.0)]);
        let twice = three()
            .hold_ms(60)
            .press(true)
            .hold_ms(40)
            .press(false)
            .press(true)
            .press(false)
            .up_all();
        assert_eq!(kinds(&c, twice), [MIDDLE, MIDDLE]);
        assert!(kinds(&nothing(), three().press(true).press(false)).is_empty());
        assert!(kinds(&c, two().press(true).press(false)).is_empty());
    }

    #[test]
    fn the_corner_is_a_secondary_click_even_while_the_pointer_moves() {
        let c = EngineConfig {
            secondary_click_bottom_left: true,
            pointer: true,
            ..nothing()
        };
        let script = Script::new()
            .down(&[v(30.0, 58.0)])
            .hold_ms(60)
            .move_all(v(-20.0, 0.0), 200)
            .press(true)
            .press(false)
            .up_all();
        assert_eq!(
            kinds(&c, script)
                .iter()
                .filter(|k| **k == SECONDARY)
                .count(),
            1
        );
        let elsewhere = Script::new().down(&[v(50.0, 58.0)]).hold_ms(60).press(true);
        assert!(!kinds(&c, elsewhere).contains(&SECONDARY));
    }

    #[test]
    fn the_claim_is_known_before_the_press_and_lasts_until_the_release() {
        let c = EngineConfig {
            secondary_click_bottom_left: true,
            ..nothing()
        };
        let mut e = crate::Engine::new(c);
        let mut out = Vec::new();
        let frames = Script::new()
            .down(&[v(10.0, 60.0)])
            .press(true)
            .move_all(v(60.0, 0.0), 100)
            .press(false)
            .frames();
        let claims: Vec<bool> = frames
            .iter()
            .map(|f| {
                e.on_frame(f, &mut out);
                e.claims_click()
            })
            .collect();
        assert!(claims[0], "the hook must know before the press arrives");
        assert!(claims[..claims.len() - 1].iter().all(|c| *c), "{claims:?}");
        assert!(!claims[claims.len() - 1], "released outside the corner");
    }

    #[test]
    fn a_finger_that_lands_with_the_press_leaves_the_click_to_windows() {
        let c = EngineConfig {
            secondary_click_bottom_left: true,
            ..nothing()
        };
        let mut script = Script::new().down(&[v(10.0, 60.0)]).press(true).frames();
        script.remove(0);
        assert!(play_frames(&c, &script).is_empty());
    }

    #[test]
    fn pressing_deeper_is_a_force_click_once() {
        let c = EngineConfig {
            force_click_look_up: true,
            ..nothing()
        };
        let mut frames = Script::new()
            .down(&[v(50.0, 30.0)])
            .hold_ms(40)
            .press(true)
            .hold_ms(80)
            .press(false)
            .frames();
        assert!(
            play_frames(&c, &frames).is_empty(),
            "a pad without pressure never force clicks"
        );
        let mut p = 0.2;
        for f in &mut frames {
            f.contacts[0].pressure = Some(p);
            if f.button {
                p += 0.05;
            }
        }
        let ev = play_frames(&c, &frames);
        assert_eq!(ev.len(), 1, "{ev:?}");
        assert_eq!(
            ev[0].kind,
            GestureKind::Click {
                kind: ClickKind::Force
            }
        );
    }
}
