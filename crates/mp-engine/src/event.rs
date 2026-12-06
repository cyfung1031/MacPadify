//! Engine output. Consumed by `mp-actions` and tee'd to the UI (gesture log / sandbox).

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
