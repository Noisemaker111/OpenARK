//! Where the ground is, so the map can grey what lies under it. The server traces its own world on a
//! grid ([`GRID`] each way) and lists ARK's own indoor zones; both travel in `atlas.json` as
//! `"ground"`, and the client asks [`Ground::below`] about every marker it draws.
//!
//! Heights are three characters each, row by row from the north-west: `(z + 524288) / 4` in base 64,
//! `AAA` where nothing was hit. Checked against The Island's level files, 256 squares a side put 3 of
//! 4,521 resource places on the wrong side compared with 1,024.

/// Grid points along each side of the map.
pub const GRID: usize = 256;
/// How far under the lowest ground around it something must be. On The Island nothing changes between
/// 3 m and 30 m; this leaves room for gullies narrower than a grid square.
pub const DEPTH_CM: f32 = 800.0;

const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const LOWEST: f32 = 524_288.0;
const STEP_Z: f32 = 4.0;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Ground {
    /// World x, y of the grid's first point.
    pub origin: [f32; 2],
    /// World distance between points, along x and y.
    pub step: [f32; 2],
    pub cols: usize,
    /// Ground height at each point, `NaN` where there is none.
    pub heights: Vec<f32>,
    /// ARK's indoor zones (`ABiomeZoneVolume` with `bIsOutside` off): lowest and highest corner.
    pub caves: Vec<[f32; 6]>,
    /// The whole map lies under a roof, as Aberration does, so only the caves count.
    pub roofed: bool,
}

impl Ground {
    fn at(&self, col: isize, row: isize) -> f32 {
        if col < 0 || row < 0 || col as usize >= self.cols {
            return f32::NAN;
        }
        self.heights.get(row as usize * self.cols + col as usize).copied().unwrap_or(f32::NAN)
    }

    /// The lowest of the four grid points around a place, `None` where one of them is missing.
    pub fn floor(&self, x: f32, y: f32) -> Option<f32> {
        let col = ((x - self.origin[0]) / self.step[0]).floor() as isize;
        let row = ((y - self.origin[1]) / self.step[1]).floor() as isize;
        let around = [self.at(col, row), self.at(col + 1, row), self.at(col, row + 1), self.at(col + 1, row + 1)];
        around.iter().all(|z| z.is_finite()).then(|| around.into_iter().fold(f32::MAX, f32::min))
    }

    /// Whether a place is under ground or in a cave.
    pub fn below(&self, [x, y, z]: [f32; 3]) -> bool {
        self.caves.iter().any(|c| x >= c[0] && y >= c[1] && z >= c[2] && x <= c[3] && y <= c[4] && z <= c[5])
            || (!self.roofed && self.floor(x, y).is_some_and(|floor| z < floor - DEPTH_CM))
    }

    /// Sets [`roofed`](Self::roofed) from places that players reach: when most are under the roof,
    /// being under it says nothing.
    pub fn judge_roof(&mut self, places: impl Iterator<Item = [f32; 3]>) {
        self.roofed = false;
        let (mut under, mut all) = (0usize, 0usize);
        for p in places {
            all += 1;
            under += usize::from(self.floor(p[0], p[1]).is_some_and(|floor| p[2] < floor - DEPTH_CM));
        }
        self.roofed = under * 2 > all;
    }

    /// The `"ground"` object of `atlas.json`.
    pub fn to_json(&self) -> String {
        let mut heights = String::with_capacity(self.heights.len() * 3);
        for z in &self.heights {
            let n = if z.is_finite() { (((z + LOWEST) / STEP_Z).round() as i64).clamp(1, (1 << 18) - 1) as usize } else { 0 };
            for shift in [12, 6, 0] {
                heights.push(DIGITS[(n >> shift) & 63] as char);
            }
        }
        let caves: Vec<String> = self.caves.iter().map(|c| format!("[{:.0},{:.0},{:.0},{:.0},{:.0},{:.0}]", c[0], c[1], c[2], c[3], c[4], c[5])).collect();
        format!(
            "{{\"x\":{:.1},\"y\":{:.1},\"step_x\":{:.3},\"step_y\":{:.3},\"cols\":{},\"heights\":\"{heights}\",\"caves\":[{}]}}",
            self.origin[0],
            self.origin[1],
            self.step[0],
            self.step[1],
            self.cols,
            caves.join(",")
        )
    }

    /// Reads what [`to_json`](Self::to_json) wrote; `None` when the grid is not whole.
    pub fn decode(origin: [f32; 2], step: [f32; 2], cols: usize, heights: &str, caves: Vec<[f32; 6]>) -> Option<Self> {
        let digit = |b: u8| DIGITS.iter().position(|&d| d == b);
        let raw = heights.as_bytes();
        if cols < 2 || raw.is_empty() || !raw.len().is_multiple_of(cols * 3) || step.iter().any(|s| !(s.is_finite() && *s > 0.0)) {
            return None;
        }
        let heights = raw
            .as_chunks::<3>()
            .0
            .iter()
            .map(|c| {
                let n = (digit(c[0])? << 12) | (digit(c[1])? << 6) | digit(c[2])?;
                Some(if n == 0 { f32::NAN } else { n as f32 * STEP_Z - LOWEST })
            })
            .collect::<Option<Vec<f32>>>()?;
        Some(Self { origin, step, cols, heights, caves, roofed: false })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A plain at 1000 with a sea floor at -9000 along its east edge.
    fn plain() -> Ground {
        let heights = (0..16).map(|i| if i % 4 == 3 { -9_000.0 } else { 1_000.0 }).collect();
        Ground { origin: [0.0, 0.0], step: [100.0, 100.0], cols: 4, heights, caves: vec![[50.0, 50.0, 900.0, 80.0, 80.0, 1_200.0]], roofed: false }
    }

    #[test]
    fn under_the_ground_and_inside_a_cave_are_below_and_a_cliff_foot_is_not() {
        let g = plain();
        assert!(!g.below([120.0, 120.0, 1_000.0]));
        assert!(!g.below([120.0, 120.0, 400.0]), "a gully between two points");
        assert!(g.below([120.0, 120.0, -3_000.0]));
        assert!(g.below([60.0, 60.0, 1_000.0]), "in ARK's own indoor zone");
        assert!(!g.below([250.0, 120.0, -8_900.0]), "on the sea floor at the foot of the cliff");
        assert!(!g.below([9_000.0, 120.0, -50_000.0]), "off the grid nothing is known");
    }

    #[test]
    fn a_map_that_is_all_under_a_roof_greys_only_its_caves() {
        let mut g = plain();
        g.judge_roof([[120.0, 120.0, -3_000.0], [110.0, 150.0, -4_000.0], [120.0, 120.0, 1_000.0]].into_iter());
        assert!(g.roofed && !g.below([120.0, 120.0, -3_000.0]) && g.below([60.0, 60.0, 1_000.0]));
        g.judge_roof([[120.0, 120.0, 1_000.0]].into_iter());
        assert!(!g.roofed);
    }

    #[test]
    fn the_grid_survives_the_trip() {
        let mut g = plain();
        g.heights[5] = f32::NAN;
        let json = g.to_json();
        let heights = json.split("\"heights\":\"").nth(1).unwrap().split('"').next().unwrap();
        let back = Ground::decode(g.origin, g.step, g.cols, heights, g.caves.clone()).unwrap();
        for (a, b) in g.heights.iter().zip(&back.heights) {
            assert!((a - b).abs() <= 2.0 || (a.is_nan() && b.is_nan()));
        }
        assert_eq!(Ground::decode([0.0; 2], [100.0; 2], 4, &heights[..9], vec![]), None);
        assert_eq!(Ground::decode([0.0; 2], [100.0; 2], 4, &heights.replace('A', "!"), vec![]), None);
    }
}
