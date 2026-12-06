//! Engine output. Consumed by `mp-actions` and tee'd to the UI (gesture log / sandbox).

use std::ops::Deref;

use arrayvec::ArrayVec;
use mp_core::geom::Direction;
use mp_core::{Micros, Vec2};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Phase {
    Begin,
    Change,
    End,
    /// Ended without effect (e.g. drag cancelled by device loss). Mapper must still release buttons.
    Cancel,
    /// One-shot gesture (tap, swipe, edge swipe …).
    Discrete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ClickKind {
    Secondary,
    /// Physical click with three fingers.
    Middle,
    /// Deep press on pressure-capable pads (LookUp = force_click).
    Force,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum RotateDir {
    Clockwise,
    CounterClockwise,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum GestureKind {
    /// One-finger motion, only when `pointer_engine = macpadify`. mm.
    PointerMove {
        delta: Vec2,
    },
    Tap {
        fingers: u8,
    },
    DoubleTap {
        fingers: u8,
    },
    Click {
        kind: ClickKind,
    },
    /// Two-finger pan in mm of raw finger motion (the mapper applies natural scrolling).
    /// `momentum` marks synthesized inertia frames. Only when `scroll_engine = macpadify`.
    Scroll {
        delta: Vec2,
        momentum: bool,
    },
    /// Two-finger horizontal page swipe (macOS "Scroll left or right with two fingers").
    PageSwipe {
        dir: Direction,
        fingers: u8,
    },
    /// Relative scale change since previous event (1.0 = none).
    Pinch {
        scale: f32,
    },
    Rotate {
        dir: RotateDir,
    },
    Swipe {
        fingers: u8,
        dir: Direction,
    },
    /// Two-finger swipe inward from the right edge.
    EdgeSwipeFromRight,
    /// Thumb + three fingers. `inward = true` = pinch (Launchpad), false = spread (Show Desktop).
    ThumbPinch {
        inward: bool,
    },
    /// Three-finger drag. `delta` in mm, zero on Begin/End.
    Drag {
        delta: Vec2,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct GestureEvent {
    pub t: Micros,
    pub phase: Phase,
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
/// ever did, debug builds assert, and release builds log an error and drop the oldest event. The
/// newest event carries the latest state (for example the End that releases a button), so it is
/// the one kept.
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
        if self.0.is_full() {
            debug_assert!(
                false,
                "EventBuf overflow: more than {MAX_EVENTS_PER_CALL} events in one call"
            );
            log::error!("gesture event buffer overflow; oldest event dropped");
            self.0.remove(0);
        }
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

    #[test]
    #[cfg(not(debug_assertions))]
    fn overflow_drops_the_oldest_event_in_release_builds() {
        let mut b = EventBuf::new();
        for t in 0..=MAX_EVENTS_PER_CALL as u64 {
            b.push(ev(t));
        }
        let kept: Vec<u64> = b.into_iter().map(|e| e.t.0 / 1000).collect();
        assert_eq!(kept, vec![1, 2], "newest events survive, oldest dropped");
    }
}
