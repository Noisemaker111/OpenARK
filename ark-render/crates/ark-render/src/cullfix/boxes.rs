//! Boxes around what a draw contains.

/// Room (game units, cm) for leaves and branches that the wind moves past the box the engine keeps for them.
const SWAY: f32 = 60.0;

/// Centre, half size, and the first and last plant inside, as `test.hlsl` reads it.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub(crate) struct Bounds {
    pub centre: [f32; 3],
    pub half: [f32; 3],
    pub plants: [u32; 2],
}

impl Bounds {
    fn checked(self) -> Option<Self> {
        let sane = self.centre.iter().chain(&self.half).all(|v| v.is_finite()) && self.half.iter().all(|h| *h >= 0.0);
        sane.then(|| Self { half: self.half.map(|h| h + SWAY), ..self })
    }

    /// The engine's `FBoxSphereBounds` (centre, half size) of a whole object, already in the world.
    pub fn world(b: [[f32; 3]; 2]) -> Option<Self> {
        Self { centre: b[0], half: b[1], plants: [0, u32::MAX] }.checked()
    }

    /// This box, placed by the engine's row-vector matrix.
    pub fn moved(self, m: &[[f32; 4]; 4]) -> Option<Self> {
        let sum = |i: usize, v: [f32; 3], f: fn(f32) -> f32| (0..3).map(|r| v[r] * f(m[r][i])).sum::<f32>();
        Self {
            centre: std::array::from_fn(|i| sum(i, self.centre, |x| x) + m[3][i]),
            half: std::array::from_fn(|i| sum(i, self.half, f32::abs)),
            ..self
        }
        .checked()
    }
}

/// ARK's `FExpandedUniqueOctreeNode`: a box around a run of a clump's plants, and up to eight nodes that split that run.
/// A tree lists its leaves first and its root last.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Node {
    pub low: [f32; 3],
    pub high: [f32; 3],
    pub valid: u32,
    /// -1 where there is none.
    pub children: [i32; 8],
    pub leaf: u32,
    pub first: i32,
    pub last: i32,
    pub query: i32,
}

impl Node {
    fn bounds(&self) -> Bounds {
        Bounds {
            centre: std::array::from_fn(|i| (self.low[i] + self.high[i]) * 0.5),
            half: std::array::from_fn(|i| (self.high[i] - self.low[i]) * 0.5),
            plants: [self.first as u32, self.last as u32],
        }
    }

    /// The children that hold any of `first..=last`; `None` when the children do not share out exactly this node's run.
    fn split(&self, tree: &[Node], first: i32, last: i32) -> Option<([usize; 8], usize)> {
        let (mut kept, mut n, mut plants) = ([0; 8], 0, 0);
        for i in self.children.into_iter().filter(|i| *i >= 0) {
            let c = tree.get(i as usize)?;
            if c.first < self.first || c.last > self.last || c.last < c.first {
                return None;
            }
            plants += c.last - c.first + 1;
            if c.first <= last && c.last >= first {
                kept[n] = i as usize;
                n += 1;
            }
        }
        (n > 0 && plants == self.last - self.first + 1).then_some((kept, n))
    }
}

/// Fills `out` with boxes that together hold plants `first..=last`, as small as `out` has room for and
/// in plant order, and says how many.
/// `None` when the tree does not hold them all (plants added since it was built) or makes no sense.
pub(crate) fn cover(tree: &[Node], first: i32, last: i32, out: &mut [Bounds]) -> Option<usize> {
    let root = tree.last()?;
    if first < root.first || last > root.last || last < first || out.is_empty() {
        return None;
    }
    let mut open = [0usize; 64];
    open[0] = tree.len() - 1;
    let room = out.len().min(open.len());
    // `open[..done]` stay as they are; `open[done..count]` may still be split. No real tree needs this many steps.
    let (mut done, mut count, mut steps) = (0, 1, 0);
    while done < count && steps < 4096 {
        steps += 1;
        match tree[open[done]].split(tree, first, last) {
            Some((kept, n)) if count - 1 + n <= room => {
                count -= 1;
                open[done] = open[count];
                open[count..count + n].copy_from_slice(&kept[..n]);
                count += n;
            }
            _ => done += 1,
        }
    }
    open[..count].sort_unstable_by_key(|i| tree[*i].first);
    for (o, i) in out.iter_mut().zip(&open[..count]) {
        *o = tree[*i].bounds();
    }
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A clump of `n` plants in a row, one unit apart: leaves of 4, then parents of 4 nodes each.
    fn row(n: i32) -> Vec<Node> {
        let boxed = |first: i32, last: i32, kids: std::ops::Range<usize>| Node {
            low: [first as f32, 0.0, 0.0],
            high: [last as f32 + 1.0, 1.0, 2.0],
            valid: 1,
            // Out of order and with gaps, as the game's are.
            children: std::array::from_fn(|i| if i % 2 == 1 { kids.clone().rev().nth(i / 2).map_or(-1, |k| k as i32) } else { -1 }),
            leaf: kids.is_empty() as u32,
            first,
            last,
            query: -1,
        };
        let mut levels = vec![(0..n).step_by(4).map(|f| boxed(f, (f + 3).min(n - 1), 0..0)).collect::<Vec<_>>()];
        while levels[0].len() > 1 {
            let below = &levels[0];
            let up = (0..below.len()).step_by(4).map(|i| {
                let j = (i + 3).min(below.len() - 1);
                boxed(below[i].first, below[j].last, i..j + 1)
            });
            let up = up.collect();
            levels.insert(0, up);
        }
        // Leaves first, the root last, as the game's are.
        let mut below = 0;
        let mut out = vec![];
        for level in levels.into_iter().rev() {
            let here = out.len() as i32;
            out.extend(level.into_iter().map(|mut v| {
                v.children.iter_mut().filter(|c| **c >= 0).for_each(|c| *c += below);
                v
            }));
            below = here;
        }
        out
    }

    #[test]
    fn every_plant_of_a_run_is_inside_the_boxes() {
        let tree = row(1000);
        let mut out = [Bounds::default(); 24];
        for (first, last) in [(0, 999), (0, 0), (999, 999), (3, 4), (17, 260), (500, 531), (1, 998)] {
            let n = cover(&tree, first, last, &mut out).unwrap();
            assert!((1..=24).contains(&n));
            for plant in first..=last {
                let x = plant as f32 + 0.5;
                assert!(out[..n].iter().any(|b| (x - b.centre[0]).abs() <= b.half[0] && (b.plants[0]..=b.plants[1]).contains(&(plant as u32))), "plant {plant} of {first}..={last}");
            }
            assert!(out[..n].windows(2).all(|w| w[0].plants[1] < w[1].plants[0]), "in plant order, none twice");
        }
        // A short run gets boxes near its own size, not the clump's.
        let n = cover(&tree, 500, 507, &mut out).unwrap();
        assert!(out[..n].iter().map(|b| b.half[0] * 2.0).sum::<f32>() <= 16.0);
    }

    #[test]
    fn children_that_miss_a_plant_are_not_used() {
        let mut tree = row(64);
        let root = tree.len() - 1;
        let whole = tree[root].bounds();
        tree[root].children[1] = -1;
        let mut out = [Bounds::default(); 24];
        assert_eq!(cover(&tree, 0, 63, &mut out), Some(1));
        assert_eq!(out[0], whole);
        assert_eq!(size_of::<Node>(), 76);
    }

    #[test]
    fn a_run_the_tree_does_not_hold_is_refused() {
        let tree = row(100);
        let mut out = [Bounds::default(); 24];
        assert_eq!(cover(&tree, 90, 100, &mut out), None);
        assert_eq!(cover(&tree, 5, 4, &mut out), None);
        assert_eq!(cover(&[], 0, 0, &mut out), None);
    }

    #[test]
    fn a_turned_box_still_holds_its_corners() {
        let (s, c) = (0.7f32.sin() * 2.0, 0.7f32.cos() * 2.0);
        let m = [[c, s, 0.0, 0.0], [-s, c, 0.0, 0.0], [0.0, 0.0, 2.0, 0.0], [100.0, -50.0, 7.0, 1.0]];
        let b = Bounds { centre: [3.0, 4.0, 5.0], half: [10.0, 1.0, 2.0], plants: [0, 0] };
        let w = b.moved(&m).unwrap();
        for i in 0..8 {
            let p: [f32; 3] = std::array::from_fn(|a| b.centre[a] + if i >> a & 1 == 1 { b.half[a] } else { -b.half[a] });
            for a in 0..3 {
                let q = (0..3).map(|r| p[r] * m[r][a]).sum::<f32>() + m[3][a];
                assert!((q - w.centre[a]).abs() <= w.half[a] - SWAY + 1e-3);
            }
        }
        assert_eq!(Bounds { half: [f32::NAN; 3], ..b }.moved(&m), None);
    }
}
