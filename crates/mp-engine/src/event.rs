//! Engine output. Consumed by `mp-actions` and tee'd to the UI (gesture log / sandbox).

use std::ops::Deref;

use arrayvec::ArrayVec;
use mp_core::geom::Direction;
use mp_core::{Micros, Vec2};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Where an event is in its gesture.
pub enum Phase {
    /// A continuous gesture started.
    Begin,
    /// A continuous gesture moved on.
    Change,
    /// A continuous gesture finished normally.
    End,
    /// Ended without effect (e.g. drag cancelled by device loss). Mapper must still release buttons.
    Cancel,
    /// One-shot gesture (tap, swipe, edge swipe …).
    Discrete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Which kind of click a `Click` event is.
pub enum ClickKind {
    /// Secondary click from the bottom-left corner.
    Secondary,
    /// Physical click with three fingers.
    Middle,
    /// Deep press on pressure-capable pads (LookUp = force_click).
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
/// Direction of a rotate gesture.
pub enum RotateDir {
    /// Clockwise on the pad.
    Clockwise,
    /// Counter-clockwise on the pad.
    CounterClockwise,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
/// What was recognized.
pub enum GestureKind {
    /// One-finger motion, only when `pointer_engine = macpadify`. mm.
    PointerMove {
        /// Finger motion since the previous event, mm.
        delta: Vec2,
    },
    /// A tap.
    Tap {
        /// Fingers that tapped.
        fingers: u8,
    },
    /// Two taps within the double-tap window.
    DoubleTap {
        /// Fingers that tapped.
        fingers: u8,
    },
    /// A physical click classified by position, finger count or pressure.
    Click {
        /// Which click.
        kind: ClickKind,
    },
    /// Two-finger pan in mm of raw finger motion (the mapper applies natural scrolling).
    /// `momentum` marks synthesized inertia frames. Only when `scroll_engine = macpadify`.
    Scroll {
        /// Finger motion since the previous event, mm.
        delta: Vec2,
        /// A synthesized inertia frame after the fingers lifted.
        momentum: bool,
    },
    /// Two-finger horizontal page swipe (macOS "Scroll left or right with two fingers").
    PageSwipe {
        /// Swipe direction.
        dir: Direction,
        /// Fingers that swiped.
        fingers: u8,
    },
    /// Relative scale change since previous event (1.0 = none).
    Pinch {
        /// Scale relative to the previous event.
        scale: f32,
    },
    /// A rotate past the threshold.
    Rotate {
        /// Which way.
        dir: RotateDir,
    },
    /// A three- or four-finger swipe.
    Swipe {
        /// Fingers that swiped.
        fingers: u8,
        /// Swipe direction.
        dir: Direction,
    },
    /// A swipe that something follows while the fingers move. `End`: it counts. `Cancel`: the
    /// fingers went back, or did not go far enough.
    Follow {
        /// Fingers that swipe.
        fingers: u8,
        /// Direction it began in; it keeps that one.
        dir: Direction,
        /// How far the fingers are from where they started, along `dir`, mm.
        mm: f32,
    },
    /// Two-finger swipe inward from the right edge.
    EdgeSwipeFromRight,
    /// Thumb + three fingers. `inward = true` = pinch (Launchpad), false = spread (Show Desktop).
    ThumbPinch {
        /// `true` for a pinch, `false` for a spread.
        inward: bool,
    },
    /// Three-finger drag. `delta` in mm, zero on Begin/End.
    Drag {
        /// Finger motion since the previous event, mm.
        delta: Vec2,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
/// One recognized gesture event.
pub struct GestureEvent {
    /// When it happened (engine clock).
    pub t: Micros,
    /// Begin, change, end, cancel or discrete.
    pub phase: Phase,
    /// What it is.
    pub kind: GestureKind,
}

/// Most events one recognizer call may hand back (in a `Proposal`, or from `cancel`). Every
/// recognizer emits at most one event per call today. The second slot is headroom for a call that
/// must report a catch-up event as well, and it keeps the proposal inline, so the per-frame path
/// never allocates (ARCHITECTURE.md §11).
pub const MAX_EVENTS_PER_CALL: usize = 2;

/// Events returned by one recognizer call. Inline and fixed-capacity.
///
/// Overflow policy: `push` cannot exceed `MAX_EVENTS_PER_CALL` in any shipped recognizer. If it
/// ever did, debug builds assert, and release builds log an error and drop a `Change` (the
/// incoming one, else the oldest buffered one): a `Change` only carries motion, while `Begin`,
/// `End`, `Cancel` and `Discrete` change state downstream (a pressed button, device ownership),
/// so losing one would leave that state stuck (review PERF-03). Only a buffer of boundary events
/// with a boundary event incoming loses its oldest event.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventBuf(ArrayVec<GestureEvent, MAX_EVENTS_PER_CALL>);

impl EventBuf {
    /// An empty buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// A buffer holding exactly `ev`.
    pub fn one(ev: GestureEvent) -> Self {
        let mut b = Self::new();
        b.push(ev);
        b
    }

    /// Appends `ev`. See the type docs for the overflow policy.
    pub fn push(&mut self, ev: GestureEvent) {
        debug_assert!(
            !self.0.is_full(),
            "EventBuf overflow: more than {MAX_EVENTS_PER_CALL} events in one call"
        );
        self.push_lossy(ev);
    }

    /// `push` without the debug assertion: applies the overflow policy.
    fn push_lossy(&mut self, ev: GestureEvent) {
        if !self.0.is_full() {
            self.0.push(ev);
            return;
        }
        // Static text: logging must not allocate on the frame path.
        log::error!("gesture event buffer overflow; a Change event dropped");
        if ev.phase == Phase::Change {
            return;
        }
        let victim = self
            .0
            .iter()
            .position(|e| e.phase == Phase::Change)
            .unwrap_or(0);
        self.0.remove(victim);
        self.0.push(ev);
    }
}

impl Deref for EventBuf {
    type Target = [GestureEvent];
    fn deref(&self) -> &[GestureEvent] {
        &self.0
    }
}

impl IntoIterator for EventBuf {
    type Item = GestureEvent;
    type IntoIter = arrayvec::IntoIter<GestureEvent, MAX_EVENTS_PER_CALL>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.into_iter()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(t_ms: u64) -> GestureEvent {
        GestureEvent {
            t: Micros::from_ms(t_ms),
            phase: Phase::Change,
            kind: GestureKind::Drag { delta: Vec2::ZERO },
        }
    }

    #[test]
    fn new_buffer_is_empty() {
        assert!(EventBuf::new().is_empty());
        assert!(EventBuf::default().is_empty());
    }

    #[test]
    fn one_holds_exactly_that_event() {
        let b = EventBuf::one(ev(1));
        assert_eq!(&*b, &[ev(1)]);
    }

    #[test]
    fn push_keeps_order_up_to_capacity() {
        let mut b = EventBuf::new();
        b.push(ev(1));
        b.push(ev(2));
        assert_eq!(&*b, &[ev(1), ev(2)]);
        assert_eq!(b.into_iter().collect::<Vec<_>>(), vec![ev(1), ev(2)]);
    }

    #[test]
    #[cfg(debug_assertions)]
    #[should_panic(expected = "EventBuf overflow")]
    fn overflow_asserts_in_debug_builds() {
        let mut b = EventBuf::new();
        for t in 0..=MAX_EVENTS_PER_CALL as u64 {
            b.push(ev(t));
        }
    }

    fn at(t_ms: u64, phase: Phase) -> GestureEvent {
        GestureEvent { phase, ..ev(t_ms) }
    }

    #[test]
    fn overflow_never_drops_a_boundary_event_for_a_change() {
        // Review PERF-03, the policy itself (both build profiles).
        let full = |a: Phase, b: Phase| {
            let mut buf = EventBuf::new();
            buf.push_lossy(at(1, a));
            buf.push_lossy(at(2, b));
            buf
        };
        // Incoming Change is the one dropped.
        let mut b = full(Phase::Begin, Phase::End);
        b.push_lossy(at(3, Phase::Change));
        assert_eq!(&*b, &[at(1, Phase::Begin), at(2, Phase::End)]);
        // Incoming End evicts the buffered Change, not the Begin.
        let mut b = full(Phase::Begin, Phase::Change);
        b.push_lossy(at(3, Phase::End));
        assert_eq!(&*b, &[at(1, Phase::Begin), at(3, Phase::End)]);
        // Oldest Change goes first.
        let mut b = full(Phase::Change, Phase::Change);
        b.push_lossy(at(3, Phase::Cancel));
        assert_eq!(&*b, &[at(2, Phase::Change), at(3, Phase::Cancel)]);
        // Boundaries only: the oldest is dropped, the newest state kept.
        let mut b = full(Phase::Begin, Phase::Discrete);
        b.push_lossy(at(3, Phase::End));
        assert_eq!(&*b, &[at(2, Phase::Discrete), at(3, Phase::End)]);
    }

    #[test]
    #[cfg(not(debug_assertions))]
    fn overflow_does_not_panic_in_release_builds() {
        let mut b = EventBuf::new();
        for t in 0..=MAX_EVENTS_PER_CALL as u64 {
            b.push(ev(t));
        }
        let kept: Vec<u64> = b.into_iter().map(|e| e.t.0 / 1000).collect();
        assert_eq!(kept, vec![0, 1], "the incoming Change is the one dropped");
    }
}
