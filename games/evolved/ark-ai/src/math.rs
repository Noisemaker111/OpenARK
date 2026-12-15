//! Core 3D vector math, UE4 <-> Recast coordinate conversions, 2D polygon geometry,
//! and a deterministic PRNG (`SplitMix64`) used for reproducible AI & navmesh queries.

/// 3D point/vector in Unreal Engine 4 coordinates (`X` forward, `Y` right, `Z` up, cm).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    pub x: f32,
    pub y: f32,
    pub z: f32,
}

impl Vec3 {
    pub const ZERO: Vec3 = Vec3 { x: 0.0, y: 0.0, z: 0.0 };

    #[inline]
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    #[inline]
    pub const fn from_array(a: [f32; 3]) -> Self {
        Self { x: a[0], y: a[1], z: a[2] }
    }

    #[inline]
    pub const fn to_array(self) -> [f32; 3] {
        [self.x, self.y, self.z]
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
    #[allow(clippy::should_implement_trait)]
    pub fn sub(self, o: Self) -> Self {
        Self::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }

    #[inline]
    pub fn scale(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.z * s)
    }

    #[inline]
    pub fn dot(self, o: Self) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    #[inline]
    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline]
    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }

    #[inline]
    pub fn length_2d(self) -> f32 {
        (self.x * self.x + self.y * self.y).sqrt()
    }

    #[inline]
    pub fn dist_sq(self, o: Self) -> f32 {
        self.sub(o).length_sq()
    }

    #[inline]
    pub fn dist(self, o: Self) -> f32 {
        self.dist_sq(o).sqrt()
    }

    #[inline]
    pub fn dist_2d(self, o: Self) -> f32 {
        self.sub(o).length_2d()
    }

    #[inline]
    pub fn normalize_or_zero(self) -> Self {
        let l = self.length();
        if l > 1e-6 { self.scale(1.0 / l) } else { Self::ZERO }
    }

    #[inline]
    pub fn normalize_2d_or_zero(self) -> Self {
        let l = self.length_2d();
        if l > 1e-6 { Self::new(self.x / l, self.y / l, 0.0) } else { Self::ZERO }
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self::new(self.x + (o.x - self.x) * t, self.y + (o.y - self.y) * t, self.z + (o.z - self.z) * t)
    }

    /// Converts a UE4 world point `(X, Y, Z)` into Recast/Detour space `(-X, Z, -Y)`.
    /// Matches UE 4.5 `Unreal2RecastPoint`.
    #[inline]
    pub const fn to_recast(self) -> [f32; 3] {
        [-self.x, self.z, -self.y]
    }

    /// Converts a UE4 half-extents vector `(EX, EY, EZ)` into Recast space `(EX, EZ, EY)`.
    #[inline]
    pub const fn extents_to_recast(self) -> [f32; 3] {
        [self.x.abs(), self.z.abs(), self.y.abs()]
    }

    /// Converts a Recast/Detour point `(rx, ry, rz)` back to UE4 world space `(-rx, -rz, ry)`.
    /// Matches UE 4.5 `Recast2UnrealPoint`.
    #[inline]
    pub const fn from_recast(r: [f32; 3]) -> Self {
        Self { x: -r[0], y: -r[2], z: r[1] }
    }
}

/// Signed 2x area of triangle `(a, b, c)` projected onto the Recast XZ ground plane.
/// Positive when `(a, b, c)` is counter-clockwise in XZ (same sign convention as Detour `dtTriArea2D`).
#[inline]
pub fn dt_tri_area_2d(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let abx = b[0] - a[0];
    let abz = b[2] - a[2];
    let acx = c[0] - a[0];
    let acz = c[2] - a[2];
    acx * abz - abx * acz
}

#[inline]
pub fn dt_vdist(a: [f32; 3], b: [f32; 3]) -> f32 {
    dt_vdist_sq(a, b).sqrt()
}

#[inline]
pub fn dt_vdist_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    let dz = b[2] - a[2];
    dx * dx + dy * dy + dz * dz
}

#[inline]
pub fn dt_vdist_2d_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = b[0] - a[0];
    let dz = b[2] - a[2];
    dx * dx + dz * dz
}

#[inline]
pub fn dt_vdist_2d(a: [f32; 3], b: [f32; 3]) -> f32 {
    dt_vdist_2d_sq(a, b).sqrt()
}

#[inline]
pub fn dt_vequal(a: [f32; 3], b: [f32; 3]) -> bool {
    const THR: f32 = (1.0 / 16384.0) * (1.0 / 16384.0);
    dt_vdist_sq(a, b) < THR
}

#[inline]
pub fn dt_vequal_2d(a: [f32; 3], b: [f32; 3]) -> bool {
    const THR: f32 = (1.0 / 16384.0) * (1.0 / 16384.0);
    dt_vdist_2d_sq(a, b) < THR
}

#[inline]
pub fn dt_vlerp(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// Squared 2D distance from point `pt` to segment `p..q` in Recast XZ, plus parameter `t` in `[0, 1]`.
pub fn dt_dist_pt_seg_sq_2d(pt: [f32; 3], p: [f32; 3], q: [f32; 3]) -> (f32, f32) {
    let pqx = q[0] - p[0];
    let pqz = q[2] - p[2];
    let dx = pt[0] - p[0];
    let dz = pt[2] - p[2];
    let d = pqx * pqx + pqz * pqz;
    let mut t = pqx * dx + pqz * dz;
    if d > 0.0 {
        t /= d;
    }
    t = t.clamp(0.0, 1.0);
    let rx = p[0] + t * pqx - pt[0];
    let rz = p[2] + t * pqz - pt[2];
    (rx * rx + rz * rz, t)
}

/// Returns whether `pt` is inside the 2D XZ convex polygon `verts`, and fills `edged`/`edget`
/// with squared distance and parameter along each edge (matching Detour `dtDistancePtPolyEdgesSqr`).
pub fn dt_distance_pt_poly_edges_sq(
    pt: [f32; 3],
    verts: &[[f32; 3]],
    edged: &mut [f32],
    edget: &mut [f32],
) -> bool {
    let n = verts.len();
    let mut inside = false;
    let mut j = n - 1;
    for i in 0..n {
        let vi = verts[i];
        let vj = verts[j];
        if ((vi[2] > pt[2]) != (vj[2] > pt[2]))
            && (pt[0] < (vj[0] - vi[0]) * (pt[2] - vi[2]) / (vj[2] - vi[2]) + vi[0])
        {
            inside = !inside;
        }
        let (d, t) = dt_dist_pt_seg_sq_2d(pt, vj, vi);
        edged[j] = d;
        edget[j] = t;
        j = i;
    }
    inside
}

/// Closest point on 3D triangle `(a, b, c)` to point `p` (Ericson / Detour `dtClosestPtPointTriangle`).
pub fn dt_closest_pt_point_triangle(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let sub = |u: [f32; 3], v: [f32; 3]| [u[0] - v[0], u[1] - v[1], u[2] - v[2]];
    let dot = |u: [f32; 3], v: [f32; 3]| u[0] * v[0] + u[1] * v[1] + u[2] * v[2];

    let ab = sub(b, a);
    let ac = sub(c, a);
    let ap = sub(p, a);
    let d1 = dot(ab, ap);
    let d2 = dot(ac, ap);
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let d3 = dot(ab, bp);
    let d4 = dot(ac, bp);
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let v = d1 / (d1 - d3);
        return [a[0] + v * ab[0], a[1] + v * ab[1], a[2] + v * ab[2]];
    }
    let cp = sub(p, c);
    let d5 = dot(ab, cp);
    let d6 = dot(ac, cp);
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let w = d2 / (d2 - d6);
        return [a[0] + w * ac[0], a[1] + w * ac[1], a[2] + w * ac[2]];
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && (d4 - d3) >= 0.0 && (d5 - d6) >= 0.0 {
        let w = (d4 - d3) / ((d4 - d3) + (d5 - d6));
        return [b[0] + w * (c[0] - b[0]), b[1] + w * (c[1] - b[1]), b[2] + w * (c[2] - b[2])];
    }
    let denom = 1.0 / (va + vb + vc);
    let v = vb * denom;
    let w = vc * denom;
    [
        a[0] + ab[0] * v + ac[0] * w,
        a[1] + ab[1] * v + ac[1] * w,
        a[2] + ab[2] * v + ac[2] * w,
    ]
}

/// Height interpolation on triangle `(a, b, c)` at XZ coordinates of `p`, returning `Some(y)` if inside XZ.
pub fn dt_closest_height_point_triangle(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> Option<f32> {
    let v0 = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
    let v1 = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
    let v2 = [p[0] - a[0], p[1] - a[1], p[2] - a[2]];

    let dot00 = v0[0] * v0[0] + v0[2] * v0[2];
    let dot01 = v0[0] * v1[0] + v0[2] * v1[2];
    let dot02 = v0[0] * v2[0] + v0[2] * v2[2];
    let dot11 = v1[0] * v1[0] + v1[2] * v1[2];
    let dot12 = v1[0] * v2[0] + v1[2] * v2[2];

    let denom = dot00 * dot11 - dot01 * dot01;
    if denom.abs() < 1e-6 {
        return None;
    }
    let inv = 1.0 / denom;
    let u = (dot11 * dot02 - dot01 * dot12) * inv;
    let v = (dot00 * dot12 - dot01 * dot02) * inv;
    const EPS: f32 = 1e-4;
    if u >= -EPS && v >= -EPS && (u + v) <= 1.0 + EPS {
        Some(a[1] + v0[1] * u + v1[1] * v)
    } else {
        None
    }
}

/// 2D XZ Cyrus-Beck segment/convex-polygon intersection (matches Detour `dtIntersectSegmentPoly2D`).
/// Returns `Some((tmin, tmax, seg_min, seg_max))` if the segment intersects the polygon.
pub fn dt_intersect_segment_poly_2d(
    p0: [f32; 3],
    p1: [f32; 3],
    verts: &[[f32; 3]],
) -> Option<(f32, f32, i32, i32)> {
    const EPS: f32 = 1e-8;
    let mut tmin = 0.0_f32;
    let mut tmax = 1.0_f32;
    let mut seg_min = -1_i32;
    let mut seg_max = -1_i32;

    let dir = [p1[0] - p0[0], 0.0, p1[2] - p0[2]];
    let n = verts.len();
    let mut j = n - 1;
    for i in 0..n {
        let edge = [verts[i][0] - verts[j][0], 0.0, verts[i][2] - verts[j][2]];
        let diff = [p0[0] - verts[j][0], 0.0, p0[2] - verts[j][2]];
        let num = edge[2] * diff[0] - edge[0] * diff[2];
        let den = dir[2] * edge[0] - dir[0] * edge[2];
        if den.abs() < EPS {
            if num < 0.0 {
                return None;
            }
        } else {
            let t = num / den;
            if den < 0.0 {
                if t > tmin {
                    tmin = t;
                    seg_min = j as i32;
                    if tmin > tmax {
                        return None;
                    }
                }
            } else if t < tmax {
                tmax = t;
                seg_max = j as i32;
                if tmax < tmin {
                    return None;
                }
            }
        }
        j = i;
    }
    Some((tmin, tmax, seg_min, seg_max))
}

/// Deterministic PRNG (`SplitMix64`) for repeatable AI behavior, wander sampling, and services.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DetRng {
    state: u64,
}

impl DetRng {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform `f32` in `[0.0, 1.0)`.
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    /// Uniform `f32` in `[min, max]`.
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }

    /// Uniform `usize` in `0..upper` (returns 0 if `upper == 0`).
    pub fn range_usize(&mut self, upper: usize) -> usize {
        if upper == 0 { 0 } else { (self.next_u64() as usize) % upper }
    }
}
