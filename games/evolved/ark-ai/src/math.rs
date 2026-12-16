//! 3D math, UE 4.5 <-> Recast coordinate transforms, and deterministic PRNG.
//!
//! Coordinate convention verified from `FPImplRecastNavMesh::FindPath` (`ShooterGameServer.pdb`
//! `0x027908c8..0x027908fa`):
//! - UE4 world space is Z-up left-handed `(X, Y, Z)` in centimeters.
//! - Recast space is Y-up right-handed `(-X, Z, -Y)`.
//! - Half-extents swizzle without sign flip: `(ex, ey, ez) -> (ex, ez, ey)`.

/// 3D vector in UE4 centimeters (`X, Y, Z`, Z-up) or Recast space (`[x, y, z]`, Y-up).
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
    pub fn add(self, o: Self) -> Self {
        Self::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }

    #[inline]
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
    pub fn len_sq(self) -> f32 {
        self.dot(self)
    }

    #[inline]
    pub fn len(self) -> f32 {
        self.len_sq().sqrt()
    }

    #[inline]
    pub fn dist_sq(self, o: Self) -> f32 {
        self.sub(o).len_sq()
    }

    #[inline]
    pub fn dist(self, o: Self) -> f32 {
        self.dist_sq(o).sqrt()
    }

    #[inline]
    pub fn dist_2d_xy(self, o: Self) -> f32 {
        let dx = self.x - o.x;
        let dy = self.y - o.y;
        (dx * dx + dy * dy).sqrt()
    }

    #[inline]
    pub fn dist_2d_xz(self, o: Self) -> f32 {
        let dx = self.x - o.x;
        let dz = self.z - o.z;
        (dx * dx + dz * dz).sqrt()
    }

    #[inline]
    pub fn normalized(self) -> Self {
        let l = self.len();
        if l > 1e-6 { self.scale(1.0 / l) } else { Self::ZERO }
    }

    #[inline]
    pub fn lerp(self, o: Self, t: f32) -> Self {
        Self::new(self.x + (o.x - self.x) * t, self.y + (o.y - self.y) * t, self.z + (o.z - self.z) * t)
    }
}

/// UE4 Euler rotation in degrees (`Pitch, Yaw, Roll`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rotator {
    pub pitch: f32,
    pub yaw: f32,
    pub roll: f32,
}

impl Rotator {
    #[inline]
    pub const fn new(pitch: f32, yaw: f32, roll: f32) -> Self {
        Self { pitch, yaw, roll }
    }

    /// Forward unit vector in UE4 world space (Z-up, +X at yaw=0, +Y at yaw=90 deg).
    pub fn forward_ue(self) -> Vec3 {
        let yaw = self.yaw.to_radians();
        let pitch = self.pitch.to_radians();
        let cp = pitch.cos();
        Vec3::new(cp * yaw.cos(), cp * yaw.sin(), pitch.sin())
    }
}

/// Converts a UE4 world point `(x, y, z)` to Recast `[-x, z, -y]`.
#[inline]
pub fn unreal_to_recast(p: Vec3) -> [f32; 3] {
    [-p.x, p.z, -p.y]
}

/// Converts a Recast point `[rx, ry, rz]` back to UE4 world `(-rx, -rz, ry)`.
#[inline]
pub fn recast_to_unreal(p: [f32; 3]) -> Vec3 {
    Vec3::new(-p[0], -p[2], p[1])
}

/// Converts UE4 query half-extents `(ex, ey, ez)` to Recast `[ex, ez, ey]`.
#[inline]
pub fn unreal_to_recast_extent(e: Vec3) -> [f32; 3] {
    [e.x.abs(), e.z.abs(), e.y.abs()]
}

/// 2D signed area (twice the triangle area) in the Recast XZ plane.
#[inline]
pub fn tri_area_2d_xz(a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> f32 {
    let abx = b[0] - a[0];
    let abz = b[2] - a[2];
    let acx = c[0] - a[0];
    let acz = c[2] - a[2];
    acx * abz - abx * acz
}

/// Squared distance in Recast XZ plane between `a` and `b`.
#[inline]
pub fn dist_sq_xz(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dz = a[2] - b[2];
    dx * dx + dz * dz
}

/// Squared 3D distance between two `[f32; 3]` points.
#[inline]
pub fn dist_sq_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    dx * dx + dy * dy + dz * dz
}

/// 3D Euclidean distance between two `[f32; 3]` points.
#[inline]
pub fn dist_3d(a: [f32; 3], b: [f32; 3]) -> f32 {
    dist_sq_3d(a, b).sqrt()
}

/// Squared distance from point `pt` to segment `(p, q)` in the Recast XZ plane, plus parametric `t`.
#[inline]
pub fn dist_pt_seg_sq_xz(pt: [f32; 3], p: [f32; 3], q: [f32; 3]) -> (f32, f32) {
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

/// Deterministic SplitMix64 PRNG for bit-identical AI decisions and navmesh sampling across runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    pub const fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform float in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        ((self.next_u64() >> 40) as f32) * (1.0 / ((1u32 << 24) as f32))
    }

    /// Uniform float in `[min, max]`.
    #[inline]
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        if max <= min {
            min
        } else {
            min + (max - min) * self.next_f32()
        }
    }

    /// Uniform `usize` in `0..upper` (0 if `upper == 0`).
    #[inline]
    pub fn range_usize(&mut self, upper: usize) -> usize {
        if upper == 0 {
            0
        } else {
            (self.next_u64() as usize) % upper
        }
    }

    /// Derives an independent child RNG from this generator and a tag (e.g. actor ID).
    #[inline]
    pub fn fork(&self, tag: u64) -> Self {
        let mut child = Self::new(self.state ^ tag.wrapping_mul(0x9E37_79B9_7F4A_7C15));
        let _ = child.next_u64();
        child
    }
}
