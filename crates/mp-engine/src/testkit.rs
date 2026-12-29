//! Synthetic frame scripts for tests and the mock platform (docs/TESTING.md §4).
//!
//! ```
//! use mp_engine::testkit::Script;
//! use mp_core::Vec2;
//! let frames = Script::new()
//!     .down(&[Vec2::new(30.0, 30.0), Vec2::new(45.0, 30.0), Vec2::new(60.0, 30.0)])
//!     .hold_ms(60)
//!     .move_all(Vec2::new(20.0, 0.0), 200)
//!     .up_all()
//!     .frames();
//! assert!(frames.len() > 20);
//! ```

use mp_core::{Contact, ContactPhase, Contacts, DeviceId, Frame, Micros, Vec2};

/// Report period of a typical PTP (~100 Hz → 8–10 ms; the reference notes ~10 ms).
pub const FRAME_INTERVAL_MS: u64 = 8;

/// Builder for a synthetic frame sequence on the mock device.
pub struct Script {
    t: Micros,
    contacts: Contacts,
    next_id: u32,
    frames: Vec<Frame>,
    button: bool,
}

impl Default for Script {
    fn default() -> Self {
        Self::new()
    }
}

impl Script {
    /// An empty script at time zero.
    pub fn new() -> Self {
        Script {
            t: Micros::ZERO,
            contacts: Contacts::new(),
            next_id: 0,
            frames: Vec::new(),
            button: false,
        }
    }

    fn emit(&mut self) {
        self.frames.push(Frame {
            device: DeviceId(1),
            t: self.t,
            contacts: self.contacts.clone(),
            button: self.button,
        });
        self.contacts.retain(|c| c.phase != ContactPhase::Up);
        for c in &mut self.contacts {
            c.phase = ContactPhase::Move;
        }
        self.t = self.t + Micros::from_ms(FRAME_INTERVAL_MS);
    }

    /// Put new fingers down at the given positions (mm).
    pub fn down(mut self, at: &[Vec2]) -> Self {
        for p in at {
            self.contacts.push(Contact {
                id: self.next_id,
                pos: *p,
                phase: ContactPhase::Down,
                confidence: true,
                size: None,
                pressure: None,
            });
            self.next_id += 1;
        }
        self.emit();
        self
    }

    /// Keep fingers still for `ms`.
    pub fn hold_ms(mut self, ms: u64) -> Self {
        for _ in 0..(ms / FRAME_INTERVAL_MS).max(1) {
            self.emit();
        }
        self
    }

    /// Move every finger by `delta` linearly over `ms`.
    pub fn move_all(mut self, delta: Vec2, ms: u64) -> Self {
        let steps = (ms / FRAME_INTERVAL_MS).max(1);
        let step = delta.scale(1.0 / steps as f32);
        for _ in 0..steps {
            for c in &mut self.contacts {
                c.pos += step;
            }
            self.emit();
        }
        self
    }

    /// Move finger `i` alone by `delta` linearly over `ms`.
    pub fn move_one(self, i: usize, delta: Vec2, ms: u64) -> Self {
        let mut by = vec![Vec2::ZERO; self.contacts.len()];
        by[i] = delta;
        self.move_each(&by, ms)
    }

    /// Move the first finger by `by[0]`, the second by `by[1]` and so on, linearly over `ms`.
    pub fn move_each(mut self, by: &[Vec2], ms: u64) -> Self {
        let steps = (ms / FRAME_INTERVAL_MS).max(1);
        for _ in 0..steps {
            for (c, d) in self.contacts.iter_mut().zip(by) {
                c.pos += d.scale(1.0 / steps as f32);
            }
            self.emit();
        }
        self
    }

    /// Move every finger `mm` straight away from the middle of the hand (towards it when
    /// negative), linearly over `ms`.
    pub fn spread(self, mm: f32, ms: u64) -> Self {
        let n = self.contacts.len() as f32;
        let middle = self
            .contacts
            .iter()
            .fold(Vec2::ZERO, |sum, c| sum + c.pos)
            .scale(1.0 / n);
        let by: Vec<Vec2> = self
            .contacts
            .iter()
            .map(|c| (c.pos - middle).scale(mm / (c.pos - middle).length()))
            .collect();
        self.move_each(&by, ms)
    }

    /// Press or release the physical button, emitting one frame.
    pub fn press(mut self, down: bool) -> Self {
        self.button = down;
        self.emit();
        self
    }

    /// Lift the most recently placed `n` fingers.
    pub fn up(mut self, n: usize) -> Self {
        let len = self.contacts.len();
        for c in self.contacts.iter_mut().skip(len.saturating_sub(n)) {
            c.phase = ContactPhase::Up;
        }
        self.emit();
        self
    }

    /// Lift every finger.
    pub fn up_all(self) -> Self {
        let n = self.contacts.len();
        self.up(n)
    }

    /// The frames built so far.
    pub fn frames(self) -> Vec<Frame> {
        self.frames
    }
}
