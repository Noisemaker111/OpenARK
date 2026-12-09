//! Shared SSE2 4-plane frustum intersection math used by both `visfix` (Render Thread)
//! and `vis_oracle` (Unified `[!CanSee] -> Zero Work` camera + shadow-frustum engine).

#[cfg(target_arch = "x86_64")]
use std::arch::x86_64::*;

pub const MAX_CAMERA_PLANE_GROUPS: usize = 8; // up to 32 frustum planes inline
pub const MAX_SHADOW_PLANE_GROUPS: usize = 4; // up to 16 shadow frustum planes inline
pub const MAX_SHADOW_FRUSTUMS: usize = 16;

/// 4 frustum planes packed SOA (`px, py, pz, pw`) with precomputed `|px|, |py|, |pz|`.
/// Matches UE4's `FConvexVolume::PermutedPlanes` (4 `FPlane`s = 64 bytes per group).
#[derive(Clone, Copy, Debug)]
pub struct PlaneGroup {
    pub px: [f32; 4],
    pub py: [f32; 4],
    pub pz: [f32; 4],
    pub pw: [f32; 4],
    pub abs_px: [f32; 4],
    pub abs_py: [f32; 4],
    pub abs_pz: [f32; 4],
}

impl PlaneGroup {
    pub const ZERO: Self = Self {
        px: [0.0; 4],
        py: [0.0; 4],
        pz: [0.0; 4],
        pw: [0.0; 4],
        abs_px: [0.0; 4],
        abs_py: [0.0; 4],
        abs_pz: [0.0; 4],
    };

    #[inline]
    pub fn from_permuted(px: [f32; 4], py: [f32; 4], pz: [f32; 4], pw: [f32; 4]) -> Self {
        Self {
            px,
            py,
            pz,
            pw,
            abs_px: [px[0].abs(), px[1].abs(), px[2].abs(), px[3].abs()],
            abs_py: [py[0].abs(), py[1].abs(), py[2].abs(), py[3].abs()],
            abs_pz: [pz[0].abs(), pz[1].abs(), pz[2].abs(), pz[3].abs()],
        }
    }

    /// Builds a `PlaneGroup` from up to 4 standard `(nx, ny, nz, w)` planes where a point
    /// is **outside** the convex volume when `nx*x + ny*y + nz*z - w > 0` (UE4 `FConvexVolume`
    /// outward-pointing normal convention). Unused lanes are padded with `(0, 0, 0, 1e30)` so
    /// `dot = -1e30` never rejects.
    pub fn from_planes(planes: &[[f32; 4]]) -> Self {
        let mut px = [0.0f32; 4];
        let mut py = [0.0f32; 4];
        let mut pz = [0.0f32; 4];
        let mut pw = [1e30f32; 4];
        for (i, p) in planes.iter().take(4).enumerate() {
            px[i] = p[0];
            py[i] = p[1];
            pz[i] = p[2];
            pw[i] = p[3];
        }
        Self::from_permuted(px, py, pz, pw)
    }
}

/// Captured active shadow caster frustum (`FProjectedShadowInfo::CasterFrustum` at `+0x190`
/// + `PreShadowTranslation` at `+0x74`), plus directional light cast vector when `bDirectionalLight`
/// (`+0x594 bit 5`) is set so oversized CSM bounding spheres behind the camera cannot false-positive
/// when the cast shadow ray provably misses the camera view frustum.
#[derive(Clone, Copy)]
pub struct ShadowFrustum {
    pub pre_shadow_translation: [f32; 3],
    pub groups: [PlaneGroup; MAX_SHADOW_PLANE_GROUPS],
    pub num_groups: usize,
    pub is_directional: bool,
    pub light_dir: [f32; 3],
}

impl ShadowFrustum {
    pub const EMPTY: Self = Self {
        pre_shadow_translation: [0.0; 3],
        groups: [PlaneGroup::ZERO; MAX_SHADOW_PLANE_GROUPS],
        num_groups: 0,
        is_directional: false,
        light_dir: [0.0; 3],
    };

    /// Tests whether a world-space bounding sphere+box intersects this shadow's
    /// `CasterFrustum`, applying `PreShadowTranslation` exactly as
    /// `FSceneRenderer::GatherShadowPrimitives` (`03959f6f..03959fa7`) does.
    #[inline]
    pub fn intersects_world_bounds(&self, origin: [f32; 3], radius: f32, extent: [f32; 3]) -> bool {
        if self.num_groups == 0 {
            return false;
        }
        let shifted = [
            origin[0] + self.pre_shadow_translation[0],
            origin[1] + self.pre_shadow_translation[1],
            origin[2] + self.pre_shadow_translation[2],
        ];
        frustum_intersect_sphere_box(&self.groups[..self.num_groups], shifted, radius, extent)
    }

    /// Exact physical shadow-visibility check:
    /// 1. The caster must intersect UE4's `CasterFrustum` (with `PreShadowTranslation`).
    /// 2. For directional lights (sun CSM cascades whose world-space bounding sphere extends
    ///    far behind the camera), the swept shadow volume `origin + t * light_dir` (`t in [0, 12000]`)
    ///    expanded by `radius + 64 UU` must analytically intersect the camera view frustum.
    ///    - Noon sun (`L = (0,0,-1)`) behind camera: shadow falls straight down behind player -> false!
    ///    - Sunset sun behind player (`L = (+0.95,0,-0.31)`): shadow enters camera view -> true!
    #[inline]
    pub fn can_cast_visible_shadow(
        &self,
        view_groups: &[PlaneGroup],
        origin: [f32; 3],
        radius: f32,
        extent: [f32; 3],
    ) -> bool {
        if !self.intersects_world_bounds(origin, radius, extent) {
            return false;
        }
        if self.is_directional && !view_groups.is_empty() {
            return ray_intersects_frustum(view_groups, origin, self.light_dir, radius + 64.0, 12_000.0);
        }
        true
    }
}

/// Exact Cyrus-Beck analytical ray-vs-convex-frustum intersection for swept shadow volumes.
/// Returns `true` iff there exists `t in [0, max_dist]` such that `origin + t * dir` is within
/// `radius` of the interior of every plane in `groups` (`dot(n, x) - w <= radius`).
#[inline]
pub fn ray_intersects_frustum(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    dir: [f32; 3],
    radius: f32,
    max_dist: f32,
) -> bool {
    let mut t_min = 0.0f32;
    let mut t_max = max_dist;
    for g in groups {
        for i in 0..4 {
            // Skip padded unused lanes (pw == 1e30, normal == 0).
            let nx = g.px[i];
            let ny = g.py[i];
            let nz = g.pz[i];
            let d = nx * origin[0] + ny * origin[1] + nz * origin[2] - g.pw[i] - radius;
            let s = nx * dir[0] + ny * dir[1] + nz * dir[2];
            if s.abs() < 1e-6 {
                if d > 0.0 {
                    return false;
                }
            } else if s > 0.0 {
                let t = -d / s;
                if t < t_max {
                    t_max = t;
                    if t_min > t_max {
                        return false;
                    }
                }
            } else {
                let t = -d / s;
                if t > t_min {
                    t_min = t;
                    if t_min > t_max {
                        return false;
                    }
                }
            }
        }
    }
    t_min <= t_max
}

/// Fused SSE2 `IntersectSphere` + `IntersectBox` against pre-transposed 4-plane groups.
/// Computes `dot = px*ox + py*oy + pz*oz - pw` ONCE per 4-plane group and uses precomputed
/// `|px|, |py|, |pz|`. Returns `true` if the sphere+box intersects the convex volume.
#[inline]
pub fn frustum_intersect_sphere_box(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        frustum_intersect_sphere_box_sse2(groups, origin, radius, extent)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        frustum_intersect_sphere_box_scalar(groups, origin, radius, extent)
    }
}

#[cfg(target_arch = "x86_64")]
#[inline]
pub unsafe fn frustum_intersect_sphere_box_sse2(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    unsafe {
        let ox = _mm_set1_ps(origin[0]);
        let oy = _mm_set1_ps(origin[1]);
        let oz = _mm_set1_ps(origin[2]);
        let rad = _mm_set1_ps(radius);
        let ex = _mm_set1_ps(extent[0].abs());
        let ey = _mm_set1_ps(extent[1].abs());
        let ez = _mm_set1_ps(extent[2].abs());

        for g in groups {
            let px = _mm_loadu_ps(g.px.as_ptr());
            let py = _mm_loadu_ps(g.py.as_ptr());
            let pz = _mm_loadu_ps(g.pz.as_ptr());
            let pw = _mm_loadu_ps(g.pw.as_ptr());

            let dot = _mm_sub_ps(
                _mm_add_ps(_mm_add_ps(_mm_mul_ps(px, ox), _mm_mul_ps(py, oy)), _mm_mul_ps(pz, oz)),
                pw,
            );
            // Sphere test: culled if any(radius < dot)
            if _mm_movemask_ps(_mm_cmplt_ps(rad, dot)) != 0 {
                return false;
            }
            // Box test reusing `dot` and precomputed `|px|, |py|, |pz|`
            let apx = _mm_loadu_ps(g.abs_px.as_ptr());
            let apy = _mm_loadu_ps(g.abs_py.as_ptr());
            let apz = _mm_loadu_ps(g.abs_pz.as_ptr());
            let pushout = _mm_add_ps(
                _mm_add_ps(_mm_mul_ps(apx, ex), _mm_mul_ps(apy, ey)),
                _mm_mul_ps(apz, ez),
            );
            if _mm_movemask_ps(_mm_cmplt_ps(pushout, dot)) != 0 {
                return false;
            }
        }
        true
    }
}

#[inline]
pub fn frustum_intersect_sphere_box_scalar(
    groups: &[PlaneGroup],
    origin: [f32; 3],
    radius: f32,
    extent: [f32; 3],
) -> bool {
    let ex = extent[0].abs();
    let ey = extent[1].abs();
    let ez = extent[2].abs();
    for g in groups {
        for i in 0..4 {
            let dot = g.px[i] * origin[0] + g.py[i] * origin[1] + g.pz[i] * origin[2] - g.pw[i];
            if radius < dot {
                return false;
            }
            let pushout = g.abs_px[i] * ex + g.abs_py[i] * ey + g.abs_pz[i] * ez;
            if pushout < dot {
                return false;
            }
        }
    }
    true
}

/// Reads a UE4 `FConvexVolume::PermutedPlanes` (`TArray<FPlane, TInlineAllocator<8>>` at
/// `convex_vol + 0x80`) into up to `N` `PlaneGroup`s.
///
/// Safety: `perm_base` must point to a valid `FConvexVolume::PermutedPlanes` inline array.
#[inline]
pub unsafe fn read_permuted_planes<const N: usize>(
    perm_base: *const u8,
    out: &mut [PlaneGroup; N],
) -> usize {
    if perm_base.is_null() {
        return 0;
    }
    let perm_secondary = unsafe { *(perm_base.add(0x80) as *const *const [f32; 4]) };
    let perm_num = unsafe { *(perm_base.add(0x90) as *const i32) };
    if perm_num < 4 || perm_num > 128 {
        return 0;
    }
    let perm_ptr = if perm_secondary.is_null() {
        perm_base as *const [f32; 4]
    } else {
        perm_secondary
    };
    let total_groups = ((perm_num as usize) / 4).min(N);
    for g in 0..total_groups {
        let p = unsafe { perm_ptr.add(g * 4) };
        out[g] = PlaneGroup::from_permuted(
            unsafe { *p },
            unsafe { *p.add(1) },
            unsafe { *p.add(2) },
            unsafe { *p.add(3) },
        );
    }
    total_groups
}
