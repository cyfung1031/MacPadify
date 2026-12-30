//! Where the pictures of the windows go when the windows of one app are shown side by side
//! (`windows/app_windows.rs`). Portable, so it is tested everywhere.

/// A rectangle in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Tile {
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width.
    pub w: i32,
    /// Height.
    pub h: i32,
}

impl Tile {
    /// Whether the point is inside.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        (self.x..self.x + self.w).contains(&x) && (self.y..self.y + self.h).contains(&y)
    }
}

/// Tiles in rows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Grid {
    /// One per window, in the order given.
    pub tiles: Vec<Tile>,
    /// Tiles in a full row.
    pub columns: usize,
}

/// A key that moves the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// To the previous window.
    Left,
    /// To the next window.
    Right,
    /// A row up.
    Up,
    /// A row down.
    Down,
}

/// Places windows of `sizes` in an area of `w` × `h` pixels: as large as they get with one scale for
/// all, never larger than they are, in centred rows. Every tile has `gap` around it and room for a
/// title of height `label` below.
pub fn arrange(w: i32, h: i32, sizes: &[(i32, i32)], gap: i32, label: i32) -> Grid {
    let n = sizes.len();
    let cell = |columns: usize| {
        let rows = n.div_ceil(columns) as i32;
        let columns = columns as i32;
        (
            ((w - gap * (columns + 1)) / columns).max(1),
            ((h - (gap + label) * rows - gap) / rows).max(1),
        )
    };
    let fit = |(cw, ch): (i32, i32)| {
        sizes
            .iter()
            .map(|&(sw, sh)| {
                let x = f64::from(cw) / f64::from(sw.max(1));
                x.min(f64::from(ch) / f64::from(sh.max(1)))
            })
            .fold(1.0, f64::min)
    };
    let Some(columns) =
        (1..=n).max_by(|a, b| fit(cell(*a)).total_cmp(&fit(cell(*b))).then(b.cmp(a)))
    else {
        return Grid::default();
    };
    let (cw, ch) = cell(columns);
    let scale = fit((cw, ch));
    let tiles = sizes
        .iter()
        .enumerate()
        .map(|(i, &(sw, sh))| {
            let row = i / columns;
            let in_row = columns.min(n - row * columns) as i32;
            let left = (w - in_row * cw - (in_row - 1) * gap) / 2;
            let scaled = |v: i32| ((f64::from(v.max(1)) * scale) as i32).max(1);
            let (tw, th) = (scaled(sw), scaled(sh));
            Tile {
                x: left + (i % columns) as i32 * (cw + gap) + (cw - tw) / 2,
                y: gap + row as i32 * (ch + gap + label) + (ch - th) / 2,
                w: tw,
                h: th,
            }
        })
        .collect();
    Grid { tiles, columns }
}

impl Grid {
    /// The tile that `step` leads to from tile `at`. It stays where there is none.
    pub fn step(&self, at: usize, step: Step) -> usize {
        let last = self.tiles.len().saturating_sub(1);
        match step {
            Step::Left => at.saturating_sub(1),
            Step::Right => (at + 1).min(last),
            Step::Up => at.checked_sub(self.columns).unwrap_or(at),
            // From a full row to a shorter last one: its last tile.
            Step::Down if at / self.columns.max(1) < last / self.columns.max(1) => {
                (at + self.columns).min(last)
            }
            Step::Down => at,
        }
    }

    /// The tile under a point.
    pub fn at(&self, x: i32, y: i32) -> Option<usize> {
        self.tiles.iter().position(|t| t.contains(x, y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_stay_inside_and_apart_and_keep_their_shape() {
        let shapes = [(1600, 900), (800, 1000), (400, 300), (2500, 1400)];
        for n in 1..=30 {
            let sizes: Vec<_> = (0..n).map(|i| shapes[i % shapes.len()]).collect();
            let g = arrange(1920, 1040, &sizes, 24, 28);
            assert_eq!(g.tiles.len(), n);
            for (i, t) in g.tiles.iter().enumerate() {
                assert!(t.x >= 24 && t.x + t.w <= 1920 - 24, "{n} {i} {t:?}");
                assert!(t.y >= 24 && t.y + t.h + 28 <= 1040, "{n} {i} {t:?}");
                let (sw, sh) = sizes[i];
                assert!(t.w <= sw && t.h <= sh, "never enlarged");
                let shape = f64::from(t.w * sh) / f64::from(t.h * sw);
                assert!((0.95..1.05).contains(&shape), "{n} {i} {shape}");
                for other in &g.tiles[..i] {
                    let beside = other.x + other.w <= t.x || t.x + t.w <= other.x;
                    let below = other.y + other.h + 28 <= t.y || t.y + t.h + 28 <= other.y;
                    assert!(beside || below, "{n} {i}");
                }
            }
        }
    }

    #[test]
    fn wide_windows_of_a_wide_screen_go_side_by_side() {
        assert_eq!(arrange(1920, 1040, &[(1000, 1000); 2], 24, 28).columns, 2);
        assert_eq!(arrange(1000, 1900, &[(1900, 1000); 2], 24, 28).columns, 1);
        assert_eq!(arrange(100, 100, &[], 24, 28), Grid::default());
        // Far too small an area is no reason to fail.
        assert_eq!(arrange(10, 10, &[(800, 600); 9], 24, 28).tiles.len(), 9);
    }

    #[test]
    fn the_keys_walk_over_every_tile() {
        let g = Grid {
            tiles: vec![Tile::default(); 5],
            columns: 3,
        };
        for (at, step, want) in [
            (0, Step::Left, 0),
            (0, Step::Right, 1),
            (4, Step::Right, 4),
            (0, Step::Down, 3),
            (2, Step::Down, 4),
            (4, Step::Down, 4),
            (4, Step::Up, 1),
            (1, Step::Up, 1),
        ] {
            assert_eq!(g.step(at, step), want, "{at} {step:?}");
        }
    }

    #[test]
    fn a_point_finds_its_tile() {
        let g = arrange(1000, 500, &[(300, 200), (300, 200)], 20, 20);
        let t = g.tiles[1];
        assert_eq!(g.at(t.x, t.y), Some(1));
        assert_eq!(g.at(t.x + t.w, t.y), None);
        assert_eq!(g.at(0, 0), None);
    }
}
