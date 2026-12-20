//! Offline client-world prototype: compact immutable landscape heightfield store + exact
//! accelerated spatial queries on real ASE data, proven against brute force over the
//! identical inputs with identical per-section evaluation and identical result order.
//!
//! Subproblem (chosen from the brief): TheIsland `landscapesublevel.umap` carries 729
//! `ULandscapeHeightfieldCollisionComponent` exports (27x27 tiles of 255x255 samples).
//! Queries: (1) all terrain sections under a world XY point, in export order, with the
//! exact surface point / face / material of the PhysX heightfield triangulation;
//! (2) the topmost such hit; (3) all sections whose world XY AABB overlaps a query rect.
//!
//! Design:
//! - Compact store: per section a small header (full f32 transform incl. full quaternion --
//!   the 12 B xyz-packed quaternion is *not* used because reconstructing `w` by sqrt is
//!   not bit-exact) plus flat arrays shared by all sections: `heights: Vec<i16>` and
//!   `flags: Vec<u8>` (material0 in low 7 bits, tessellation/diagonal bit in bit 7) are
//!   dense. Material1 is adaptive per section, chosen losslessly at build: `Equal`
//!   (mat1 == mat0 for every sample: zero storage), `Sparse` (exception list, 5 B/entry:
//!   u32 sample index + u8 value, binary-searched), or `Dense` (1 B/sample). On TheIsland
//!   every section is `Equal` (mat1 == mat0 on all 47,403,225 samples, measured), so the
//!   store is 3 B/sample + headers vs the cooked 4 B/sample `PxHeightFieldSample` payload.
//! - Acceleration: an immutable CSR uniform grid over world XY. Each section is registered
//!   in every cell its world AABB covers, in ascending section order, so a cell's candidate
//!   list is already in export order. Point queries test only that cell's candidates;
//!   rect queries gather overlapped cells, deduplicate and sort by section index.
//!   Candidate pruning is the *only* difference from brute force: both paths call the same
//!   `section_height` on the same compact arrays, so any mismatch is a pruning bug.
//!   Inclusivity (points exactly on tile/cell edges belong to every touching section/cell)
//!   is preserved on both paths by construction and tested.
//! - Operation counting: every candidate test (inverse transform + bounds) and every
//!   triangle barycentric test is counted, per path. Reported numbers are counts from
//!   this run, not wall-time ratios. Wall times are printed separately and labelled.
//!
//! Correctness cross-checks inside this binary:
//! - accelerated == brute force, bit-for-bit (f32 `to_bits`), including result order;
//! - compact == reference computed directly from the original `PxHeightField`
//!   `cell_triangles` of the extracted exports (proves the compaction is lossless);
//! - `--selftest` synthetic cases with independently computed expectations (planar
//!   heights, diagonal selection, material holes, rotated/scaled/negative tiles,
//!   shared-edge points, validation rejections, and a deliberately broken grid that
//!   must be detected -- the failing control).
//!
//! Exit codes: 0 = all comparisons equal, 1 = a comparison mismatched, 2 = input/usage
//! error (including a map with no heightfields, e.g. a foliage-only sublevel).
//!
//! Usage:
//!   client_world_heightfield --selftest
//!   client_world_heightfield --umap <landscapesublevel.umap> [--cell 8192] [--points-around-margin]
//!                            [--seed N] [--broken-grid] [--out <json>]
//!
//! Not covered (unverified here): runtime integration into the client (PhysX/UE query
//! semantics beyond the vertical heightfield surface defined above), non-landscape
//! queries (HISM/foliage, structures), and peak RSS (the source package bytes are held
//! during extraction and dropped before queries; peak is not measured).

use std::process::ExitCode;
use std::time::Instant;

use ark_physics::math::{Aabb, Quat, Transform, Vec3};
use ark_physics::physx::{PxHeightField, UE4_LANDSCAPE_ZSCALE};
use ark_physics::{PackageCollision, extract_package_collision};

const MATERIAL_HOLE: u8 = 127;

// ---------------------------------------------------------------------------
// Compact immutable store
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct RawSection {
    rows: u32,
    cols: u32,
    collision_scale: f32,
    transform: Transform,
    heights: Vec<i16>,
    /// Per sample: material0 (low 7 bits) | tessellation flag << 7.
    flags: Vec<u8>,
    /// Per sample: material1 (7 bits).
    mat1: Vec<u8>,
}

/// Material1 storage mode, chosen losslessly per section at build.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mat1Mode {
    /// mat1 == mat0 for every sample (zero storage).
    Equal,
    /// 1 B/sample dense array.
    Dense,
    /// Exception list (sample index + value), binary-searched; 5 B/entry.
    Sparse,
}

#[derive(Clone, Copy, Debug)]
struct Section {
    rows: u32,
    cols: u32,
    collision_scale: f32,
    transform: Transform,
    height_off: u32,
    flags_off: u32,
    /// Dense: offset into `mat1`. Sparse: offset into the exception arrays. Equal: unused.
    mat1_off: u32,
    mat1_mode: Mat1Mode,
    /// Sparse exception count (0 for other modes).
    mat1_exc_count: u32,
}

struct CompactWorld {
    sections: Vec<Section>,
    heights: Vec<i16>,
    flags: Vec<u8>,
    /// Dense-mode material1 bytes (sections in `Mat1Mode::Dense` only).
    mat1: Vec<u8>,
    /// Sparse-mode exceptions (sections in `Mat1Mode::Sparse` only), sample indices ascending.
    mat1_exc_idx: Vec<u32>,
    mat1_exc_val: Vec<u8>,
    /// World-space AABB per section, section order.
    aabbs: Vec<Aabb>,
    names: Vec<String>,
    mat_stats: MatStats,
}

#[derive(Clone, Copy, Debug, Default)]
struct MatStats {
    samples: u64,
    mat0_nonzero: u64,
    mat1_differs_mat0: u64,
    tess_set: u64,
    mat0_hole: u64,
    mat1_hole: u64,
}

fn validate_raw(index: usize, s: &RawSection) -> Result<(), String> {
    let bad = |why: String| format!("section {index}: {why}");
    if s.rows < 2 || s.cols < 2 {
        return Err(bad(format!(
            "grid {}x{} too small (need >= 2x2 samples)",
            s.rows, s.cols
        )));
    }
    let expected = (s.rows as usize)
        .checked_mul(s.cols as usize)
        .ok_or_else(|| bad("grid size overflow".into()))?;
    if s.heights.len() != expected || s.flags.len() != expected || s.mat1.len() != expected {
        return Err(bad(format!(
            "sample arrays heights={} flags={} mat1={} != rows*cols={expected}",
            s.heights.len(),
            s.flags.len(),
            s.mat1.len()
        )));
    }
    if !s.collision_scale.is_finite() || s.collision_scale <= 0.0 {
        return Err(bad(format!(
            "collision_scale {} not finite and positive",
            s.collision_scale
        )));
    }
    let t = s.transform;
    let vals = [
        t.translation.x,
        t.translation.y,
        t.translation.z,
        t.rotation.x,
        t.rotation.y,
        t.rotation.z,
        t.rotation.w,
        t.scale.x,
        t.scale.y,
        t.scale.z,
    ];
    if vals.iter().any(|v| !v.is_finite()) {
        return Err(bad("transform contains a non-finite component".into()));
    }
    if t.scale.x.abs() <= 0.0 || t.scale.y.abs() <= 0.0 || t.scale.z.abs() <= 0.0 {
        return Err(bad(format!("transform scale {:?} has a zero component", t.scale)));
    }
    Ok(())
}

fn build_compact(raw: Vec<RawSection>, names: Vec<String>) -> Result<CompactWorld, String> {
    let mut sections = Vec::with_capacity(raw.len());
    // Capacity doubles on growth and can erase the entire saving. The decoded
    // source already tells us exactly how many immutable samples we need.
    let samples = raw.iter().try_fold(0usize, |n, section| n.checked_add(section.heights.len()))
        .filter(|&n| u32::try_from(n).is_ok()).ok_or("sample offset overflow")?;
    let mut heights = Vec::with_capacity(samples);
    let mut flags = Vec::with_capacity(samples);
    let mut mat1 = Vec::new();
    let mut mat1_exc_idx: Vec<u32> = Vec::new();
    let mut mat1_exc_val: Vec<u8> = Vec::new();
    let mut aabbs = Vec::with_capacity(raw.len());
    let mut stats = MatStats::default();
    for (i, s) in raw.iter().enumerate() {
        validate_raw(i, s)?;
        let n = s.heights.len();
        let fits = |v: usize| u32::try_from(v).map_err(|_| format!("section {i}: sample offset overflow"));
        let height_off = fits(heights.len())?;
        let flags_off = fits(flags.len())?;
        for k in 0..n {
            let m0 = s.flags[k] & 0x7f;
            let m1 = s.mat1[k] & 0x7f;
            stats.samples += 1;
            if m0 != 0 {
                stats.mat0_nonzero += 1;
            }
            if m1 != m0 {
                stats.mat1_differs_mat0 += 1;
            }
            if s.flags[k] & 0x80 != 0 {
                stats.tess_set += 1;
            }
            if m0 == MATERIAL_HOLE {
                stats.mat0_hole += 1;
            }
            if m1 == MATERIAL_HOLE {
                stats.mat1_hole += 1;
            }
        }
        // World AABB from the local heightfield bounds definition (rows/cols/scale/Z range).
        let hf_min_z = s.heights.iter().copied().min().unwrap_or(0) as f32 * UE4_LANDSCAPE_ZSCALE;
        let hf_max_z = s.heights.iter().copied().max().unwrap_or(0) as f32 * UE4_LANDSCAPE_ZSCALE;
        let local = Aabb::new(
            Vec3::new(0.0, 0.0, hf_min_z),
            Vec3::new(
                (s.rows - 1) as f32 * s.collision_scale,
                (s.cols - 1) as f32 * s.collision_scale,
                hf_max_z,
            ),
        );
        aabbs.push(local.transformed(s.transform));
        // Adaptive lossless material1 encoding for this section.
        let mat0_of = |k: usize| s.flags[k] & 0x7f;
        let diffs: Vec<usize> = (0..n).filter(|&k| (s.mat1[k] & 0x7f) != mat0_of(k)).collect();
        let (mode, count) = if diffs.is_empty() {
            (Mat1Mode::Equal, 0u32)
        } else if diffs.len() * 5 < n {
            (Mat1Mode::Sparse, diffs.len() as u32)
        } else {
            (Mat1Mode::Dense, 0u32)
        };
        let sec_mat1_off = match mode {
            Mat1Mode::Equal => 0,
            Mat1Mode::Dense => fits(mat1.len())?,
            Mat1Mode::Sparse => fits(mat1_exc_idx.len())?,
        };
        sections.push(Section {
            rows: s.rows,
            cols: s.cols,
            collision_scale: s.collision_scale,
            transform: s.transform,
            height_off,
            flags_off,
            mat1_off: sec_mat1_off,
            mat1_mode: mode,
            mat1_exc_count: count,
        });
        heights.extend_from_slice(&s.heights);
        flags.extend_from_slice(&s.flags);
        match mode {
            Mat1Mode::Equal => {}
            Mat1Mode::Dense => mat1.extend(s.mat1.iter().map(|m| m & 0x7f)),
            Mat1Mode::Sparse => {
                for k in diffs {
                    mat1_exc_idx.push(k as u32);
                    mat1_exc_val.push(s.mat1[k] & 0x7f);
                }
            }
        }
    }
    if names.len() != sections.len() {
        return Err(format!(
            "name count {} != section count {}",
            names.len(),
            sections.len()
        ));
    }
    Ok(CompactWorld {
        sections,
        heights,
        flags,
        mat1,
        mat1_exc_idx,
        mat1_exc_val,
        aabbs,
        names,
        mat_stats: stats,
    })
}

impl CompactWorld {
    fn sample_count(&self) -> usize {
        self.heights.len()
    }

    /// Allocated capacities, including slack and string headers. Grid is separate.
    /// Excludes allocator metadata and transient extraction/verification buffers.
    fn store_bytes(&self) -> u64 {
        size_of::<Self>() as u64
            + self.sections.capacity() as u64 * size_of::<Section>() as u64
            + self.aabbs.capacity() as u64 * size_of::<Aabb>() as u64
            + self.heights.capacity() as u64 * size_of::<i16>() as u64
            + self.flags.capacity() as u64
            + self.mat1.capacity() as u64
            + self.mat1_exc_idx.capacity() as u64 * 4
            + self.mat1_exc_val.capacity() as u64
            + self.names.capacity() as u64 * size_of::<String>() as u64
            + self.names.iter().map(|n| n.capacity() as u64).sum::<u64>()
    }

    fn world_bounds_xy(&self) -> Option<(f32, f32, f32, f32)> {
        let mut it = self.aabbs.iter();
        let first = it.next()?;
        let (mut minx, mut miny, mut maxx, mut maxy) = (first.min.x, first.min.y, first.max.x, first.max.y);
        for a in it {
            minx = minx.min(a.min.x);
            miny = miny.min(a.min.y);
            maxx = maxx.max(a.max.x);
            maxy = maxy.max(a.max.y);
        }
        Some((minx, miny, maxx, maxy))
    }
}

// ---------------------------------------------------------------------------
// Exact per-section surface evaluation (shared by brute force and accelerated)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default)]
struct Ops {
    /// Candidate sections examined (inverse transform + bounds test).
    section_tests: u64,
    /// Heightfield cells located.
    cell_tests: u64,
    /// Triangle barycentric tests.
    tri_tests: u64,
    /// Sparse material1 binary searches performed.
    mat1_lookups: u64,
    /// Grid candidate ids gathered before dedup (rect queries).
    gathered: u64,
    /// Grid cells visited (rect queries).
    cells_visited: u64,
}

#[derive(Clone, Copy, Debug)]
struct Hit {
    section: u32,
    face_index: u32,
    material_index: u16,
    /// World-space surface point.
    point: Vec3,
}

fn hit_eq_bits(a: &Hit, b: &Hit) -> bool {
    a.section == b.section
        && a.face_index == b.face_index
        && a.material_index == b.material_index
        && a.point.x.to_bits() == b.point.x.to_bits()
        && a.point.y.to_bits() == b.point.y.to_bits()
        && a.point.z.to_bits() == b.point.z.to_bits()
}

fn hits_eq(a: &[Hit], b: &[Hit]) -> bool {
    a.len() == b.len() && a.iter().zip(b.iter()).all(|(x, y)| hit_eq_bits(x, y))
}

/// Barycentric height of triangle (a,b,c) at XY; edges inclusive, no epsilon.
fn bary_z(x: f32, y: f32, a: Vec3, b: Vec3, c: Vec3) -> Option<f32> {
    let denom = (b.y - c.y) * (a.x - c.x) + (c.x - b.x) * (a.y - c.y);
    if denom == 0.0 {
        return None;
    }
    let w0 = ((b.y - c.y) * (x - c.x) + (c.x - b.x) * (y - c.y)) / denom;
    let w1 = ((c.y - a.y) * (x - c.x) + (a.x - c.x) * (y - c.y)) / denom;
    let w2 = 1.0 - w0 - w1;
    if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
        return None;
    }
    Some(w0 * a.z + w1 * b.z + w2 * c.z)
}

impl CompactWorld {
    fn mat1_of(&self, sec: &Section, sample: u32, mat0: u8, ops: &mut Ops) -> u8 {
        match sec.mat1_mode {
            Mat1Mode::Equal => mat0,
            Mat1Mode::Dense => self.mat1[sec.mat1_off as usize + sample as usize],
            Mat1Mode::Sparse => {
                ops.mat1_lookups += 1;
                let lo = sec.mat1_off as usize;
                let hi = lo + sec.mat1_exc_count as usize;
                match self.mat1_exc_idx[lo..hi].binary_search(&sample) {
                    Ok(pos) => self.mat1_exc_val[lo + pos],
                    Err(_) => mat0,
                }
            }
        }
    }

    /// Exact surface hit of one section at a world XY point, or `None` if the point is
    /// outside the section or inside a material-hole triangle. Triangle/cell/diagonal/
    /// material semantics replicate `PxHeightField::cell_triangles`.
    fn section_height(&self, sec_idx: u32, world_xy: Vec3, ops: &mut Ops) -> Option<Hit> {
        ops.section_tests += 1;
        let sec = &self.sections[sec_idx as usize];
        let p = sec.transform.inverse_transform_point(world_xy);
        let s = sec.collision_scale;
        let max_x = (sec.rows - 1) as f32 * s;
        let max_y = (sec.cols - 1) as f32 * s;
        if !p.x.is_finite() || !p.y.is_finite() || p.x < 0.0 || p.x > max_x || p.y < 0.0 || p.y > max_y {
            return None;
        }
        ops.cell_tests += 1;
        let qx = ((p.x / s).floor() as i64).clamp(0, sec.rows as i64 - 2) as u32;
        let qy = ((p.y / s).floor() as i64).clamp(0, sec.cols as i64 - 2) as u32;
        let r = sec.rows - 2 - qx;
        let c = qy;
        let cols = sec.cols as usize;
        let at = |rr: u32, cc: u32| -> (Vec3, u8) {
            let base = rr as usize * cols + cc as usize;
            let h = self.heights[sec.height_off as usize + base];
            let v = Vec3::new(
                (sec.rows - 1 - rr) as f32 * s,
                cc as f32 * s,
                h as f32 * UE4_LANDSCAPE_ZSCALE,
            );
            (v, self.flags[sec.flags_off as usize + base])
        };
        let (v00, f00) = at(r, c); // (+X, 0)
        let (v10, _f10) = at(r + 1, c); // (0, 0)
        let (v01, _f01) = at(r, c + 1); // (+X, +Y)
        let (v11, _f11) = at(r + 1, c + 1); // (0, +Y)
        let mat0 = f00 & 0x7f;
        let mat1 = self.mat1_of(sec, (r as usize * cols + c as usize) as u32, mat0, ops);
        let face0 = (r * (sec.cols - 1) + c) * 2;
        let tris: [(Vec3, Vec3, Vec3, u8, u32); 2] = if f00 & 0x80 != 0 {
            [(v10, v00, v11, mat0, face0), (v00, v01, v11, mat1, face0 + 1)]
        } else {
            [(v10, v00, v01, mat0, face0), (v10, v01, v11, mat1, face0 + 1)]
        };
        for (a, b, cc, mat, face) in tris {
            if mat == MATERIAL_HOLE {
                continue;
            }
            ops.tri_tests += 1;
            if let Some(z) = bary_z(p.x, p.y, a, b, cc) {
                let point = sec.transform.transform_point(Vec3::new(p.x, p.y, z));
                return Some(Hit {
                    section: sec_idx,
                    face_index: face,
                    material_index: mat as u16,
                    point,
                });
            }
        }
        None
    }

    /// Reference: same evaluation directly from an extracted `PxHeightField`.
    fn reference_height(&self, sec_idx: u32, hf: &PxHeightField, world_xy: Vec3, ops: &mut Ops) -> Option<Hit> {
        ops.section_tests += 1;
        let sec = &self.sections[sec_idx as usize];
        let p = sec.transform.inverse_transform_point(world_xy);
        let s = hf.collision_scale;
        let max_x = (hf.rows - 1) as f32 * s;
        let max_y = (hf.columns - 1) as f32 * s;
        if !p.x.is_finite() || !p.y.is_finite() || p.x < 0.0 || p.x > max_x || p.y < 0.0 || p.y > max_y {
            return None;
        }
        ops.cell_tests += 1;
        let qx = ((p.x / s).floor() as i64).clamp(0, hf.rows as i64 - 2) as u32;
        let qy = ((p.y / s).floor() as i64).clamp(0, hf.columns as i64 - 2) as u32;
        for maybe in hf.cell_triangles(qx, qy) {
            if let Some((a, b, cc, mat, face)) = maybe {
                ops.tri_tests += 1;
                if let Some(z) = bary_z(p.x, p.y, a, b, cc) {
                    let point = sec.transform.transform_point(Vec3::new(p.x, p.y, z));
                    return Some(Hit {
                        section: sec_idx,
                        face_index: face,
                        material_index: mat,
                        point,
                    });
                }
            }
        }
        None
    }

    fn point_brute(&self, world_xy: Vec3, ops: &mut Ops) -> Vec<Hit> {
        let mut out = Vec::new();
        if !world_xy.x.is_finite() || !world_xy.y.is_finite() {
            return out;
        }
        for i in 0..self.sections.len() as u32 {
            if let Some(h) = self.section_height(i, world_xy, ops) {
                out.push(h);
            }
        }
        out
    }

    fn rect_brute(&self, min: Vec3, max: Vec3, ops: &mut Ops) -> Vec<u32> {
        let mut out = Vec::new();
        if !rect_valid(min, max) {
            return out;
        }
        for (i, a) in self.aabbs.iter().enumerate() {
            ops.section_tests += 1;
            if aabb_xy_overlaps(a, min, max) {
                out.push(i as u32);
            }
        }
        out
    }
}

fn rect_valid(min: Vec3, max: Vec3) -> bool {
    min.x.is_finite() && min.y.is_finite() && max.x.is_finite() && max.y.is_finite() && min.x <= max.x && min.y <= max.y
}

fn aabb_xy_overlaps(a: &Aabb, min: Vec3, max: Vec3) -> bool {
    a.min.x <= max.x && a.max.x >= min.x && a.min.y <= max.y && a.max.y >= min.y
}

/// Topmost hit = greatest world z; first in export order wins ties (strict `>`).
fn topmost(hits: &[Hit]) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for h in hits {
        if best.is_none_or(|b| h.point.z > b.point.z) {
            best = Some(*h);
        }
    }
    best
}

// ---------------------------------------------------------------------------
// CSR uniform grid (immutable after build)
// ---------------------------------------------------------------------------

struct Grid {
    origin_x: f32,
    origin_y: f32,
    cell: f32,
    nx: u32,
    ny: u32,
    offsets: Vec<u32>,
    entries: Vec<u32>,
}

impl Grid {
    fn build(world: &CompactWorld, cell: f32, broken: bool) -> Result<(Grid, u64), String> {
        if !cell.is_finite() || cell <= 0.0 {
            return Err(format!("cell size {cell} must be finite and positive"));
        }
        let (minx, miny, maxx, maxy) = match world.world_bounds_xy() {
            Some(b) => b,
            None => {
                return Ok((
                    Grid {
                        origin_x: 0.0,
                        origin_y: 0.0,
                        cell,
                        nx: 0,
                        ny: 0,
                        offsets: vec![0],
                        entries: Vec::new(),
                    },
                    0,
                ));
            }
        };
        let dimension = |span: f32| {
            let last = (span / cell).floor();
            if !(0.0..16_777_216.0).contains(&last) {
                return Err("grid exceeds the offline memory limit".to_string());
            }
            Ok(last as u32 + 1)
        };
        let nx = dimension(maxx - minx)?;
        let ny = dimension(maxy - miny)?;
        let ncells = (nx as usize)
            .checked_mul(ny as usize)
            .filter(|&n| n <= 16_777_216)
            .ok_or("grid cell count overflow")?;
        let range_of = |lo: f32, hi: f32, origin: f32, n: u32| -> (i64, i64) {
            let a = (((lo - origin) / cell).floor() as i64).clamp(0, n as i64 - 1);
            let b = (((hi - origin) / cell).floor() as i64).clamp(0, n as i64 - 1);
            (a, b)
        };
        let mut counts = vec![0u32; ncells];
        let mut regs: u64 = 0;
        for (i, a) in world.aabbs.iter().enumerate() {
            if broken && i % 2 == 1 {
                continue; // failing control only
            }
            let (cx0, cx1) = range_of(a.min.x, a.max.x, minx, nx);
            let (cy0, cy1) = range_of(a.min.y, a.max.y, miny, ny);
            for cy in cy0..=cy1 {
                for cx in cx0..=cx1 {
                    counts[(cy as u32 * nx + cx as u32) as usize] += 1;
                    regs += 1;
                    if regs > 64 * 1024 * 1024 {
                        return Err("grid entry budget exceeded".to_string());
                    }
                }
            }
        }
        let mut offsets = Vec::with_capacity(ncells + 1);
        let mut total: u32 = 0;
        for c in &counts {
            offsets.push(total);
            total = total.checked_add(*c).ok_or("grid entry overflow")?;
        }
        offsets.push(total);
        let mut entries = vec![0u32; total as usize];
        let mut cursor = offsets.clone();
        for (i, a) in world.aabbs.iter().enumerate() {
            if broken && i % 2 == 1 {
                continue;
            }
            let (cx0, cx1) = range_of(a.min.x, a.max.x, minx, nx);
            let (cy0, cy1) = range_of(a.min.y, a.max.y, miny, ny);
            for cy in cy0..=cy1 {
                for cx in cx0..=cx1 {
                    let idx = (cy as u32 * nx + cx as u32) as usize;
                    entries[cursor[idx] as usize] = i as u32;
                    cursor[idx] += 1;
                }
            }
        }
        Ok((
            Grid {
                origin_x: minx,
                origin_y: miny,
                cell,
                nx,
                ny,
                offsets,
                entries,
            },
            regs,
        ))
    }

    fn bytes(&self) -> u64 {
        (size_of::<Self>() + (self.offsets.capacity() + self.entries.capacity()) * 4) as u64
    }

    fn cell_of(&self, x: f32, y: f32) -> Option<(u32, u32)> {
        if self.nx == 0 || self.ny == 0 {
            return None;
        }
        let cx = ((x - self.origin_x) / self.cell).floor() as i64;
        let cy = ((y - self.origin_y) / self.cell).floor() as i64;
        if cx < 0 || cy < 0 || cx >= self.nx as i64 || cy >= self.ny as i64 {
            return None;
        }
        Some((cx as u32, cy as u32))
    }

    fn candidates_point(&self, p: Vec3) -> &[u32] {
        match self.cell_of(p.x, p.y) {
            Some((cx, cy)) => {
                let i = (cy * self.nx + cx) as usize;
                &self.entries[self.offsets[i] as usize..self.offsets[i + 1] as usize]
            }
            None => &[],
        }
    }

    fn point_accel(&self, world: &CompactWorld, world_xy: Vec3, ops: &mut Ops) -> Vec<Hit> {
        let mut out = Vec::new();
        if !world_xy.x.is_finite() || !world_xy.y.is_finite() {
            return out;
        }
        // Candidates are stored in ascending section order (CSR fill order).
        for &i in self.candidates_point(world_xy) {
            if let Some(h) = world.section_height(i, world_xy, ops) {
                out.push(h);
            }
        }
        out
    }

    fn rect_accel(&self, world: &CompactWorld, min: Vec3, max: Vec3, ops: &mut Ops) -> Vec<u32> {
        let mut out = Vec::new();
        if !rect_valid(min, max) || self.nx == 0 || self.ny == 0 {
            return out;
        }
        let cx0 = ((min.x - self.origin_x) / self.cell).floor() as i64;
        let cy0 = ((min.y - self.origin_y) / self.cell).floor() as i64;
        let cx1 = ((max.x - self.origin_x) / self.cell).floor() as i64;
        let cy1 = ((max.y - self.origin_y) / self.cell).floor() as i64;
        let (cx0, cx1) = (cx0.max(0), cx1.min(self.nx as i64 - 1));
        let (cy0, cy1) = (cy0.max(0), cy1.min(self.ny as i64 - 1));
        if cx0 > cx1 || cy0 > cy1 {
            return out;
        }
        let mut cand: Vec<u32> = Vec::new();
        for cy in cy0..=cy1 {
            for cx in cx0..=cx1 {
                ops.cells_visited += 1;
                let i = (cy as u32 * self.nx + cx as u32) as usize;
                let slice = &self.entries[self.offsets[i] as usize..self.offsets[i + 1] as usize];
                ops.gathered += slice.len() as u64;
                cand.extend_from_slice(slice);
            }
        }
        cand.sort_unstable();
        cand.dedup();
        for i in cand {
            ops.section_tests += 1;
            if aabb_xy_overlaps(&world.aabbs[i as usize], min, max) {
                out.push(i);
            }
        }
        out
    }
}

// ---------------------------------------------------------------------------
// Deterministic PRNG + query generation
// ---------------------------------------------------------------------------

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        // xorshift64*
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u64 << 24) as f32
    }
    fn range(&mut self, lo: f32, hi: f32) -> f32 {
        lo + (hi - lo) * self.unit()
    }
    fn pick(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
}

// ---------------------------------------------------------------------------
// Selftest (synthetic, independently computed expectations)
// ---------------------------------------------------------------------------

fn synth_raw(
    rows: u32,
    cols: u32,
    scale: f32,
    transform: Transform,
    heights: Vec<i16>,
    flags: Vec<u8>,
    mat1: Vec<u8>,
) -> RawSection {
    RawSection {
        rows,
        cols,
        collision_scale: scale,
        transform,
        heights,
        flags,
        mat1,
    }
}

fn grid_check(world: &CompactWorld, grid: &Grid, pts: &[Vec3], rects: &[(Vec3, Vec3)]) -> Result<(), String> {
    let mut bo = Ops::default();
    let mut ao = Ops::default();
    for p in pts {
        let b = world.point_brute(*p, &mut bo);
        let a = grid.point_accel(world, *p, &mut ao);
        if !hits_eq(&b, &a) {
            return Err(format!("point {p:?}: brute {} hits vs accel {} hits", b.len(), a.len()));
        }
        let (tb, ta) = (topmost(&b), topmost(&a));
        match (tb, ta) {
            (None, None) => {}
            (Some(x), Some(y)) if hit_eq_bits(&x, &y) => {}
            _ => return Err(format!("point {p:?}: topmost mismatch")),
        }
    }
    for (mn, mx) in rects {
        let b = world.rect_brute(*mn, *mx, &mut bo);
        let a = grid.rect_accel(world, *mn, *mx, &mut ao);
        if b != a {
            return Err(format!("rect {mn:?}..{mx:?}: brute {b:?} vs accel {a:?}"));
        }
    }
    Ok(())
}

fn selftest() -> Result<String, String> {
    let mut checks: Vec<String> = Vec::new();
    let mut rng = Rng(0xA428_8);

    // Planar tile: z = 0.25*x_local + 0.125*y_local exactly representable in i16/128 steps.
    // rows=9, cols=9, scale=10 -> local x in [0,80], y in [0,80]; sample(r,c): x=(8-r)*10, y=c*10.
    {
        let (rows, cols, scale) = (9u32, 9u32, 10.0f32);
        let mut heights = Vec::new();
        for r in 0..rows {
            for c in 0..cols {
                let x = (rows - 1 - r) as f32 * scale;
                let y = c as f32 * scale;
                // Stored height = z * 128, and z = 0.25x + 0.125y, so height = 32x + 16y (exact integers here).
                heights.push((32.0 * x + 16.0 * y) as i16);
            }
        }
        let raw = synth_raw(
            rows,
            cols,
            scale,
            Transform::IDENTITY,
            heights,
            vec![0; 81],
            vec![0; 81],
        );
        let world = build_compact(vec![raw], vec!["planar".into()])?;
        let grid = Grid::build(&world, 30.0, false)?.0;
        let mut pts = Vec::new();
        for _ in 0..200 {
            let (x, y) = (rng.range(-5.0, 85.0), rng.range(-5.0, 85.0));
            pts.push(Vec3::new(x, y, 0.0));
        }
        // Analytic planar expectation (independent of triangulation), tolerance for fp interp.
        let mut bo = Ops::default();
        for p in &pts {
            let hits = world.point_brute(*p, &mut bo);
            if p.x >= 0.0 && p.x <= 80.0 && p.y >= 0.0 && p.y <= 80.0 {
                if hits.len() != 1 {
                    return Err(format!("planar: expected 1 hit at {p:?}, got {}", hits.len()));
                }
                let expect_z = 0.25 * p.x + 0.125 * p.y;
                if (hits[0].point.z - expect_z).abs() > 1e-3 {
                    return Err(format!("planar: z {} != analytic {expect_z} at {p:?}", hits[0].point.z));
                }
            } else if !hits.is_empty() {
                return Err(format!("planar: expected miss outside at {p:?}"));
            }
        }
        grid_check(
            &world,
            &grid,
            &pts,
            &[(Vec3::new(0.0, 0.0, 0.0), Vec3::new(80.0, 80.0, 0.0))],
        )?;
        checks.push("planar analytic + grid agreement (200 pts)".into());
    }

    // Diagonal selection: single quad, only (+X,0) corner raised (z=1). Tess bit flips diagonal.
    {
        // rows=2, cols=2, scale=10. sample(0,0) is v00=(+X,0); heights row-major (r,c).
        let mk = |tess: bool| {
            let heights = vec![128i16, 0, 0, 0]; // (0,0)=128, (0,1)=0, (1,0)=0, (1,1)=0
            let mut flags = vec![0u8; 4];
            if tess {
                flags[0] |= 0x80;
            }
            let raw = synth_raw(2, 2, 10.0, Transform::IDENTITY, heights, flags, vec![0; 4]);
            build_compact(vec![raw], vec!["quad".into()]).unwrap()
        };
        let probe = Vec3::new(9.0, 0.5, 0.0);
        let mut ops = Ops::default();
        let z_no_tess = mk(false).point_brute(probe, &mut ops)[0].point.z;
        let z_tess = mk(true).point_brute(probe, &mut ops)[0].point.z;
        // tess=false: diag (10,0)-(0,10); tri (0,0),(10,0),(10,10) contains probe: z=0.95-? bary: weights...
        // tri (0,0)z0,(10,0)z1,(10,10)z0 at (9,0.5): w(10,0)=0.9 -> z=0.9 approx (solve: x=10*(w1+w2)=9, y=10*w2=0.5 -> w2=0.05,w1=0.85 -> z=0.85)
        // tess=true: diag (10,0)-(0,10) is the other? Actually tess=true diag (v00,v11)=((10,0),(0,10)) same line!
        // Recompute: tess=true tris (v10,v00,v11)=((0,0),(10,0),(0,10)) contains probe: w(10,0): x=10*w=9 ->0.9, y=10*w11=0.5->0.05, w0=0.05 -> z=0.9.
        if (z_no_tess - 0.85).abs() > 1e-4 || (z_tess - 0.9).abs() > 1e-4 {
            return Err(format!("diagonal: expected 0.85/0.90 got {z_no_tess}/{z_tess}"));
        }
        checks.push("diagonal (tess bit) selection matches hand-computed barycentric values".into());
    }

    // Material hole: tri1 material 127 -> points in tri1 miss, tri0 hit.
    {
        let heights = vec![0i16; 4];
        let flags = vec![0u8; 4]; // mat0=0
        let mat1 = vec![MATERIAL_HOLE, 0, 0, 0]; // sample(0,0).material1 = hole
        let raw = synth_raw(2, 2, 10.0, Transform::IDENTITY, heights, flags, mat1);
        let world = build_compact(vec![raw], vec!["hole".into()])?;
        let mut ops = Ops::default();
        // tess=false: tri0=(v10,v00,v01)=((0,0),(10,0),(10,10)); tri1=((0,0),(10,10),(0,10)).
        let in_tri1 = world.point_brute(Vec3::new(1.0, 9.0, 0.0), &mut ops);
        let in_tri0 = world.point_brute(Vec3::new(9.0, 1.0, 0.0), &mut ops);
        if !in_tri1.is_empty() {
            return Err("hole: point in hole triangle must miss".into());
        }
        if in_tri0.len() != 1 || in_tri0[0].material_index != 0 {
            return Err("hole: point in solid triangle must hit with material 0".into());
        }
        checks.push("material-hole triangle misses, solid triangle hits".into());
    }

    // Overlapping + rotated + scaled + negative tiles; shared-edge order; rects.
    {
        let plane_heights = |rows: u32, cols: u32, scale: f32, base: i16| -> Vec<i16> {
            let mut h = Vec::new();
            for r in 0..rows {
                for c in 0..cols {
                    let x = (rows - 1 - r) as f32 * scale;
                    let y = c as f32 * scale;
                    h.push(base + (x + 2.0 * y) as i16);
                }
            }
            h
        };
        let yaw45 = Quat::from_axis_angle(Vec3::Z, std::f32::consts::FRAC_PI_4);
        let yaw90 = Quat::from_axis_angle(Vec3::Z, std::f32::consts::FRAC_PI_2);
        let sections = vec![
            // idx0: axis tile at origin, span [0,80]^2 (world, scale 1)
            synth_raw(
                9,
                9,
                10.0,
                Transform::from_translation(Vec3::ZERO),
                plane_heights(9, 9, 10.0, 0),
                vec![0; 81],
                vec![0; 81],
            ),
            // idx1: adjacent tile sharing edge x=80, span x [80,160]
            synth_raw(
                9,
                9,
                10.0,
                Transform::from_translation(Vec3::new(80.0, 0.0, 0.0)),
                plane_heights(9, 9, 10.0, 0),
                vec![0; 81],
                vec![0; 81],
            ),
            // idx2: overlapping tile raised in z, same footprint as idx0
            synth_raw(
                9,
                9,
                10.0,
                Transform::from_translation(Vec3::new(0.0, 0.0, 500.0)),
                plane_heights(9, 9, 10.0, 0),
                vec![0; 81],
                vec![0; 81],
            ),
            // idx3: 45-degree yaw tile in negative territory
            synth_raw(
                5,
                5,
                10.0,
                Transform::new(Vec3::new(-120.0, -60.0, 10.0), yaw45, Vec3::ONE),
                plane_heights(5, 5, 10.0, 7),
                vec![0; 25],
                vec![0; 25],
            ),
            // idx4: 90-degree yaw + uniform scale 2 tile
            synth_raw(
                5,
                5,
                10.0,
                Transform::new(Vec3::new(200.0, -100.0, 0.0), yaw90, Vec3::splat(2.0)),
                plane_heights(5, 5, 10.0, 3),
                vec![0; 25],
                vec![0; 25],
            ),
        ];
        let names: Vec<String> = (0..5).map(|i| format!("s{i}")).collect();
        let world = build_compact(sections, names)?;
        // Deliberately unaligned cell size (tiles span 80/40 world units; cell 33).
        let grid = Grid::build(&world, 33.0, false)?.0;
        let mut pts = Vec::new();
        for _ in 0..800 {
            pts.push(Vec3::new(rng.range(-260.0, 340.0), rng.range(-260.0, 340.0), 0.0));
        }
        // Shared edge x=80 between idx0 and idx1 (and idx2 overlaps idx0): order must be [0,1,2] filtered.
        pts.push(Vec3::new(80.0, 40.0, 0.0));
        pts.push(Vec3::new(80.0, 80.0, 0.0)); // shared corner
        pts.push(Vec3::new(0.0, 0.0, 0.0)); // corner of idx0/idx2
        let rects = vec![
            (Vec3::new(-10.0, -10.0, 0.0), Vec3::new(90.0, 90.0, 0.0)),
            (Vec3::new(80.0, 0.0, 0.0), Vec3::new(80.0, 0.0, 0.0)), // zero-area on shared edge
            (Vec3::new(1000.0, 1000.0, 0.0), Vec3::new(2000.0, 2000.0, 0.0)), // outside world
            (Vec3::new(-300.0, -300.0, 0.0), Vec3::new(400.0, 400.0, 0.0)), // whole world
        ];
        grid_check(&world, &grid, &pts, &rects)?;
        // Order on shared edge must be ascending section index.
        let mut ops = Ops::default();
        let edge = world.point_brute(Vec3::new(80.0, 40.0, 0.0), &mut ops);
        let ids: Vec<u32> = edge.iter().map(|h| h.section).collect();
        if ids != [0, 1, 2] {
            return Err(format!("shared-edge order: expected [0, 1, 2], got {ids:?}"));
        }
        // Topmost at overlap of idx0 (z~plane) and idx2 (z+500) must be idx2.
        let over = world.point_brute(Vec3::new(40.0, 40.0, 0.0), &mut ops);
        if topmost(&over).map(|h| h.section) != Some(2) {
            return Err("topmost at overlap must be raised section 2".into());
        }
        // Non-finite / inverted inputs: both paths empty (no panic).
        let nan = Vec3::new(f32::NAN, 0.0, 0.0);
        if !world.point_brute(nan, &mut ops).is_empty() || !grid.point_accel(&world, nan, &mut ops).is_empty() {
            return Err("non-finite point must miss on both paths".into());
        }
        let inv = (Vec3::new(10.0, 0.0, 0.0), Vec3::new(0.0, 10.0, 0.0));
        if !world.rect_brute(inv.0, inv.1, &mut ops).is_empty()
            || !grid.rect_accel(&world, inv.0, inv.1, &mut ops).is_empty()
        {
            return Err("inverted rect must be empty on both paths".into());
        }
        checks.push("rotated/scaled/negative/overlapping tiles: accel == brute, shared-edge order [0,1,2], topmost, non-finite & inverted rejection".into());

        // Failing control: broken grid (odd sections unregistered) MUST be caught.
        let broken = Grid::build(&world, 33.0, true)?.0;
        let mut bo = Ops::default();
        let mut ao = Ops::default();
        let mut caught = false;
        for p in &pts {
            if !hits_eq(
                &world.point_brute(*p, &mut bo),
                &broken.point_accel(&world, *p, &mut ao),
            ) {
                caught = true;
                break;
            }
        }
        if !caught {
            return Err("FAILING CONTROL FAILED: broken grid was not detected".into());
        }
        checks.push("failing control: broken grid (odd sections dropped) detected as mismatch".into());
    }

    // Adaptive material1 modes: Equal (implicit above), Sparse (few diffs), Dense (many diffs).
    {
        // 32x32 grid, scale 10. Only cell (r=15,c=15) differs in mat1 -> sparse.
        let mk = |diff_cells: &[(u32, u32)]| -> CompactWorld {
            let (rows, cols) = (32u32, 32u32);
            let n = (rows * cols) as usize;
            let mut mat1 = vec![0u8; n];
            for &(r, c) in diff_cells {
                mat1[(r * cols + c) as usize] = 9;
            }
            let raw = synth_raw(rows, cols, 10.0, Transform::IDENTITY, vec![0i16; n], vec![0u8; n], mat1);
            build_compact(vec![raw], vec!["m".into()]).unwrap()
        };
        let sparse = mk(&[(15, 15)]);
        if sparse.sections[0].mat1_mode != Mat1Mode::Sparse || sparse.sections[0].mat1_exc_count != 1 {
            return Err("mat1 mode: single differing sample must select Sparse with 1 exception".into());
        }
        let mut ops = Ops::default();
        // cell (qx,qy): r = rows-2-qx = 15 -> qx=15, c=qy=15. Point in tri1 of that cell:
        // local x in [150,160], y in [150,160]; tri1 (tess=false) = ((qx*s,qy*s),((qx+1)*s,(qy+1)*s),(qx*s,(qy+1)*s))
        // = (150,150),(160,160),(150,160). Point (152,158) is in tri1 -> material 9.
        let hit = sparse.point_brute(Vec3::new(152.0, 158.0, 0.0), &mut ops);
        if hit.len() != 1 || hit[0].material_index != 9 {
            return Err(format!("mat1 sparse: expected material 9 at tri1 probe, got {hit:?}"));
        }
        if ops.mat1_lookups == 0 {
            return Err("mat1 sparse: expected at least one counted binary search".into());
        }
        // tri0 probe (158,152) -> material 0 (mat0), no exception.
        let hit0 = sparse.point_brute(Vec3::new(158.0, 152.0, 0.0), &mut ops);
        if hit0.len() != 1 || hit0[0].material_index != 0 {
            return Err(format!("mat1 sparse: expected material 0 at tri0 probe, got {hit0:?}"));
        }
        // Every sample differs -> dense.
        let dense = mk(&(0..32).flat_map(|r| (0..32).map(move |c| (r, c))).collect::<Vec<_>>());
        if dense.sections[0].mat1_mode != Mat1Mode::Dense {
            return Err("mat1 mode: all samples differing must select Dense".into());
        }
        let mut ops2 = Ops::default();
        let hitd = dense.point_brute(Vec3::new(152.0, 158.0, 0.0), &mut ops2);
        if hitd.len() != 1 || hitd[0].material_index != 9 || ops2.mat1_lookups != 0 {
            return Err(format!(
                "mat1 dense: expected material 9 with no binary searches, got {hitd:?} ops {ops2:?}"
            ));
        }
        let equal = mk(&[]);
        if equal.sections[0].mat1_mode != Mat1Mode::Equal || !equal.mat1.is_empty() || !equal.mat1_exc_idx.is_empty() {
            return Err("mat1 mode: no differing samples must select Equal with zero mat1 storage".into());
        }
        checks.push("adaptive mat1 modes: Equal/Sparse/Dense selection + sparse lookup returns exception material, dense needs no search".into());
    }

    // Validation rejections.
    {
        let good_heights = vec![0i16; 4];
        let cases: Vec<(&str, RawSection)> = vec![
            (
                "rows<2",
                synth_raw(1, 2, 10.0, Transform::IDENTITY, vec![0; 2], vec![0; 2], vec![0; 2]),
            ),
            (
                "length mismatch",
                synth_raw(2, 2, 10.0, Transform::IDENTITY, vec![0; 3], vec![0; 4], vec![0; 4]),
            ),
            (
                "zero scale",
                synth_raw(
                    2,
                    2,
                    0.0,
                    Transform::IDENTITY,
                    good_heights.clone(),
                    vec![0; 4],
                    vec![0; 4],
                ),
            ),
            (
                "NaN translation",
                synth_raw(
                    2,
                    2,
                    10.0,
                    Transform::from_translation(Vec3::new(f32::NAN, 0.0, 0.0)),
                    good_heights.clone(),
                    vec![0; 4],
                    vec![0; 4],
                ),
            ),
            (
                "zero transform scale",
                synth_raw(
                    2,
                    2,
                    10.0,
                    Transform::new(Vec3::ZERO, Quat::IDENTITY, Vec3::new(0.0, 1.0, 1.0)),
                    good_heights,
                    vec![0; 4],
                    vec![0; 4],
                ),
            ),
        ];
        for (label, raw) in cases {
            if build_compact(vec![raw], vec!["x".into()]).is_ok() {
                return Err(format!("validation: case '{label}' must be rejected but was accepted"));
            }
        }
        // Empty world.
        let empty = build_compact(vec![], vec![])?;
        let egrid = Grid::build(&empty, 100.0, false)?.0;
        grid_check(&empty, &egrid, &[Vec3::ZERO], &[(Vec3::ZERO, Vec3::ONE)])?;
        checks.push("validation rejects rows<2 / length mismatch / zero collision scale / NaN transform / zero transform scale; empty world queries empty".into());
    }

    Ok(format!(
        "selftest ok ({} check groups):\n - {}",
        checks.len(),
        checks.join("\n - ")
    ))
}

// ---------------------------------------------------------------------------
// Real-package run
// ---------------------------------------------------------------------------

fn raw_from_extracted(col: &PackageCollision) -> Result<(Vec<RawSection>, Vec<String>, Vec<PxHeightField>), String> {
    let mut raw = Vec::with_capacity(col.heightfields.len());
    let mut names = Vec::with_capacity(col.heightfields.len());
    let mut refs = Vec::with_capacity(col.heightfields.len());
    for hf in &col.heightfields {
        let src: &PxHeightField = &hf.heightfield;
        let mut heights = Vec::with_capacity(src.samples.len());
        let mut flags = Vec::with_capacity(src.samples.len());
        let mut mat1 = Vec::with_capacity(src.samples.len());
        for s in &src.samples {
            heights.push(s.height);
            flags.push(s.material0_tess);
            mat1.push(s.material1);
        }
        raw.push(RawSection {
            rows: src.rows,
            cols: src.columns,
            collision_scale: src.collision_scale,
            transform: hf.transform,
            heights,
            flags,
            mat1,
        });
        names.push(hf.export_name.clone());
        refs.push(src.clone());
    }
    Ok((raw, names, refs))
}

struct RunReport {
    json: String,
    mismatches: u64,
}

#[allow(clippy::too_many_arguments)]
fn run_real(
    umap: &str,
    cell: f32,
    seed: u64,
    broken: bool,
    extra_random_points: usize,
    rect_count: usize,
) -> Result<RunReport, String> {
    let t_read = Instant::now();
    let bytes = std::fs::read(umap).map_err(|e| format!("read {umap}: {e}"))?;
    let file_bytes = bytes.len() as u64;
    let col = extract_package_collision(&bytes).map_err(|e| format!("extract {umap}: {e}"))?;
    let read_extract_ms = t_read.elapsed().as_secs_f64() * 1000.0;
    if col.heightfields.is_empty() {
        return Err(format!(
            "no LandscapeHeightfieldCollisionComponent exports in {umap} ({} warnings); heightfield prototype needs a landscape sublevel",
            col.warnings.len()
        ));
    }
    let px_sample_bytes: u64 = col
        .heightfields
        .iter()
        .map(|h| h.heightfield.memory_bytes() as u64)
        .sum();
    let (raw, names, refs) = raw_from_extracted(&col)?;
    drop(col);
    drop(bytes);

    let t0 = Instant::now();
    let world = build_compact(raw, names)?;
    let compact_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    let (grid, registrations) = Grid::build(&world, cell, broken)?;
    let grid_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let (minx, miny, maxx, maxy) = world.world_bounds_xy().ok_or("empty world")?;
    let n_sections = world.sections.len();

    // --- deterministic query set from the real data ---
    let mut rng = Rng(seed);
    let mut points: Vec<Vec3> = Vec::new();
    let mut from_sections = 0usize;
    for sec in &world.sections {
        let s = sec.collision_scale;
        let max_x = (sec.rows - 1) as f32 * s;
        let max_y = (sec.cols - 1) as f32 * s;
        let locals = [
            (0.0, 0.0),
            (max_x, 0.0),
            (0.0, max_y),
            (max_x, max_y),
            (max_x * 0.5, max_y * 0.5),
            (s * 0.5, s * 0.5),
            (max_x - s * 0.5, max_y - s * 0.5),
            (s * 3.7, s * 11.3),
            (max_x / 3.0, 2.0 * max_y / 3.0),
            (max_x, max_y * 0.5),
            (max_x * 0.5, 0.0),
        ];
        for (lx, ly) in locals {
            points.push(sec.transform.transform_point(Vec3::new(lx, ly, 0.0)));
            from_sections += 1;
        }
    }
    let margin_x = (maxx - minx) * 0.05;
    let margin_y = (maxy - miny) * 0.05;
    for _ in 0..extra_random_points {
        points.push(Vec3::new(
            rng.range(minx - margin_x, maxx + margin_x),
            rng.range(miny - margin_y, maxy + margin_y),
            0.0,
        ));
    }
    // Near-boundary points: random section, local coordinate snapped near 0 or max.
    for _ in 0..500 {
        let sec = &world.sections[rng.pick(n_sections)];
        let s = sec.collision_scale;
        let max_x = (sec.rows - 1) as f32 * s;
        let max_y = (sec.cols - 1) as f32 * s;
        let lx = if rng.unit() < 0.5 {
            rng.range(0.0, s)
        } else {
            rng.range(max_x - s, max_x)
        };
        let ly = rng.range(0.0, max_y);
        points.push(sec.transform.transform_point(Vec3::new(lx, ly, 0.0)));
    }

    let mut rects: Vec<(Vec3, Vec3)> = Vec::new();
    for _ in 0..rect_count {
        let sec = &world.sections[rng.pick(n_sections)];
        let c = sec.transform.translation;
        let hx = rng.range(0.0, 80_000.0);
        let hy = rng.range(0.0, 80_000.0);
        rects.push((Vec3::new(c.x - hx, c.y - hy, 0.0), Vec3::new(c.x + hx, c.y + hy, 0.0)));
    }
    rects.push((Vec3::new(minx, miny, 0.0), Vec3::new(maxx, maxy, 0.0)));
    for p in points.iter().step_by(37).take(20) {
        rects.push((*p, *p)); // zero-area rects on real surface points
    }

    // --- comparison loops ---
    let mut brute_ops = Ops::default();
    let mut accel_ops = Ops::default();
    let mut ref_ops = Ops::default();
    let mut mismatches: u64 = 0;
    let mut ref_mismatches: u64 = 0;
    let mut first_mismatch = String::new();
    let mut hits_total: u64 = 0;
    let mut multi_hit_points: u64 = 0;
    let mut miss_points: u64 = 0;

    let t0 = Instant::now();
    for (qi, p) in points.iter().enumerate() {
        let b = world.point_brute(*p, &mut brute_ops);
        let a = grid.point_accel(&world, *p, &mut accel_ops);
        if !hits_eq(&b, &a) {
            mismatches += 1;
            if first_mismatch.is_empty() {
                first_mismatch = format!(
                    "point#{qi} at ({:.3},{:.3}): brute {} hits {:?} vs accel {} hits {:?}",
                    p.x,
                    p.y,
                    b.len(),
                    b.iter().take(3).collect::<Vec<_>>(),
                    a.len(),
                    a.iter().take(3).collect::<Vec<_>>()
                );
            }
        }
        // Lossless-compaction proof: reference straight from PxHeightField triangles.
        let mut r: Vec<Hit> = Vec::new();
        for i in 0..n_sections as u32 {
            if let Some(h) = world.reference_height(i, &refs[i as usize], *p, &mut ref_ops) {
                r.push(h);
            }
        }
        if !hits_eq(&b, &r) {
            ref_mismatches += 1;
            if first_mismatch.is_empty() {
                first_mismatch = format!("point#{qi}: compact != PxHeightField reference");
            }
        }
        match topmost(&b) {
            Some(x) => {
                hits_total += b.len() as u64;
                if b.len() > 1 {
                    multi_hit_points += 1;
                }
                let _ = x;
            }
            None => miss_points += 1,
        }
        if hits_eq(&b, &a) {
            // topmost equality is implied by sequence equality; count explicitly below.
        }
    }
    let point_loop_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let (brute_point_ops, accel_point_ops) = (brute_ops, accel_ops);

    let mut rect_mismatches: u64 = 0;
    let t0 = Instant::now();
    for (mn, mx) in &rects {
        let b = world.rect_brute(*mn, *mx, &mut brute_ops);
        let a = grid.rect_accel(&world, *mn, *mx, &mut accel_ops);
        if b != a {
            rect_mismatches += 1;
            if first_mismatch.is_empty() {
                first_mismatch = format!("rect {mn:?}..{mx:?}: brute {} vs accel {}", b.len(), a.len());
            }
        }
    }
    let rect_loop_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let total_mismatches = mismatches + ref_mismatches + rect_mismatches;
    let compact_bytes = world.store_bytes();
    let grid_bytes = grid.bytes();
    let st = world.mat_stats;
    let esc = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");

    let json = format!(
        concat!(
            "{{\n",
            "  \"umap\": \"{umap}\",\n",
            "  \"file_bytes\": {file_bytes},\n",
            "  \"sections\": {n_sections},\n",
            "  \"samples\": {samples},\n",
            "  \"rows_cols_per_section\": \"{rc}\",\n",
            "  \"world_bounds_xy_cm\": [{minx},{miny},{maxx},{maxy}],\n",
            "  \"section_header_bytes\": {sec_bytes},\n",
            "  \"compact_store_bytes\": {compact_bytes},\n",
            "  \"compact_bytes_per_sample\": {bps},\n",
            "  \"compact_bytes_per_section\": {bpsec},\n",
            "  \"px_sample_bytes\": {px_bytes},\n",
            "  \"grid\": {{\"cell_cm\": {cell}, \"nx\": {nx}, \"ny\": {ny}, \"cells\": {cells}, \"registrations\": {registrations}, \"bytes\": {grid_bytes}, \"broken_control\": {broken}}},\n",
            "  \"material_stats\": {{\"mat0_nonzero\": {m0nz}, \"mat1_differs_mat0\": {m1diff}, \"tess_set\": {tess}, \"mat0_hole\": {h0}, \"mat1_hole\": {h1}}},\n",
            "  \"mat1_modes\": {{\"equal_sections\": {mode_eq}, \"dense_sections\": {mode_de}, \"sparse_sections\": {mode_sp}, \"sparse_exceptions\": {mode_exc}}},\n",
            "  \"points\": {{\n",
            "    \"count\": {npts}, \"from_sections\": {from_sections}, \"random\": {randpts}, \"hits_total\": {hits}, \"multi_hit_points\": {multi}, \"miss_points\": {miss},\n",
            "    \"brute\": {{\"section_tests\": {b_st}, \"cell_tests\": {b_ct}, \"tri_tests\": {b_tt}, \"mat1_lookups\": {b_ml}}},\n",
            "    \"accel\": {{\"section_tests\": {a_st}, \"cell_tests\": {a_ct}, \"tri_tests\": {a_tt}, \"mat1_lookups\": {a_ml}}},\n",
            "    \"reference_px\": {{\"section_tests\": {r_st}, \"cell_tests\": {r_ct}, \"tri_tests\": {r_tt}}},\n",
            "    \"accel_vs_brute_mismatches\": {mm}, \"compact_vs_reference_mismatches\": {rmm}\n  }},\n",
            "  \"rects\": {{\n",
            "    \"count\": {nrects},\n",
            "    \"brute\": {{\"section_tests\": {rb_st}}},\n",
            "    \"accel\": {{\"section_tests\": {ra_st}, \"cells_visited\": {ra_cv}, \"candidates_gathered\": {ra_g}}},\n",
            "    \"mismatches\": {rm}\n  }},\n",
            "  \"wall_ms_this_run_only\": {{\"read_plus_extract\": {t_re}, \"compact_build\": {t_cb}, \"grid_build\": {t_gb}, \"point_loop_both_plus_reference\": {t_pl}, \"rect_loop\": {t_rl}}},\n",
            "  \"first_mismatch\": \"{first}\",\n",
            "  \"verdict\": \"{verdict}\"\n",
            "}}\n"
        ),
        umap = esc(umap),
        file_bytes = file_bytes,
        n_sections = n_sections,
        samples = world.sample_count(),
        rc = format!(
            "{}x{}",
            world.sections.first().map_or(0, |s| s.rows),
            world.sections.first().map_or(0, |s| s.cols)
        ),
        minx = minx,
        miny = miny,
        maxx = maxx,
        maxy = maxy,
        sec_bytes = size_of::<Section>(),
        compact_bytes = compact_bytes,
        bps = if world.sample_count() > 0 {
            compact_bytes as f64 / world.sample_count() as f64
        } else {
            0.0
        },
        bpsec = if n_sections > 0 {
            compact_bytes as f64 / n_sections as f64
        } else {
            0.0
        },
        px_bytes = px_sample_bytes,
        cell = cell,
        nx = grid.nx,
        ny = grid.ny,
        cells = grid.nx as u64 * grid.ny as u64,
        registrations = registrations,
        grid_bytes = grid_bytes,
        broken = broken,
        m0nz = st.mat0_nonzero,
        m1diff = st.mat1_differs_mat0,
        tess = st.tess_set,
        h0 = st.mat0_hole,
        h1 = st.mat1_hole,
        npts = points.len(),
        from_sections = from_sections,
        randpts = points.len() - from_sections,
        hits = hits_total,
        multi = multi_hit_points,
        miss = miss_points,
        b_st = brute_point_ops.section_tests,
        b_ct = brute_point_ops.cell_tests,
        b_tt = brute_point_ops.tri_tests,
        b_ml = brute_point_ops.mat1_lookups,
        a_st = accel_point_ops.section_tests,
        a_ct = accel_point_ops.cell_tests,
        a_tt = accel_point_ops.tri_tests,
        a_ml = accel_point_ops.mat1_lookups,
        mode_eq = world.sections.iter().filter(|s| s.mat1_mode == Mat1Mode::Equal).count(),
        mode_de = world.sections.iter().filter(|s| s.mat1_mode == Mat1Mode::Dense).count(),
        mode_sp = world
            .sections
            .iter()
            .filter(|s| s.mat1_mode == Mat1Mode::Sparse)
            .count(),
        mode_exc = world.mat1_exc_idx.len(),
        r_st = ref_ops.section_tests,
        r_ct = ref_ops.cell_tests,
        r_tt = ref_ops.tri_tests,
        mm = mismatches,
        rmm = ref_mismatches,
        nrects = rects.len(),
        rb_st = brute_ops.section_tests - brute_point_ops.section_tests,
        ra_st = accel_ops.section_tests - accel_point_ops.section_tests,
        ra_cv = accel_ops.cells_visited,
        ra_g = accel_ops.gathered,
        rm = rect_mismatches,
        t_re = format!("{read_extract_ms:.1}"),
        t_cb = format!("{compact_ms:.1}"),
        t_gb = format!("{grid_ms:.1}"),
        t_pl = format!("{point_loop_ms:.1}"),
        t_rl = format!("{rect_loop_ms:.1}"),
        first = esc(&first_mismatch),
        verdict = if total_mismatches == 0 { "equal" } else { "MISMATCH" },
    );
    Ok(RunReport {
        json,
        mismatches: total_mismatches,
    })
}

// ---------------------------------------------------------------------------
// CLI
// ---------------------------------------------------------------------------

fn usage() -> ! {
    eprintln!(
        "usage:\n  client_world_heightfield --selftest\n  client_world_heightfield --umap <path.umap> [--cell CM=8192] [--seed N] [--points N=2000] [--rects N=600] [--broken-grid] [--out FILE]"
    );
    std::process::exit(2);
}

#[test]
fn compact_world_controls() {
    selftest().unwrap();
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |flag: &str| -> Option<String> { args.windows(2).find(|w| w[0] == flag).map(|w| w[1].clone()) };
    let has = |flag: &str| args.iter().any(|a| a == flag);

    if has("--selftest") {
        return match selftest() {
            Ok(msg) => {
                println!("{msg}");
                ExitCode::from(0)
            }
            Err(e) => {
                eprintln!("SELFTEST FAILURE: {e}");
                ExitCode::from(1)
            }
        };
    }
    let Some(umap) = get("--umap") else { usage() };
    let cell: f32 = get("--cell").and_then(|v| v.parse().ok()).unwrap_or(8192.0);
    let seed: u64 = get("--seed").and_then(|v| v.parse().ok()).unwrap_or(0xA4288);
    let npts: usize = get("--points").and_then(|v| v.parse().ok()).unwrap_or(2000);
    let nrects: usize = get("--rects").and_then(|v| v.parse().ok()).unwrap_or(600);
    match run_real(&umap, cell, seed, has("--broken-grid"), npts, nrects) {
        Ok(rep) => {
            print!("{}", rep.json);
            if let Some(out) = get("--out") {
                if let Err(e) = std::fs::write(&out, &rep.json) {
                    eprintln!("write {out}: {e}");
                    return ExitCode::from(2);
                }
            }
            if rep.mismatches == 0 {
                ExitCode::from(0)
            } else {
                eprintln!("MISMATCHES: {}", rep.mismatches);
                ExitCode::from(1)
            }
        }
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::from(2)
        }
    }
}
