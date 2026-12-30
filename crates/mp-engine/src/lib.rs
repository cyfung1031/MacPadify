//! Pure gesture engine. Frames + ticks in, `GestureEvent`s out. docs/GESTURE_ENGINE.md.

#![warn(missing_docs)]

pub mod arbiter;
pub mod config;
pub mod event;
pub mod pipeline;
pub mod recognizers;
pub mod testkit;
pub mod tracker;

pub use config::EngineConfig;
pub use event::{
    ClickKind, EventBuf, GestureEvent, GestureKind, Phase, RotateDir, MAX_EVENTS_PER_CALL,
};
pub use pipeline::{DeadlineLimit, DevicePipeline, MAX_DUE_STEPS};

use std::borrow::Cow;

use mp_core::{Frame, Micros};

use crate::arbiter::Arbiter;
use crate::tracker::ContactTracker;

/// One device's gesture engine: tracker plus arbiter, fed frames and deadline ticks.
pub struct Engine {
    cfg: EngineConfig,
    tracker: ContactTracker,
    arbiter: Arbiter,
    /// Latest time seen from any input. Every input is processed at no earlier than this, so
    /// event times never decrease even when a frame's time (device scan time rebased onto the
    /// host clock) lags a deadline already ticked.
    clock: Micros,
}

impl Engine {
    /// An engine for `cfg`.
    pub fn new(cfg: EngineConfig) -> Self {
        let arbiter = Arbiter::new(&cfg);
        Engine {
            cfg,
            tracker: ContactTracker::new(),
            arbiter,
            clock: Micros::ZERO,
        }
    }

    /// The configuration in use.
    pub fn config(&self) -> &EngineConfig {
        &self.cfg
    }

    /// Swap configuration. Any active gesture is cancelled (emits Cancel events into `out`).
    pub fn set_config(&mut self, cfg: EngineConfig, now: Micros, out: &mut Vec<GestureEvent>) {
        let now = self.advance(now);
        self.arbiter.rebuild(&cfg, now, out);
        self.tracker.reset();
        self.cfg = cfg;
    }

    /// Feeds one frame. Events are appended to `out`, which the caller owns and reuses: `clear()` it
    /// between calls. Once it has grown to its working size, this allocates nothing.
    pub fn on_frame(&mut self, frame: &Frame, out: &mut Vec<GestureEvent>) {
        let t = self.advance(frame.t);
        let frame = if t == frame.t {
            Cow::Borrowed(frame)
        } else {
            Cow::Owned(Frame { t, ..frame.clone() })
        };
        let state = self.tracker.update(&frame, &self.cfg);
        self.arbiter.update(state, &self.cfg, out);
    }

    /// Delivers a deadline (release delay, tap timeout, momentum). Events are appended to `out`, as
    /// for `on_frame`.
    pub fn on_tick(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        let now = self.advance(now);
        self.arbiter.tick(now, &self.cfg, out);
    }

    /// When `on_tick` must next be called, if a deadline is pending.
    pub fn next_deadline(&self) -> Option<Micros> {
        self.arbiter.next_deadline()
    }

    /// A drag's fingers have lifted and its button is held in case they return.
    pub fn in_release_delay(&self) -> bool {
        self.arbiter.in_release_delay()
    }

    /// Ends that delay now, releasing the button (the user pressed a key). Does nothing outside
    /// a release delay.
    pub fn end_release_delay(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        let now = self.advance(now);
        self.arbiter.end_release_delay(now, out);
    }

    /// Whether the next press of the pad's button, or the one in progress, is a gesture of
    /// MacPadify's: the click Windows makes of it must be swallowed. Known before the press, so
    /// the mouse hook can go by it (GESTURE_ENGINE.md §4.6).
    pub fn claims_click(&self) -> bool {
        self.arbiter.claims_click()
    }

    /// Whether the user is typing. Strict palm rejection then ignores contacts at the pad's top
    /// and side edges (GESTURE_ENGINE.md §3).
    pub fn set_typing(&mut self, typing: bool) {
        self.tracker.set_typing(typing);
    }

    /// Whether anything touches the pad, a palm included.
    pub fn is_touched(&self) -> bool {
        self.tracker.is_touched()
    }

    /// Moves the engine clock to `t` if later, and returns the clock (review HARD-03).
    fn advance(&mut self, t: Micros) -> Micros {
        self.clock = self.clock.max(t);
        self.clock
    }

    /// Device lost / engine paused: cancel everything and release held buttons.
    pub fn reset(&mut self, now: Micros, out: &mut Vec<GestureEvent>) {
        let now = self.advance(now);
        self.arbiter.cancel_owner(now, out);
        self.tracker.reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testkit::Script;
    use mp_config::Settings;
    use mp_core::{DeviceInfo, Vec2};

    /// Review HARD-03: a frame stamped before a tick already processed (scan time rebased onto
    /// the host clock can lag it) is handled at the engine clock, so event times never go back.
    #[test]
    fn events_are_stamped_no_earlier_than_any_earlier_input() {
        let mut settings = Settings::default();
        settings.bindings.tap_three = mp_config::Action::system(mp_config::SystemAction::Copy);
        let mut e = Engine::new(EngineConfig::compile(&settings, &DeviceInfo::mock()));
        let mut out = Vec::new();
        let late = Micros::from_ms(10_000);
        e.on_tick(late, &mut out);
        assert!(out.is_empty());
        let frames = Script::new()
            .down(&[
                Vec2::new(20.0, 30.0),
                Vec2::new(30.0, 30.0),
                Vec2::new(40.0, 30.0),
            ])
            .hold_ms(40)
            .up_all()
            .frames();
        assert!(frames.iter().all(|f| f.t < late));
        for f in &frames {
            e.on_frame(f, &mut out);
        }
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!(out[0].kind, GestureKind::Tap { fingers: 3 });
        assert_eq!(
            out[0].t, late,
            "stamped at the engine clock, not the stale frame time"
        );
    }

    /// Review E-02: a frame 100 us after the previous one must not turn sub-mm jitter into a
    /// pinch-thumb latch on the lowest finger. The three-finger drag still begins.
    #[test]
    fn sub_floor_frame_does_not_stop_a_three_finger_drag() {
        let mut e = Engine::new(EngineConfig::compile(
            &Settings::default(),
            &DeviceInfo::mock(),
        ));
        let frames = Script::new()
            .down(&[
                Vec2::new(30.0, 50.0),
                Vec2::new(45.0, 45.0),
                Vec2::new(60.0, 45.0),
            ])
            .hold_ms(48)
            .move_all(Vec2::new(1.2, 0.0), 24)
            .frames();
        // One report 100 us after the last: the lowest finger steps back by 0.02 mm.
        let last = frames.last().expect("script has frames").clone();
        let mut odd = last.clone();
        odd.t = last.t + Micros(100);
        odd.contacts[0].pos.x -= 0.02;
        let mut frames = frames;
        frames.push(odd);
        // The hand then keeps moving together, 0.1 mm per 8 ms, until the drag arms.
        for _ in 0..30 {
            let prev = frames.last().expect("pushed above").clone();
            let mut next = prev.clone();
            next.t = prev.t + Micros::from_ms(8);
            for c in &mut next.contacts {
                c.pos.x += 0.1;
            }
            frames.push(next);
        }
        let mut out = Vec::new();
        for f in &frames {
            e.on_frame(f, &mut out);
        }
        assert!(
            out.iter().any(|ev| matches!(
                ev,
                GestureEvent {
                    kind: GestureKind::Drag { .. },
                    phase: Phase::Begin,
                    ..
                }
            )),
            "{out:?}"
        );
    }
}
