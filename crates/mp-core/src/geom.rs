use serde::{Deserialize, Serialize};

pub const MM_PER_INCH: f32 = 25.4;

/// 2D vector in millimetres (touchpad space, +y = down) unless stated otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const ZERO: Vec2 = Vec2 { x: 0.0, y: 0.0 };

    pub const fn new(x: f32, y: f32) -> Self {
        Vec2 { x, y }
    }

    pub fn length(self) -> f32 {
        self.x.hypot(self.y)
    }

    pub fn scale(self, k: f32) -> Vec2 {
        Vec2::new(self.x * k, self.y * k)
    }

    pub fn dist(self, other: Vec2) -> f32 {
        (self - other).length()
    }

    /// Angle in radians, atan2(y, x).
    pub fn angle(self) -> f32 {
        self.y.atan2(self.x)
    }
}

impl std::ops::Add for Vec2 {
    type Output = Vec2;
    fn add(self, r: Vec2) -> Vec2 {
        Vec2::new(self.x + r.x, self.y + r.y)
    }
}

impl std::ops::Sub for Vec2 {
    type Output = Vec2;
    fn sub(self, r: Vec2) -> Vec2 {
        Vec2::new(self.x - r.x, self.y - r.y)
    }
}

impl std::ops::AddAssign for Vec2 {
    fn add_assign(&mut self, r: Vec2) {
        self.x += r.x;
        self.y += r.y;
    }
}

/// Cardinal direction of a swipe in touchpad space.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}
