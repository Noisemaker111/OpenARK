//! Every draw a view is about to make that has a box, worked out before the engine records any of them.
//!
//! The engine runs a pass's first commands while its other threads still record the rest, so the boxes can't be
//! collected from the recording. The view's own lists are complete by then: the moving meshes (plants and ground, for
//! ARK) and the visible fixed meshes (buildings, rocks).

use game_toolkit::ptr::GamePtr;

use super::boxes::{self, Bounds, Node};
use super::{MAX_BOXES, MAX_SLOTS, Slot, at, read};

/// `FScene::StaticMeshes`
const SCENE_STATIC_MESHES: usize = 0x1bd0;
/// `FViewInfo`
mod view {
    /// `StaticMeshVisibilityMap`: four words in place, then a pointer when there are more, then the bit count.
    pub const FIXED_VISIBLE: usize = 0xde0;
    pub const DYNAMIC_MESHES: usize = 0x13e0;
}
/// `FMeshBatch::Elements`: one element in place, then a pointer when there are more, then the count.
mod batch {
    pub const MORE: usize = 0x70;
    pub const COUNT: usize = 0x78;
}
/// `FMeshBatchElement`
mod element {
    pub const SIZE: usize = 0x70;
    pub const INDEX_BUFFER: usize = 0x10;
    pub const RUNS: usize = 0x18;
    pub const REALTIME: usize = 0x28;
    pub const INDIRECT: usize = 0x30;
    pub const FIRST_INDEX: usize = 0x48;
    pub const TRIANGLES: usize = 0x4c;
    pub const INSTANCES: usize = 0x50;
}
/// `FStaticMesh`
mod fixed {
    pub const PRIMITIVE: usize = 0xb8;
    pub const SHADOW_ONLY: usize = 0xc4;
}
/// `FPrimitiveSceneInfo::Proxy`
const PRIMITIVE_PROXY: usize = 0x28;
/// `FPrimitiveSceneProxy`
mod proxy {
    pub const LOCAL_TO_WORLD: usize = 0x60;
    pub const BOUNDS: usize = 0xa0;
    /// `FHierarchicalStaticMeshSceneProxy::OctreeRef`. ARK leaves the engine's own `ClusterTree` beside it empty.
    pub const PLANT_TREE: usize = 0x2f0;
}
/// `FMeshBatchAndRelevance`: solid, and part of the main pass.
const SOLID_IN_MAIN_PASS: usize = 3;
/// Boxes per draw: enough to follow a run of plants across a hillside without one box swallowing the hill.
const BOXES_PER_DRAW: usize = 24;

/// The vtables of the two kinds of moving mesh that have trustworthy boxes.
#[derive(Clone, Copy)]
pub(super) struct Kinds {
    pub plants: usize,
    pub ground: usize,
}

/// Draws and their boxes, and where to find each draw again while it is recorded.
#[derive(Default)]
pub(crate) struct Draws {
    pub slots: Vec<Slot>,
    pub boxes: Vec<Bounds>,
    found: Table,
    /// The clump whose runs were boxed last, and its first draw.
    last_runs: Option<((usize, usize, usize), usize)>,
}

/// Mesh element address -> its first draw and how many follow: an open-addressed table.
#[derive(Default)]
struct Table {
    rows: Vec<(usize, u32, u32)>,
    used: usize,
}

impl Table {
    fn place(&self, key: usize) -> usize {
        (key >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 40 & (self.rows.len() - 1)
    }

    fn clear(&mut self) {
        self.used = 0;
        if self.rows.is_empty() {
            self.rows.resize(4096, (0, 0, 0));
        }
        self.rows.fill((0, 0, 0));
    }

    fn put(&mut self, key: usize, first: u32, count: u32) {
        if (self.used + 1) * 2 > self.rows.len() {
            let old = std::mem::take(&mut self.rows);
            self.rows.resize((old.len() * 2).max(4096), (0, 0, 0));
            self.used = 0;
            old.into_iter().filter(|r| r.0 != 0).for_each(|(k, f, n)| self.put(k, f, n));
        }
        let mut i = self.place(key);
        while self.rows[i].0 != 0 && self.rows[i].0 != key {
            i = (i + 1) & (self.rows.len() - 1);
        }
        self.used += (self.rows[i].0 == 0) as usize;
        self.rows[i] = (key, first, count);
    }

    fn get(&self, key: usize) -> Option<(u32, u32)> {
        if self.rows.is_empty() {
            return None;
        }
        let mut i = self.place(key);
        while self.rows[i].0 != 0 {
            if self.rows[i].0 == key {
                return Some((self.rows[i].1, self.rows[i].2));
            }
            i = (i + 1) & (self.rows.len() - 1);
        }
        None
    }
}

/// The address of a mesh's element.
pub(super) fn element_of(mesh: usize, index: i32) -> Option<usize> {
    let m = at(mesh)?;
    let count: i32 = m.read_at(batch::COUNT)?;
    let more: usize = m.read_at(batch::MORE)?;
    (0..count).contains(&index).then_some((if more == 0 { mesh } else { more }) + index as usize * element::SIZE)
}

fn elements(mesh: usize) -> impl Iterator<Item = usize> {
    (0..).map_while(move |i| element_of(mesh, i))
}

/// A game array as a slice.
///
/// # Safety
/// `address` holds `count` finished `T`s that stay put while the result is used.
unsafe fn slice<'a, T>(address: usize, count: usize) -> Option<&'a [T]> {
    if count == 0 {
        return Some(&[]);
    }
    // SAFETY: the caller's promise.
    Some(unsafe { std::slice::from_raw_parts(GamePtr::<T>::new(address)?.as_ptr(), count) })
}

impl Draws {
    /// The draws of a mesh element, in the order the engine records them.
    pub fn of(&self, element: usize) -> Option<(u32, &[Slot])> {
        let (first, count) = self.found.get(element)?;
        Some((first, self.slots.get(first as usize..(first + count) as usize)?))
    }

    /// Fills the list for one view.
    ///
    /// # Safety
    /// The render thread, after the engine has worked out what the view shows and before anything it shows is freed.
    pub(super) unsafe fn gather(&mut self, scene: usize, view: usize, kinds: Kinds) -> Option<()> {
        self.slots.clear();
        self.boxes.clear();
        self.found.clear();
        self.last_runs = None;
        let v = at(view)?;
        let (moving, count) = v.read_at::<(usize, i32)>(view::DYNAMIC_MESHES)?;
        // SAFETY: `FMeshBatchAndRelevance { Mesh, Proxy, flags }`, complete since the view was set up.
        for &[mesh, owner, flags] in unsafe { slice::<[usize; 3]>(moving, count.max(0) as usize)? } {
            if flags & SOLID_IN_MAIN_PASS != SOLID_IN_MAIN_PASS {
                continue;
            }
            match read::<usize>(owner, 0) {
                Some(kind) if kind == kinds.plants => {
                    for e in elements(mesh) {
                        // SAFETY: a clump the view shows. One that makes no sense stays off the list.
                        unsafe { self.plants(owner, e) };
                    }
                }
                // One object per patch of ground.
                Some(kind) if kind == kinds.ground => {
                    self.whole(owner, mesh);
                }
                _ => {}
            }
        }
        let bits: i32 = v.read_at(view::FIXED_VISIBLE + 0x18)?;
        let more: usize = v.read_at(view::FIXED_VISIBLE + 0x10)?;
        let words = if more == 0 { view + view::FIXED_VISIBLE } else { more };
        let (meshes, mesh_count) = read::<(usize, i32)>(scene, SCENE_STATIC_MESHES)?;
        let bits = bits.min(mesh_count).max(0) as usize;
        // SAFETY: the view's own bits and the scene's list of fixed meshes, one bit each.
        let (words, meshes) = unsafe { (slice::<u32>(words, bits.div_ceil(32))?, slice::<usize>(meshes, bits)?) };
        for (w, word) in words.iter().enumerate() {
            let mut left = *word;
            while left != 0 {
                let id = w * 32 + left.trailing_zeros() as usize;
                left &= left - 1;
                let Some(&mesh) = meshes.get(id) else { break };
                if read::<u8>(mesh, fixed::SHADOW_ONLY) == Some(0)
                    && let Some(owner) = read(mesh, fixed::PRIMITIVE).and_then(|p| read(p, PRIMITIVE_PROXY))
                {
                    self.whole(owner, mesh);
                }
            }
        }
        Some(())
    }

    /// A mesh inside one box: its owner's.
    fn whole(&mut self, owner: usize, mesh: usize) -> Option<()> {
        let mut first_box = None;
        for e in elements(mesh) {
            let e_at = at(e)?;
            let plain = [element::RUNS, element::REALTIME, element::INDIRECT].iter().all(|off| e_at.read_at::<usize>(*off) == Some(0));
            if !plain || e_at.read_at::<usize>(element::INDEX_BUFFER)? == 0 || self.slots.len() >= MAX_SLOTS || self.boxes.len() >= MAX_BOXES {
                continue;
            }
            if first_box.is_none() {
                let b = Bounds::world(read(owner, proxy::BOUNDS)?)?;
                first_box = Some(self.boxes.len() as u32);
                self.boxes.push(b);
            }
            let slot = Slot {
                indices: e_at.read_at::<u32>(element::TRIANGLES)? * 3,
                instances: e_at.read_at(element::INSTANCES)?,
                first_index: e_at.read_at(element::FIRST_INDEX)?,
                first_box: first_box?,
                boxes: 1,
                ..Slot::default()
            };
            self.found.put(e, self.slots.len() as u32, 1);
            self.slots.push(slot);
        }
        Some(())
    }

    /// A clump's draws: one for every run of plants, each in the clump's own boxes around that run.
    ///
    /// # Safety
    /// As [`Self::gather`].
    unsafe fn plants(&mut self, owner: usize, e: usize) -> Option<()> {
        let e_at = at(e)?;
        let (runs, count): (usize, u32) = (e_at.read_at(element::RUNS)?, e_at.read_at(element::INSTANCES)?);
        if runs == 0 || e_at.read_at::<usize>(element::REALTIME)? != 0 || e_at.read_at::<usize>(element::INDEX_BUFFER)? == 0 {
            return None;
        }
        let count = count as usize;
        if self.slots.len() + count > MAX_SLOTS {
            return None;
        }
        // SAFETY: pairs of first and last plant, made with the element.
        let runs = unsafe { slice::<[u32; 2]>(runs, count)? };
        let (nodes, node_count) = read::<(usize, i32)>(read(owner, proxy::PLANT_TREE)?, 0)?;
        // SAFETY: the clump's own finished tree, kept alive by the object being drawn.
        let tree = unsafe { slice::<Node>(nodes, node_count.max(0) as usize)? };
        let to_world: [[f32; 4]; 4] = read(owner, proxy::LOCAL_TO_WORLD)?;
        let (indices, first_index) = (e_at.read_at::<u32>(element::TRIANGLES)? * 3, e_at.read_at(element::FIRST_INDEX)?);
        let start = self.slots.len();
        // A clump's materials share its runs, so their draws share the boxes. Other draws may have come in between.
        let these = (owner, runs.as_ptr().addr(), count);
        let same = self.last_runs.filter(|l| l.0 == these).map(|l| l.1);
        for (i, &[first, last]) in runs.iter().enumerate() {
            let (first_box, boxes) = match same {
                Some(s) => (self.slots[s + i].first_box, self.slots[s + i].boxes),
                None => self.around(tree, first, last, &to_world).unwrap_or((0, 0)),
            };
            let its = &self.boxes[first_box as usize..(first_box + boxes) as usize];
            let fits = its.first().zip(its.last()).is_none_or(|(a, z)| a.plants[1] >= first && z.plants[0] <= last);
            let boxes = if fits { boxes } else { 0 };
            if !fits {
                super::odd_rows(if same.is_some() { "shared" } else { "own" }, first, last, its);
            }
            self.slots.push(Slot { indices, instances: last.wrapping_sub(first).wrapping_add(1), first_index, base_vertex: 0, first_instance: first, first_box, boxes, unused: 0 });
        }
        self.last_runs = Some((these, same.unwrap_or(start)));
        self.found.put(e, start as u32, count as u32);
        Some(())
    }

    /// Boxes around plants `first..=last`; `None` leaves the draw as it is.
    fn around(&mut self, tree: &[Node], first: u32, last: u32, to_world: &[[f32; 4]; 4]) -> Option<(u32, u32)> {
        let mut out = [Bounds::default(); BOXES_PER_DRAW];
        let n = boxes::cover(tree, first as i32, last as i32, &mut out)?;
        if self.boxes.len() + n > MAX_BOXES {
            return None;
        }
        let in_order = out[..n].windows(2).all(|w| w[0].plants[1] < w[1].plants[0]);
        if !in_order || out[0].plants[1] < first || out[n - 1].plants[0] > last || out[..n].iter().any(|b| b.plants[0] > b.plants[1]) {
            super::odd_rows("tree", first, last, &out[..n]);
            return None;
        }
        let start = self.boxes.len();
        for b in &out[..n] {
            match b.moved(to_world) {
                Some(b) => self.boxes.push(b),
                None => {
                    self.boxes.truncate(start);
                    return None;
                }
            }
        }
        Some((start as u32, n as u32))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_element_is_found_again_and_no_other() {
        let mut t = Table::default();
        assert_eq!(t.get(0x70), None);
        for _ in 0..2 {
            t.clear();
            (1..9000usize).for_each(|i| t.put(i * 0x70, i as u32, 3));
            assert!((1..9000).all(|i| t.get(i * 0x70) == Some((i as u32, 3))));
            assert!((9000..12000).all(|i| t.get(i * 0x70).is_none()));
        }
        t.clear();
        assert_eq!(t.get(0x70), None);
    }

    /// Memory laid out as the game's: a view with one clump of two materials and one fixed mesh.
    #[test]
    fn a_view_gives_one_draw_per_run_and_per_fixed_mesh() {
        const KINDS: Kinds = Kinds { plants: 0x111110, ground: 0x222220 };
        // The engine's threads fill the list in any order: a patch of ground can land between a clump's two materials.
        fn put<T: Copy>(m: &mut [u64], off: usize, v: T) {
            assert!(at(m.as_ptr().expose_provenance()).unwrap().write_at(off, v));
        }
        fn address<T>(m: &[T]) -> usize {
            m.as_ptr().expose_provenance()
        }
        let node = |x: f32, children: [i32; 8], first, last| Node { low: [x, 0.0, 0.0], high: [x + 100.0, 100.0, 100.0], valid: 1, children, leaf: 0, first, last, query: -1 };
        let tree = [node(0.0, [-1; 8], 0, 9), node(5000.0, [-1; 8], 10, 19), node(0.0, [0, -1, 1, -1, -1, -1, -1, -1], 0, 19)];
        let tree_array = [address(&tree) as u64, 3];
        let runs = [[2u32, 5], [12, 19]];
        let mut clump = vec![0u64; 0x80];
        put(&mut clump, 0, KINDS.plants);
        put(&mut clump, proxy::PLANT_TREE, address(&tree_array));
        put(&mut clump, proxy::LOCAL_TO_WORLD, [[1.0f32, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0], [7.0, 0.0, 0.0, 1.0]]);
        let mut wall = vec![0u64; 0x80];
        put(&mut wall, proxy::BOUNDS, [[1.0f32, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        let mut primitive = vec![0u64; 0x20];
        put(&mut primitive, PRIMITIVE_PROXY, address(&wall));
        let mesh = |triangles: u32, instances: u32, runs: usize| {
            let mut m = vec![0u64; 0x20];
            put(&mut m, element::INDEX_BUFFER, 0x33330usize);
            put(&mut m, element::RUNS, runs);
            put(&mut m, element::TRIANGLES, triangles);
            put(&mut m, element::INSTANCES, instances);
            put(&mut m, batch::COUNT, 1i32);
            m
        };
        let (bark, leaves, mut fixed) = (mesh(100, 2, address(&runs)), mesh(40, 2, address(&runs)), mesh(12, 1, 0));
        put(&mut fixed, fixed::PRIMITIVE, address(&primitive));
        let other = mesh(7, 1, 0);
        let mut ground = wall.clone();
        put(&mut ground, 0, KINDS.ground);
        let patch = mesh(50, 1, 0);
        let moving = [[address(&bark), address(&clump), 3], [address(&patch), address(&ground), 3], [address(&leaves), address(&clump), 3], [address(&other), address(&wall), 3], [address(&bark), address(&clump), 1]];
        let fixed_list = [0usize, 0, address(&fixed)];
        let (mut view, mut scene) = (vec![0u64; 0x300], vec![0u64; 0x400]);
        put(&mut view, view::DYNAMIC_MESHES, (address(&moving), 5i32));
        put(&mut view, view::FIXED_VISIBLE, 0b100u32);
        put(&mut view, view::FIXED_VISIBLE + 0x18, 3i32);
        put(&mut scene, SCENE_STATIC_MESHES, (address(&fixed_list), 3i32));

        let mut d = Draws::default();
        for _ in 0..2 {
            unsafe { d.gather(address(&scene), address(&view), KINDS) }.unwrap();
            assert_eq!(d.slots.len(), 6);
            let (first, bark_draws) = d.of(address(&bark)).unwrap();
            assert_eq!(first, 0);
            assert_eq!(bark_draws.iter().map(|s| (s.indices, s.first_instance, s.instances)).collect::<Vec<_>>(), [(300, 2, 4), (300, 12, 8)]);
            let (_, leaf_draws) = d.of(address(&leaves)).unwrap();
            assert_eq!(leaf_draws.iter().map(|s| (s.indices, s.first_box, s.boxes)).collect::<Vec<_>>(), bark_draws.iter().map(|s| (120, s.first_box, s.boxes)).collect::<Vec<_>>());
            let far = d.boxes[bark_draws[1].first_box as usize];
            assert_eq!(far.centre, [5057.0, 50.0, 50.0]);
            let (_, fixed_draws) = d.of(address(&fixed)).unwrap();
            assert_eq!((fixed_draws[0].indices, d.boxes[fixed_draws[0].first_box as usize].centre), (36, [1.0, 2.0, 3.0]));
            assert!(d.of(address(&other)).is_none(), "a mesh whose box can't be trusted is left alone");
        }
    }
}
